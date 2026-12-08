use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
    path::Path,
};

use alloy::primitives::{Address, B256};
use eyre::bail;
use rise_log::Reader;
use risex_abi::decode_raw;
use risex_index::{
    Named, Pos, Table,
    build::{AnchorRegistry, anchor_registry, newest_anchor},
    keys, named, registers,
};
use serde::Serialize;

use super::{CheckArgs, open};

/// How many of the busiest accounts `--accounts` takes first, before the rest are drawn at random: the figure the
/// flag's help gives.
pub(super) const BUSIEST: usize = 20;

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
    /// How many things differed.
    pub difference_count: u64,
    /// The first of them.
    pub differences: Vec<String>,
    /// Said when the newest anchor is another reducer's: the check cannot read it, so it expects the addresses of
    /// events alone, and an index that a build which read the anchor seeded differs by the anchor's registry. Those
    /// differences count: the command still exits 1 over such an index until it is rebuilt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_aside_anchor: Option<String>,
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
    /// Registrations that disagree with an earlier source for the same address.
    conflicts: Vec<String>,
    acct: Vec<(u32, u32, u16, u8)>,
    pend: Vec<Pending>,
    txh: Vec<([u8; 8], u32, u16)>,
    blocks: u64,
    /// See [`Registry::set_aside`].
    set_aside: Option<String>,
}

/// What `registry` found besides the table.
struct Registry {
    users: HashMap<Address, u32>,
    /// Registrations that disagree with an earlier source for the same address.
    conflicts: Vec<String>,
    /// What is said of a newest anchor that another reducer wrote, which was not read.
    set_aside: Option<String>,
}

/// The address table of the log: the registry of the newest anchor first, then the registration events, two
/// sources of one table, with the registrations that disagree with an earlier source.
fn registry(log: &Path, reader: &Reader, ranges: &[(u64, u64)]) -> eyre::Result<Registry> {
    let mut users: HashMap<Address, u32> = HashMap::new();
    let mut conflicts = Vec::new();
    let mut set_aside = None;
    // The builder's seed sets another reducer's anchor aside from its header, with no failure, and so does this: its
    // registry is not read, and the table expected has the addresses of events alone. An index that a build which could
    // read the anchor seeded holds that registry too, and differs by it: nothing here can tell those addresses from a
    // real difference (the anchor is not decoded), so the report says it. A damaged anchor is a failure here too.
    if let Some(block) = newest_anchor(log)? {
        match anchor_registry(log, block)? {
            AnchorRegistry::Read(registry) => users.extend(registry),
            AnchorRegistry::SetAside(refusal) => {
                let reducer = refusal
                    .other_reducer()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                set_aside = Some(format!(
                    "the newest anchor, at block {block}, is set aside ({reducer}): the addresses of its registry \
                     that a build which read it seeded show as \"in the index and not in the log\" until the index \
                     is rebuilt"
                ));
            }
        }
    }
    for &(from, to) in ranges {
        for block in reader.blocks(from, to) {
            for tx in &block?.txs {
                for l in &tx.logs {
                    if let Some((address, user)) = decode_raw(&l.topics, &l.data)
                        .ok()
                        .as_ref()
                        .and_then(registers)
                    {
                        let known = *users.entry(address).or_insert(user);
                        if known != user {
                            conflicts.push(format!(
                                "{address} is user {known} in the anchor or an earlier event and user {user} in a registration event"
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(Registry {
        users,
        conflicts,
        set_aside,
    })
}

fn scan(log: &Path, ranges: &[(u64, u64)]) -> eyre::Result<Scan> {
    let reader = Reader::open(log)?;
    let Registry {
        users,
        conflicts,
        set_aside,
    } = registry(log, &reader, ranges)?;
    let mut s = Scan {
        users,
        conflicts,
        set_aside,
        acct: Vec::new(),
        pend: Vec::new(),
        txh: Vec::new(),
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
                    tx.tx_hash[..8].try_into().expect("8 bytes"),
                    number,
                    tx_index,
                ));
                let mut per_user: HashMap<u32, u16> = HashMap::new();
                let mut per_address: HashSet<Address> = HashSet::new();
                for l in &tx.logs {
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
    if index.coverage(Table::Txh)? != ranges {
        diffs.add(format!(
            "Txh covers {:?}, Acct {ranges:?}",
            index.coverage(Table::Txh)?
        ));
    }
    let s = scan(&args.log, &ranges)?;
    for conflict in &s.conflicts {
        diffs.add(conflict.clone());
    }

    // Whole tables, entry by entry.
    let expected_acct: Vec<((u32, Pos), u8)> = s
        .acct
        .iter()
        .map(|&(u, block, tx, c)| ((u, Pos { block, tx }), c))
        .collect();
    let mut found_acct = Vec::new();
    index.visit(Table::Acct.name(), |k, v| {
        found_acct.push((
            (
                u32::from_be_bytes([k[0], k[1], k[2], k[3]]),
                keys::acct_pos(k),
            ),
            v[0],
        ))
    })?;
    diffs.compare(Table::Acct.name(), &expected_acct, &found_acct);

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
    index.visit(Table::Txh.name(), |k, _| {
        found_txh.push(((k[..8].try_into().unwrap_or([0; 8]), keys::txh_pos(k)), ()))
    })?;
    diffs.compare(Table::Txh.name(), &expected_txh, &found_txh);

    // The queries, sampled.
    // A xorshift stays at 0 once it is there: the flag refuses 0, and a caller that passes it gets seed 1.
    let mut rng = Rng(args.seed.max(1));
    let mut per_user: HashMap<u32, usize> = HashMap::new();
    for e in &s.acct {
        *per_user.entry(e.0).or_default() += 1;
    }
    let mut users: Vec<(u32, usize)> = per_user.into_iter().collect();
    users.sort_unstable_by_key(|u| (std::cmp::Reverse(u.1), u.0));
    let mut sample: Vec<u32> = users
        .iter()
        .take(BUSIEST.min(args.accounts))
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

    Ok(CheckReport {
        blocks: s.blocks,
        expected: Totals {
            acct: expected_acct.len() as u64,
            addr: expected_addr.len() as u64,
            pend: expected_pend.len() as u64,
            txh: expected_txh.len() as u64,
        },
        found: Totals {
            acct: found_acct.len() as u64,
            addr: found_addr.len() as u64,
            pend: found_pend.len() as u64,
            txh: found_txh.len() as u64,
        },
        accounts_checked: sample.len(),
        hashes_checked,
        absent_checked,
        difference_count: diffs.count,
        differences: diffs.first,
        set_aside_anchor: s.set_aside,
    })
}
