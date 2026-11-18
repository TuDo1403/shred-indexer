//! `risex-audit index`: what the index store under `<log>/index` holds, one account or one transaction
//! through it, and its comparison with a scan of the log.

use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
    path::{Path, PathBuf},
};

use alloy::primitives::{Address, B256};
use clap::{Args, Subcommand};
use eyre::{WrapErr, bail};
use risex_abi::decode_raw;
use risex_index::{Index, Named, Pos, TABLES, Table, keys, named, registers};
use risex_log::Reader;
use serde::Serialize;

/// Index commands.
#[derive(Debug, Subcommand)]
pub enum IndexCommand {
    /// Coverage, entries and bytes of each table.
    Stat(StatArgs),
    /// An account's newest transactions, found through the index.
    Account(AccountArgs),
    /// A transaction found by its hash through the index, and confirmed against the log.
    Tx(TxArgs),
    /// Compares every table of the index with a scan of the log, and samples the queries; exits 1 on any
    /// difference.
    Check(CheckArgs),
}

/// Arguments of `index stat`.
#[derive(Debug, Args)]
pub struct StatArgs {
    /// The log directory; the index is in its `index` directory.
    #[arg(long)]
    pub log: PathBuf,
}

/// Arguments of `index account`.
#[derive(Debug, Args)]
pub struct AccountArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// The account's address.
    #[arg(long, required_unless_present = "user", conflicts_with = "user")]
    pub address: Option<Address>,
    /// The account's user id.
    #[arg(long)]
    pub user: Option<u32>,
    /// The most transactions listed.
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    /// Also read each transaction from the log: its hash and sender (what an answer of the API costs).
    #[arg(long)]
    pub with_txs: bool,
}

/// Arguments of `index tx`.
#[derive(Debug, Args)]
pub struct TxArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// The transaction's hash.
    #[arg(long)]
    pub hash: B256,
}

/// Arguments of `index check`.
#[derive(Debug, Args)]
pub struct CheckArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// Accounts whose whole list is compared through the query: the 20 busiest, the rest at random.
    #[arg(long, default_value_t = 200)]
    pub accounts: usize,
    /// Transaction hashes drawn from the log that must be found.
    #[arg(long, default_value_t = 2_000)]
    pub hashes: usize,
    /// Random hashes that must not be found.
    #[arg(long, default_value_t = 100)]
    pub misses: usize,
    /// Seed of the draws.
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
}

fn open(log: &Path) -> eyre::Result<Index> {
    Index::open_read_only(&log.join(risex_index::INDEX_DIR)).wrap_err("opening the index")
}

const COVERED: [(&str, Table); 4] = [
    ("acct", Table::Acct),
    ("txh", Table::Txh),
    ("kind", Table::Kind),
    ("inex", Table::Inex),
];

/// A table's coverage.
#[derive(Debug, Serialize)]
pub struct CoverageRow {
    /// The table.
    pub table: &'static str,
    /// The inclusive block ranges it answers for.
    pub ranges: Vec<(u64, u64)>,
    /// The builder version that wrote them.
    pub version: Option<u32>,
}

/// A table's size.
#[derive(Debug, Serialize)]
pub struct TableRow {
    /// The table.
    pub table: &'static str,
    /// Entries.
    pub entries: u64,
    /// Bytes of its files on disk.
    pub disk_bytes: u64,
}

/// Result of `index stat`.
#[derive(Debug, Serialize)]
pub struct StatReport {
    /// Coverage of the tables that have one.
    pub coverage: Vec<CoverageRow>,
    /// Entries and bytes of every table; `pend` holds the entries still waiting for a user id.
    pub tables: Vec<TableRow>,
    /// Blocks `acct` covers.
    pub covered_blocks: u64,
    /// Bytes of all files on disk.
    pub disk_bytes: u64,
    /// `disk_bytes` over `covered_blocks`.
    pub bytes_per_block: f64,
}

/// `index stat`.
pub fn stat(args: &StatArgs) -> eyre::Result<StatReport> {
    let index = open(&args.log)?;
    let mut coverage = Vec::new();
    for (table, t) in COVERED {
        coverage.push(CoverageRow {
            table,
            ranges: index.coverage(t)?,
            version: index.stored_version(t)?,
        });
    }
    let mut tables = Vec::new();
    for table in TABLES {
        let mut entries = 0;
        index.visit(table, |_, _| entries += 1)?;
        tables.push(TableRow {
            table,
            entries,
            disk_bytes: index.disk_bytes(table)?,
        });
    }
    let covered_blocks = index
        .coverage(Table::Acct)?
        .iter()
        .map(|r| r.1 - r.0 + 1)
        .sum();
    let disk_bytes = tables.iter().map(|t| t.disk_bytes).sum();
    Ok(StatReport {
        coverage,
        tables,
        covered_blocks,
        disk_bytes,
        bytes_per_block: if covered_blocks == 0 {
            0.0
        } else {
            disk_bytes as f64 / covered_blocks as f64
        },
    })
}

/// One transaction of an account.
#[derive(Debug, Serialize)]
pub struct AccountTx {
    /// Block.
    pub block: u32,
    /// Transaction index.
    pub tx: u16,
    /// How many of the transaction's logs name the account.
    pub logs: u8,
    /// The transaction's hash, with `--with-txs`.
    pub hash: Option<B256>,
    /// Its sender, with `--with-txs`.
    pub from: Option<Address>,
}

/// Result of `index account`.
#[derive(Debug, Serialize)]
pub struct AccountReport {
    /// The user id, if known.
    pub user: Option<u32>,
    /// Pending entries of the address: transactions that name it while it has no user id in the index.
    pub pending: u64,
    /// The range the index answers for, to read the list against.
    pub coverage: Vec<(u64, u64)>,
    /// The newest transactions.
    pub txs: Vec<AccountTx>,
}

/// `index account`.
pub fn account(args: &AccountArgs) -> eyre::Result<AccountReport> {
    let index = open(&args.log)?;
    let user = match (args.user, args.address) {
        (Some(user), _) => Some(user),
        (None, Some(address)) => index.user_of(address)?,
        (None, None) => bail!("--address or --user"),
    };
    let pending = match args.address {
        Some(address) => index.pending(address)?.len() as u64,
        None => 0,
    };
    let found = match user {
        Some(user) => index.account_txs(user, None, true, args.limit)?,
        None => Vec::new(),
    };
    let read = if args.with_txs {
        read_txs(&args.log, &found.iter().map(|f| f.0).collect::<Vec<_>>())?
    } else {
        HashMap::new()
    };
    let txs = found
        .into_iter()
        .map(|(pos, logs)| AccountTx {
            block: pos.block,
            tx: pos.tx,
            logs,
            hash: read.get(&pos).map(|t| t.0),
            from: read.get(&pos).map(|t| t.1),
        })
        .collect();
    Ok(AccountReport {
        user,
        pending,
        coverage: index.coverage(Table::Acct)?,
        txs,
    })
}

/// Each position's transaction hash and sender, read from the log. The blocks between the first and the last
/// position are read, which suits the newest transactions of an account and not a spread over the whole log.
fn read_txs(log: &Path, positions: &[Pos]) -> eyre::Result<HashMap<Pos, (B256, Address)>> {
    let (Some(first), Some(last)) = (
        positions.iter().map(|p| p.block).min(),
        positions.iter().map(|p| p.block).max(),
    ) else {
        return Ok(HashMap::new());
    };
    let wanted: HashSet<Pos> = positions.iter().copied().collect();
    let mut out = HashMap::new();
    for block in Reader::open(log)?.blocks(u64::from(first), u64::from(last)) {
        let block = block?;
        for tx in &block.txs {
            let pos = Pos {
                block: block.number as u32,
                tx: tx.tx_index as u16,
            };
            if wanted.contains(&pos) {
                out.insert(pos, (tx.tx_hash, tx.from));
            }
        }
    }
    Ok(out)
}

/// A transaction found.
#[derive(Debug, Serialize)]
pub struct TxFound {
    /// Block.
    pub block: u32,
    /// Transaction index.
    pub tx: u16,
    /// Block timestamp.
    pub timestamp: u64,
    /// Sender.
    pub from: Address,
    /// Logs of tracked contracts.
    pub logs: usize,
}

/// Result of `index tx`.
#[derive(Debug, Serialize)]
pub struct TxReport {
    /// Positions whose hash starts like the one asked for.
    pub candidates: usize,
    /// The one whose full hash matches, read from the log.
    pub found: Option<TxFound>,
    /// The range the index answers for: absence means absence inside it only.
    pub coverage: Vec<(u64, u64)>,
}

/// `index tx`.
pub fn tx(args: &TxArgs) -> eyre::Result<TxReport> {
    let index = open(&args.log)?;
    let candidates = index.tx_candidates(args.hash)?;
    let reader = Reader::open(&args.log)?;
    let mut found = None;
    for pos in &candidates {
        let block = u64::from(pos.block);
        for b in reader.blocks(block, block) {
            let b = b?;
            if let Some(t) = b
                .txs
                .iter()
                .find(|t| u16::try_from(t.tx_index) == Ok(pos.tx) && t.tx_hash == args.hash)
            {
                found = Some(TxFound {
                    block: pos.block,
                    tx: pos.tx,
                    timestamp: b.timestamp,
                    from: t.from,
                    logs: t.logs.len(),
                });
            }
        }
    }
    Ok(TxReport {
        candidates: candidates.len(),
        found,
        coverage: index.coverage(Table::Txh)?,
    })
}

/// Entry counts of the tables a scan can predict.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct Totals {
    /// `acct` entries.
    pub acct: u64,
    /// `addr` entries.
    pub addr: u64,
    /// `pend` entries.
    pub pend: u64,
    /// `txh` entries.
    pub txh: u64,
    /// `kind` entries.
    pub kind: u64,
}

/// Result of `index check`.
#[derive(Debug, Serialize)]
pub struct CheckReport {
    /// Blocks scanned.
    pub blocks: u64,
    /// What the scan expects.
    pub expected: Totals,
    /// What the index holds.
    pub found: Totals,
    /// Accounts whose whole list was compared through `account_txs`.
    pub accounts_checked: usize,
    /// Hashes found through `tx_candidates`.
    pub hashes_checked: usize,
    /// Random hashes that were absent.
    pub absent_checked: usize,
    /// Event kinds compared through `blocks_with`.
    pub topics_checked: usize,
    /// How many things differed.
    pub difference_count: u64,
    /// The first of them.
    pub differences: Vec<String>,
}

struct Diffs {
    count: u64,
    first: Vec<String>,
}

impl Diffs {
    fn add(&mut self, what: impl Into<String>) {
        self.count += 1;
        if self.first.len() < 20 {
            self.first.push(what.into());
        }
    }

    /// Compares two lists sorted by key.
    fn compare<K: Ord + Debug, V: PartialEq + Debug>(
        &mut self,
        table: &str,
        expected: &[(K, V)],
        found: &[(K, V)],
    ) {
        let (mut e, mut f) = (0, 0);
        while e < expected.len() || f < found.len() {
            match (expected.get(e), found.get(f)) {
                (Some(x), Some(y)) if x.0 == y.0 => {
                    if x.1 != y.1 {
                        self.add(format!(
                            "{table} {:?}: expected {:?}, found {:?}",
                            x.0, x.1, y.1
                        ));
                    }
                    e += 1;
                    f += 1;
                }
                (Some(x), Some(y)) if x.0 < y.0 => {
                    self.add(format!("{table} {:?} is missing from the index", x.0));
                    e += 1;
                }
                (Some(_) | None, Some(y)) => {
                    self.add(format!(
                        "{table} {:?} is in the index and not in the log",
                        y.0
                    ));
                    f += 1;
                }
                (Some(x), None) => {
                    self.add(format!("{table} {:?} is missing from the index", x.0));
                    e += 1;
                }
                (None, None) => break,
            }
        }
    }
}

struct Rng(u64);

impl Rng {
    const fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

type Pending = (Address, u32, u16);

/// What the log says the index should hold, made without the builder: the registrations first, then each
/// transaction on its own.
struct Scan {
    users: HashMap<Address, u32>,
    acct: Vec<(u32, u32, u16, u8)>,
    pend: Vec<Pending>,
    txh: Vec<([u8; 8], u32, u16)>,
    kind: HashMap<([u8; 4], u32), (B256, u32)>,
    blocks: u64,
}

fn scan(log: &Path, ranges: &[(u64, u64)]) -> eyre::Result<Scan> {
    let reader = Reader::open(log)?;
    let mut users: HashMap<Address, u32> = HashMap::new();
    for &(from, to) in ranges {
        for block in reader.blocks(from, to) {
            for tx in &block?.txs {
                for l in &tx.logs {
                    if let Some((address, user)) = decode_raw(&l.topics, &l.data)
                        .ok()
                        .as_ref()
                        .and_then(registers)
                    {
                        users.entry(address).or_insert(user);
                    }
                }
            }
        }
    }
    let mut s = Scan {
        users,
        acct: Vec::new(),
        pend: Vec::new(),
        txh: Vec::new(),
        kind: HashMap::new(),
        blocks: 0,
    };
    for &(from, to) in ranges {
        for block in reader.blocks(from, to) {
            let block = block?;
            s.blocks += 1;
            let number = block.number as u32;
            for tx in &block.txs {
                let tx_index = tx.tx_index as u16;
                s.txh.push((
                    [
                        tx.tx_hash[0],
                        tx.tx_hash[1],
                        tx.tx_hash[2],
                        tx.tx_hash[3],
                        tx.tx_hash[4],
                        tx.tx_hash[5],
                        tx.tx_hash[6],
                        tx.tx_hash[7],
                    ],
                    number,
                    tx_index,
                ));
                let mut per_user: HashMap<u32, u16> = HashMap::new();
                let mut per_address: HashSet<Address> = HashSet::new();
                for l in &tx.logs {
                    if let Some(t0) = l.topics.first() {
                        s.kind
                            .entry(([t0[0], t0[1], t0[2], t0[3]], number))
                            .or_insert((*t0, 0))
                            .1 += 1;
                    }
                    let mut names = Vec::new();
                    if let Ok(event) = decode_raw(&l.topics, &l.data) {
                        named(&event, &mut names);
                    }
                    let mut log_users = HashSet::new();
                    for name in names {
                        match name {
                            Named::User(user) => {
                                log_users.insert(user);
                            }
                            Named::Address(a) => match s.users.get(&a) {
                                Some(user) => {
                                    log_users.insert(*user);
                                }
                                None => {
                                    per_address.insert(a);
                                }
                            },
                        }
                    }
                    for user in log_users {
                        *per_user.entry(user).or_default() += 1;
                    }
                }
                s.acct.extend(
                    per_user
                        .into_iter()
                        .map(|(u, c)| (u, number, tx_index, u8::try_from(c).unwrap_or(u8::MAX))),
                );
                s.pend
                    .extend(per_address.into_iter().map(|a| (a, number, tx_index)));
            }
        }
    }
    s.acct.sort_unstable();
    s.pend.sort_unstable();
    s.txh.sort_unstable();
    Ok(s)
}

/// `index check`.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn check(args: &CheckArgs) -> eyre::Result<CheckReport> {
    let index = open(&args.log)?;
    let mut diffs = Diffs {
        count: 0,
        first: Vec::new(),
    };
    let ranges = index.coverage(Table::Acct)?;
    if ranges.is_empty() {
        bail!("the index covers nothing");
    }
    for table in [Table::Txh, Table::Kind] {
        if index.coverage(table)? != ranges {
            diffs.add(format!(
                "{table:?} covers {:?}, Acct {ranges:?}",
                index.coverage(table)?
            ));
        }
    }
    let s = scan(&args.log, &ranges)?;

    // Whole tables, entry by entry.
    let expected_acct: Vec<((u32, Pos), u8)> = s
        .acct
        .iter()
        .map(|&(u, block, tx, c)| ((u, Pos { block, tx }), c))
        .collect();
    let mut found_acct = Vec::new();
    index.visit("acct", |k, v| {
        found_acct.push((
            (
                u32::from_be_bytes([k[0], k[1], k[2], k[3]]),
                keys::acct_pos(k),
            ),
            v[0],
        ))
    })?;
    diffs.compare("acct", &expected_acct, &found_acct);

    let mut expected_addr: Vec<(Address, u32)> = s.users.iter().map(|(a, u)| (*a, *u)).collect();
    expected_addr.sort_unstable();
    let mut found_addr = Vec::new();
    index.visit("addr", |k, v| {
        found_addr.push((
            Address::from_slice(k),
            u32::from_be_bytes([v[0], v[1], v[2], v[3]]),
        ))
    })?;
    diffs.compare("addr", &expected_addr, &found_addr);

    let expected_pend: Vec<((Address, Pos), ())> = s
        .pend
        .iter()
        .map(|&(a, block, tx)| ((a, Pos { block, tx }), ()))
        .collect();
    let mut found_pend = Vec::new();
    index.visit("pend", |k, _| {
        found_pend.push(((Address::from_slice(&k[..20]), keys::pend_pos(k)), ()))
    })?;
    diffs.compare("pend", &expected_pend, &found_pend);

    let expected_txh: Vec<(([u8; 8], Pos), ())> = s
        .txh
        .iter()
        .map(|&(h, block, tx)| ((h, Pos { block, tx }), ()))
        .collect();
    let mut found_txh = Vec::new();
    index.visit("txh", |k, _| {
        found_txh.push(((k[..8].try_into().unwrap_or([0; 8]), keys::txh_pos(k)), ()))
    })?;
    diffs.compare("txh", &expected_txh, &found_txh);

    let mut expected_kind: Vec<(([u8; 4], u32), u16)> = s
        .kind
        .iter()
        .map(|(k, (_, c))| (*k, u16::try_from(*c).unwrap_or(u16::MAX)))
        .collect();
    expected_kind.sort_unstable();
    let mut found_kind = Vec::new();
    index.visit("kind", |k, v| {
        found_kind.push((
            (k[..4].try_into().unwrap_or([0; 4]), keys::kind_block(k)),
            u16::from_be_bytes([v[0], v[1]]),
        ))
    })?;
    diffs.compare("kind", &expected_kind, &found_kind);

    // The queries, sampled.
    let mut rng = Rng(args.seed.max(1));
    let mut per_user: HashMap<u32, usize> = HashMap::new();
    for e in &s.acct {
        *per_user.entry(e.0).or_default() += 1;
    }
    let mut users: Vec<(u32, usize)> = per_user.into_iter().collect();
    users.sort_unstable_by_key(|u| (std::cmp::Reverse(u.1), u.0));
    let mut sample: Vec<u32> = users
        .iter()
        .take(20.min(args.accounts))
        .map(|u| u.0)
        .collect();
    while sample.len() < args.accounts.min(users.len()) {
        let u = users[(rng.next() % users.len() as u64) as usize].0;
        if !sample.contains(&u) {
            sample.push(u);
        }
    }
    for &user in &sample {
        let want: Vec<(Pos, u8)> = {
            let lo = s.acct.partition_point(|e| e.0 < user);
            let hi = s.acct.partition_point(|e| e.0 <= user);
            s.acct[lo..hi]
                .iter()
                .rev()
                .map(|e| {
                    (
                        Pos {
                            block: e.1,
                            tx: e.2,
                        },
                        e.3,
                    )
                })
                .collect()
        };
        let mut got = Vec::new();
        let mut cursor = None;
        loop {
            let page = index.account_txs(user, cursor, true, 100_000)?;
            let Some(last) = page.last() else { break };
            cursor = Some(last.0);
            got.extend(page);
        }
        if got != want {
            diffs.add(format!(
                "account_txs({user}) returned {} entries, the log has {}",
                got.len(),
                want.len()
            ));
        }
    }

    // Hashes drawn from the log, by their position in it.
    let mut hashes_checked = 0;
    let mut want_hash: HashMap<Pos, ()> = HashMap::new();
    let total = s.txh.len();
    let mut chosen: Vec<usize> = if args.hashes >= total {
        (0..total).collect()
    } else {
        (0..args.hashes)
            .map(|_| (rng.next() % total as u64) as usize)
            .collect()
    };
    chosen.sort_unstable();
    chosen.dedup();
    for &i in &chosen {
        let (_, block, tx) = s.txh[i];
        want_hash.insert(Pos { block, tx }, ());
    }
    let reader = Reader::open(&args.log)?;
    for &(from, to) in &ranges {
        for block in reader.blocks(from, to) {
            let block = block?;
            for t in &block.txs {
                let pos = Pos {
                    block: block.number as u32,
                    tx: t.tx_index as u16,
                };
                if want_hash.contains_key(&pos) {
                    hashes_checked += 1;
                    if !index.tx_candidates(t.tx_hash)?.contains(&pos) {
                        diffs.add(format!(
                            "tx_candidates does not list {pos:?} for {}",
                            t.tx_hash
                        ));
                    }
                }
            }
        }
    }
    let mut absent_checked = 0;
    for _ in 0..args.misses {
        let mut h = [0u8; 32];
        for c in h.chunks_mut(8) {
            c.copy_from_slice(&rng.next().to_le_bytes());
        }
        absent_checked += 1;
        if !index.tx_candidates(B256::from(h))?.is_empty() {
            diffs.add(format!(
                "tx_candidates lists a hash drawn at random: {}",
                B256::from(h)
            ));
        }
    }

    // Event kinds, over each covered range.
    let mut topics: HashMap<[u8; 4], B256> = HashMap::new();
    for ((prefix, _), (t0, _)) in &s.kind {
        topics.entry(*prefix).or_insert(*t0);
    }
    for (&prefix, &topic0) in &topics {
        let mut want: Vec<(u64, u16)> = s
            .kind
            .iter()
            .filter(|((p, _), _)| *p == prefix)
            .map(|((_, block), (_, c))| (u64::from(*block), u16::try_from(*c).unwrap_or(u16::MAX)))
            .collect();
        want.sort_unstable();
        let mut got = Vec::new();
        for &(from, to) in &ranges {
            got.extend(index.blocks_with(topic0, from, to, usize::MAX)?);
        }
        if got != want {
            diffs.add(format!(
                "blocks_with({topic0}) returned {} blocks, the log has {}",
                got.len(),
                want.len()
            ));
        }
    }

    Ok(CheckReport {
        blocks: s.blocks,
        expected: Totals {
            acct: expected_acct.len() as u64,
            addr: expected_addr.len() as u64,
            pend: expected_pend.len() as u64,
            txh: expected_txh.len() as u64,
            kind: expected_kind.len() as u64,
        },
        found: Totals {
            acct: found_acct.len() as u64,
            addr: found_addr.len() as u64,
            pend: found_pend.len() as u64,
            txh: found_txh.len() as u64,
            kind: found_kind.len() as u64,
        },
        accounts_checked: sample.len(),
        hashes_checked,
        absent_checked,
        topics_checked: topics.len(),
        difference_count: diffs.count,
        differences: diffs.first,
    })
}
