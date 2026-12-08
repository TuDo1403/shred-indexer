//! The store: tables in one `RocksDB`, coverage per table, and the queries.
//!
//! One process writes ([`Index::open`]); any number of others read ([`Index::open_read_only`]) through a
//! `RocksDB` secondary instance that catches up with [`Index::refresh`]. A secondary needs a directory of its own
//! for its bookkeeping; it is made inside the store's directory and removed when the reader is dropped.

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use alloy::primitives::{Address, B256};
use risex_state::reduce::Inexact;
use rocksdb::{
    BlockBasedOptions, ColumnFamilyDescriptor, DB, DBCompressionType, Direction, IteratorMode,
    Options, ReadOptions, SliceTransform, WriteBatch,
};

use crate::history::{HACC, HBLK, HLEG, HMKT};
use crate::{
    BUILDER_VERSION, Pos, keys,
    ranges::{first_outside, merge},
};

mod reader;
use reader::Follower;

/// A table that has a coverage: the block ranges it answers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Table {
    /// An account's transactions.
    Acct,
    /// Transactions by hash.
    Txh,
    /// The positions the reducer could not make exact. It is also the coverage of the history tables, which
    /// the same inexact pass writes: a block the pass covers has its values in all of them.
    Inex,
}

impl Table {
    /// Every table that has a coverage, in the order the service's status and `index stat` list them.
    pub const ALL: [Self; 3] = [Self::Acct, Self::Txh, Self::Inex];

    /// The table's name: that of its column family, and the one [`TABLES`] lists.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Acct => ACCT,
            Self::Txh => TXH,
            Self::Inex => INEX,
        }
    }

    /// The byte under which the table's coverage is kept.
    const fn id(self) -> u8 {
        match self {
            Self::Acct => 0,
            Self::Txh => 1,
            // 2 was `kind`, which no reader used ([`LEGACY_KIND_COV`]).
            Self::Inex => 3,
        }
    }
}

/// Why a query or a write failed.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    /// The table does not cover the block: the first one asked for that it lacks.
    #[error("{table:?} does not cover block {block}")]
    NotCovered {
        /// The table asked.
        table: Table,
        /// The first block of the range that the table does not hold.
        block: u64,
    },
    /// A registration disagrees with what the index already holds for the address: the registry gives an
    /// address one id and never changes it, so one of the two sources is wrong and neither is preferred.
    #[error("{address} is user {stored} in the index and user {found} in {origin}")]
    RegistryConflict {
        /// The address.
        address: Address,
        /// The user id the index holds for it.
        stored: u32,
        /// The user id the other source gives it.
        found: u32,
        /// Where `found` comes from.
        origin: String,
    },
    /// An anchor could not be listed or read.
    #[error("anchor: {0}")]
    Anchor(String),
    /// The engine failed.
    #[error("engine: {0}")]
    Engine(#[from] rocksdb::Error),
    /// The disk failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// A stored value that does not parse.
    #[error("corrupt {0}")]
    Corrupt(&'static str),
    /// The event log could not be read.
    #[error("log: {0}")]
    Log(#[from] rise_log::LogError),
    /// A number that does not fit its key: the builder stops instead of truncating it.
    #[error("too many {0}")]
    Overflow(&'static str),
}

/// A position the reducer could not make exact, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InexactMark {
    /// The user whose position it is.
    pub user: u32,
    /// The transaction that made it inexact.
    pub pos: Pos,
    /// The market.
    pub market: u16,
    /// The reason the reducer gave.
    pub reason: Inexact,
}

/// The names of the tables, for [`Index::visit`]: `acct`, `addr`, `txh`, `inex`, `pend`, the history
/// tables `hacc`, `hleg`, `hmkt` and `hblk`, and the coverage, `cov`.
pub const TABLES: [&str; 10] = [ACCT, ADDR, TXH, INEX, PEND, HACC, HLEG, HMKT, HBLK, COV];

const ACCT: &str = "acct";
const ADDR: &str = "addr";
const TXH: &str = "txh";
/// A column family that builder version 3 and older kept and nothing reads. `RocksDB` opens a store only with
/// all its families, so an old store is opened with it and the writer drops it.
const LEGACY_KIND: &str = "kind";
/// The key under which a builder of version 3 or older kept `kind`'s coverage: dropped with the other tables
/// of a version change, or it would stay in `cov` for good.
const LEGACY_KIND_COV: u8 = 2;
const INEX: &str = "inex";
const PEND: &str = "pend";
const COV: &str = "cov";
/// The tables of the event pass, written together. The inexact pass's tables have their own coverage.
const EVENT_TABLES: [&str; 4] = [ACCT, ADDR, TXH, PEND];
/// The tables of the inexact pass: `inex` and the history tables, dropped and covered together.
const INEXACT_TABLES: [&str; 5] = [INEX, HACC, HLEG, HMKT, HBLK];

/// The store. Reads and writes go through `&self`: `RocksDB` is thread safe.
#[derive(Debug)]
pub struct Index {
    pub(crate) db: DB,
    /// The builder version this handle stamps on what it writes.
    version: u32,
    /// A reader's bookkeeping; `None` for the writer.
    secondary: Option<Follower>,
    /// The block of the anchor whose registry the builder has read into `addr` through this handle, or
    /// `u64::MAX` for none: a pass that finds the same newest anchor does not read the snapshot again.
    seeded: AtomicU64,
    /// The anchors whose ranges the builder has said it sets aside through this handle (the seed for the newest
    /// anchor, the inexact pass for any): a service passes every minute on one handle, and says each once.
    aside: Mutex<BTreeSet<u64>>,
}

/// A column family with its keys' fixed prefix: a prefix bloom makes a scan for a user, a hash or an address skip
/// the files that hold none. Values are zstd-compressed: entries are repetitive (one account, rising positions).
fn cf_options(prefix: Option<usize>) -> Options {
    let mut o = Options::default();
    o.set_compression_type(DBCompressionType::Zstd);
    if let Some(n) = prefix {
        o.set_prefix_extractor(SliceTransform::create_fixed_prefix(n));
        let mut table = BlockBasedOptions::default();
        table.set_bloom_filter(10.0, false);
        table.set_whole_key_filtering(false);
        o.set_block_based_table_factory(&table);
        o.set_memtable_prefix_bloom_ratio(0.1);
    }
    o
}

fn descriptors() -> Vec<ColumnFamilyDescriptor> {
    [
        (ACCT, Some(4)),
        (ADDR, None),
        (TXH, Some(8)),
        (INEX, Some(4)),
        (PEND, Some(20)),
        (HACC, Some(4)),
        (HLEG, Some(6)),
        (HMKT, Some(2)),
        (HBLK, None),
        (COV, None),
    ]
    .into_iter()
    .map(|(name, prefix)| ColumnFamilyDescriptor::new(name, cf_options(prefix)))
    .collect()
}

/// The families to open in the store at `dir`: ours, and `kind` where an older writer left it.
fn families(dir: &Path) -> Vec<ColumnFamilyDescriptor> {
    let mut all = descriptors();
    let old = DB::list_cf(&Options::default(), dir)
        .is_ok_and(|have| have.iter().any(|name| name == LEGACY_KIND));
    if old {
        all.push(ColumnFamilyDescriptor::new(LEGACY_KIND, Options::default()));
    }
    all
}

/// A key of a table has the length its layout says (`keys.rs`): one that has not comes from another layout or
/// from damage, and its position would be read out of the wrong bytes, or past its end.
pub(crate) const fn whole<'a>(
    key: &'a [u8],
    len: usize,
    what: &'static str,
) -> Result<&'a [u8], IndexError> {
    if key.len() == len {
        Ok(key)
    } else {
        Err(IndexError::Corrupt(what))
    }
}

fn block32(block: u64) -> u32 {
    u32::try_from(block).unwrap_or(u32::MAX)
}

/// What the writer keeps of its write-ahead log before `RocksDB` flushes the families that hold the oldest of it.
///
/// Every batch writes `cov`, which never fills its write buffer, and a log file stays until every family with an entry
/// in it is flushed: with the default cap (about 5.6 GB here) a pass kept every file since it began, and a reader's
/// open replays them all (`reader.rs` has the cost). 64 MB is above the batch of the inexact pass (46 MB on average for
/// 1,000 blocks of `mainnet-r6`). The log kept is the cap and the batch being written, which can pass the average:
/// 68 to 128 MB in passes of that log stopped after 20 to 45 s, against 263 to 575 MB without the cap; the pass is as
/// fast (55.5 s and 56.1 s, medians of three).
const MAX_WAL_BYTES: u64 = 64 << 20;

/// The writer's own information log (`LOG` in the store's directory) is rolled at this size, and [`LOG_FILES_KEPT`] of
/// the old ones are kept: it dumps the families' statistics every 10 minutes (21 KB each), nothing else rolls it, and
/// flushes and compactions stay at the information level, as an operator explaining a stall reads them.
const LOG_FILE_BYTES: usize = 4 << 20;
const LOG_FILES_KEPT: usize = 2;

impl Index {
    /// Opens the store in `dir`, creating it, as the one writer.
    pub fn open(dir: &Path) -> Result<Self, IndexError> {
        Self::open_versioned(dir, BUILDER_VERSION)
    }

    /// [`Self::open`] for a builder of another version; what it writes carries that version.
    pub fn open_versioned(dir: &Path, version: u32) -> Result<Self, IndexError> {
        let mut o = Options::default();
        o.create_if_missing(true);
        o.create_missing_column_families(true);
        o.set_max_total_wal_size(MAX_WAL_BYTES);
        o.set_max_log_file_size(LOG_FILE_BYTES);
        o.set_keep_log_file_num(LOG_FILES_KEPT);
        let mut db = DB::open_cf_descriptors(&o, dir, families(dir))?;
        if db.cf_handle(LEGACY_KIND).is_some() {
            db.drop_cf(LEGACY_KIND)?;
        }
        Ok(Self {
            db,
            version,
            secondary: None,
            seeded: AtomicU64::new(u64::MAX),
            aside: Mutex::default(),
        })
    }

    /// The anchor whose registry the builder has read into `addr` through this handle.
    pub(crate) fn seeded(&self) -> Option<u64> {
        Some(self.seeded.load(Ordering::Relaxed)).filter(|&block| block != u64::MAX)
    }

    pub(crate) fn set_seeded(&self, block: u64) {
        self.seeded.store(block, Ordering::Relaxed);
    }

    /// Whether this handle has not yet said that the range of `anchor` is set aside; counts it said.
    pub(crate) fn first_aside(&self, anchor: u64) -> bool {
        self.aside
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(anchor)
    }

    /// An empty batch of writes.
    pub fn batch(&self) -> Batch<'_> {
        Batch {
            index: self,
            wb: WriteBatch::default(),
        }
    }

    /// Writes `batch` and merges `covers` into the coverage of their tables, all in one atomic write: a kill at
    /// any moment leaves the store answering for exactly what its coverage says.
    pub fn write(
        &self,
        mut batch: Batch<'_>,
        covers: &[(Table, u64, u64)],
    ) -> Result<(), IndexError> {
        let mut merged: Vec<(Table, Vec<(u64, u64)>)> = Vec::new();
        for &(table, from, to) in covers {
            let at = match merged.iter().position(|m| m.0 == table) {
                Some(at) => at,
                None => {
                    merged.push((table, self.coverage(table)?));
                    merged.len() - 1
                }
            };
            merged[at].1.push((from, to));
        }
        let cov = self.cf(COV);
        for (table, ranges) in merged {
            let mut v = self.version.to_be_bytes().to_vec();
            for (from, to) in merge(ranges) {
                v.extend_from_slice(&from.to_be_bytes());
                v.extend_from_slice(&to.to_be_bytes());
            }
            batch.wb.put_cf(cov, [table.id()], v);
        }
        self.db.write(batch.wb)?;
        Ok(())
    }

    pub(crate) fn cf(&self, name: &str) -> &rocksdb::ColumnFamily {
        // The families are created by `open`, and a secondary lists the same ones.
        self.db.cf_handle(name).expect("column family exists")
    }

    /// The inclusive block ranges the table covers, ascending, touching ranges merged.
    pub fn coverage(&self, table: Table) -> Result<Vec<(u64, u64)>, IndexError> {
        let Some(v) = self.db.get_cf(self.cf(COV), [table.id()])? else {
            return Ok(Vec::new());
        };
        // What another builder version wrote is not trusted: the table is not covered until its own builder
        // has dropped it and built it again.
        if v.get(..4) != Some(&self.version.to_be_bytes()[..]) {
            return Ok(Vec::new());
        }
        let body = v.get(4..).ok_or(IndexError::Corrupt("coverage"))?;
        if body.len() % 16 != 0 {
            return Err(IndexError::Corrupt("coverage"));
        }
        Ok(body
            .chunks_exact(16)
            .map(|c| {
                let word =
                    |s: &[u8]| u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
                (word(&c[..8]), word(&c[8..]))
            })
            .collect())
    }

    /// The builder version that wrote the table's coverage, if it has any.
    pub fn stored_version(&self, table: Table) -> Result<Option<u32>, IndexError> {
        let Some(v) = self.db.get_cf(self.cf(COV), [table.id()])? else {
            return Ok(None);
        };
        let b: [u8; 4] = v
            .get(..4)
            .and_then(|s| s.try_into().ok())
            .ok_or(IndexError::Corrupt("coverage"))?;
        Ok(Some(u32::from_be_bytes(b)))
    }

    /// Drops the tables that a builder of another version wrote, with their coverage, in one write; until a
    /// build returns their coverage, queries on them are [`IndexError::NotCovered`]. Returns whether it dropped.
    pub fn drop_stale(&self) -> Result<bool, IndexError> {
        let differs = |table| -> Result<bool, IndexError> {
            Ok(self
                .stored_version(table)?
                .is_some_and(|v| v != self.version))
        };
        // The event pass's tables are written together; the inexact pass's have their own coverage, `inex`'s.
        let event = differs(Table::Acct)? || differs(Table::Txh)?;
        let inex = differs(Table::Inex)?;
        let stale = event || inex;
        if stale {
            let mut wb = WriteBatch::default();
            let (mut tables, mut covers) = (Vec::new(), Vec::new());
            if event {
                tables.extend(EVENT_TABLES);
                covers.extend([Table::Acct, Table::Txh]);
            }
            if inex {
                tables.extend(INEXACT_TABLES);
                covers.push(Table::Inex);
            }
            // Every key is shorter than 32 bytes and starts with a number: this range holds them all.
            for name in tables {
                wb.delete_range_cf(self.cf(name), &[0u8][..], &[0xff; 32][..]);
            }
            for table in covers {
                wb.delete_cf(self.cf(COV), [table.id()]);
            }
            wb.delete_cf(self.cf(COV), [LEGACY_KIND_COV]);
            self.db.write(wb)?;
            // The registry it seeded went with `addr`.
            self.seeded.store(u64::MAX, Ordering::Relaxed);
        }
        Ok(stale)
    }

    /// Calls `f` with every key and value of the table `name`, in key order. The names are those of
    /// [`TABLES`].
    pub fn visit(&self, name: &str, mut f: impl FnMut(&[u8], &[u8])) -> Result<(), IndexError> {
        for item in self.db.iterator_cf(self.cf(name), IteratorMode::Start) {
            let (k, v) = item?;
            f(&k, &v);
        }
        Ok(())
    }

    /// The bytes of the table's files on disk (what compaction has written; a memtable not yet flushed is not
    /// in it, see [`Self::flush`]).
    pub fn disk_bytes(&self, name: &str) -> Result<u64, IndexError> {
        Ok(self
            .db
            .property_int_value_cf(self.cf(name), "rocksdb.total-sst-files-size")?
            .unwrap_or(0))
    }

    /// Writes the memtables to files, so that a restart reads files and not the write-ahead log.
    pub fn flush(&self) -> Result<(), IndexError> {
        for name in TABLES {
            self.db.flush_cf(self.cf(name))?;
        }
        Ok(())
    }

    /// Drops `inex`, the history tables and their coverage in one write; the builder does this when what they
    /// cover is no longer inside the state ranges (a new anchor, a stop, a hole in the log or a segment of another
    /// contracts label inside it), and builds them again.
    pub fn drop_inex(&self) -> Result<(), IndexError> {
        let mut wb = WriteBatch::default();
        for name in INEXACT_TABLES {
            wb.delete_range_cf(self.cf(name), &[0u8][..], &[0xff; 32][..]);
        }
        wb.delete_cf(self.cf(COV), [Table::Inex.id()]);
        self.db.write(wb)?;
        Ok(())
    }

    /// The pending entries of an address: its transactions, and for each the users the same logs named, as
    /// the builder stored them.
    pub fn pending(&self, address: Address) -> Result<Vec<(Pos, Vec<u8>)>, IndexError> {
        let mut ro = ReadOptions::default();
        ro.set_prefix_same_as_start(true);
        let from = keys::pend(&address, Pos::MIN);
        let mut out = Vec::new();
        for item in self.db.iterator_cf_opt(
            self.cf(PEND),
            ro,
            IteratorMode::From(&from, Direction::Forward),
        ) {
            let (k, v) = item?;
            if k.get(..20) != Some(address.as_slice()) {
                break;
            }
            whole(&k, 26, "pend key")?;
            out.push((keys::pend_pos(&k), v.into_vec()));
        }
        Ok(out)
    }

    /// The number of logs the store holds for the account in the transaction; 0 when it has no entry.
    pub(crate) fn acct_count(&self, user: u32, pos: Pos) -> Result<u8, IndexError> {
        Ok(self
            .db
            .get_cf(self.cf(ACCT), keys::acct(user, pos))?
            .and_then(|v| v.first().copied())
            .unwrap_or(0))
    }

    /// `Ok` when `from..=to` lies inside one covered range, else the first block outside it.
    fn require(&self, table: Table, from: u64, to: u64) -> Result<(), IndexError> {
        match first_outside(&self.coverage(table)?, from, to) {
            Some(block) => Err(IndexError::NotCovered { table, block }),
            None => Ok(()),
        }
    }

    /// The user the address was registered as, if the store has seen the registration.
    pub fn user_of(&self, address: Address) -> Result<Option<u32>, IndexError> {
        let Some(v) = self.db.get_cf(self.cf(ADDR), address.as_slice())? else {
            return Ok(None);
        };
        let b: [u8; 4] = v
            .as_slice()
            .try_into()
            .map_err(|_| IndexError::Corrupt("addr"))?;
        Ok(Some(u32::from_be_bytes(b)))
    }

    /// The account's transactions with the number of its logs in each, newest first when `newest_first`,
    /// starting after `cursor` in that direction, at most `limit`.
    ///
    /// This is the raw walk: it states nothing about coverage, and the table may hold a part of the log only.
    /// A service uses [`Self::account_txs_in`], which answers only inside a covered range.
    pub fn account_txs(
        &self,
        user: u32,
        cursor: Option<Pos>,
        newest_first: bool,
        limit: usize,
    ) -> Result<Vec<(Pos, u8)>, IndexError> {
        self.walk_acct(user, cursor, newest_first, limit, (0, u32::MAX))
    }

    /// The account's transactions in blocks `from..=to`, as [`Self::account_txs`] pages them, but only when
    /// the `acct` table covers the whole range: otherwise [`IndexError::NotCovered`] names the first block
    /// outside coverage. A `cursor` outside the range is clamped to its edge in the direction of travel, so a
    /// page never holds a transaction outside `from..=to`.
    pub fn account_txs_in(
        &self,
        user: u32,
        from: u64,
        to: u64,
        cursor: Option<Pos>,
        newest_first: bool,
        limit: usize,
    ) -> Result<Vec<(Pos, u8)>, IndexError> {
        self.require(Table::Acct, from, to)?;
        // Covered blocks are `u32` positions (`Pos`); a range past them holds nothing more.
        let lo = block32(from);
        let hi = block32(to);
        self.walk_acct(user, cursor, newest_first, limit, (lo, hi))
    }

    /// The walk behind both lookups: entries of `user` in blocks `blocks.0..=blocks.1`.
    fn walk_acct(
        &self,
        user: u32,
        cursor: Option<Pos>,
        newest_first: bool,
        limit: usize,
        blocks: (u32, u32),
    ) -> Result<Vec<(Pos, u8)>, IndexError> {
        let (lo, hi) = blocks;
        let mut ro = ReadOptions::default();
        ro.set_total_order_seek(true);
        let first = Pos { block: lo, tx: 0 };
        let last = Pos {
            block: hi,
            tx: u16::MAX,
        };
        let start = match (cursor, newest_first) {
            (Some(c), true) => c.min(last),
            (Some(c), false) => c.max(first),
            (None, true) => last,
            (None, false) => first,
        };
        let from = keys::acct(user, start);
        let dir = if newest_first {
            Direction::Reverse
        } else {
            Direction::Forward
        };
        let mut out = Vec::new();
        for item in self
            .db
            .iterator_cf_opt(self.cf(ACCT), ro, IteratorMode::From(&from, dir))
        {
            let (k, v) = item?;
            if k.get(..4) != Some(&user.to_be_bytes()[..]) || out.len() == limit {
                break;
            }
            whole(&k, 10, "acct key")?;
            let pos = keys::acct_pos(&k);
            if pos < first || pos > last {
                break;
            }
            if cursor == Some(pos) {
                continue;
            }
            out.push((pos, *v.first().ok_or(IndexError::Corrupt("acct"))?));
        }
        Ok(out)
    }

    /// The positions whose hash starts with the same 8 bytes as `hash`, ascending. The caller compares the full
    /// hash in the log. A hash has no block to check coverage against, so this states nothing about it: the
    /// caller reads [`Self::coverage`] first (a build that lands between the two reads only adds entries) and
    /// proves an absence only inside the ranges.
    pub fn tx_candidates(&self, hash: B256) -> Result<Vec<Pos>, IndexError> {
        let mut ro = ReadOptions::default();
        ro.set_prefix_same_as_start(true);
        let from = keys::txh(&hash, Pos::MIN);
        let mut out = Vec::new();
        for item in self.db.iterator_cf_opt(
            self.cf(TXH),
            ro,
            IteratorMode::From(&from, Direction::Forward),
        ) {
            let (k, _) = item?;
            if k.get(..8) != Some(&hash[..8]) {
                break;
            }
            whole(&k, 14, "txh key")?;
            out.push(keys::txh_pos(&k));
        }
        Ok(out)
    }

    /// The positions of `user` the reducer could not make exact in `from..=to`.
    pub fn inexact(&self, user: u32, from: u64, to: u64) -> Result<Vec<InexactMark>, IndexError> {
        self.require(Table::Inex, from, to)?;
        let mut ro = ReadOptions::default();
        ro.set_prefix_same_as_start(true);
        let start = keys::inex(
            user,
            Pos {
                block: block32(from),
                tx: 0,
            },
            0,
            0,
        );
        let mut out = Vec::new();
        for item in self.db.iterator_cf_opt(
            self.cf(INEX),
            ro,
            IteratorMode::From(&start, Direction::Forward),
        ) {
            let (k, _) = item?;
            if k.get(..4) != Some(&user.to_be_bytes()[..]) {
                break;
            }
            whole(&k, 13, "inex key")?;
            let pos = Pos {
                block: u32::from_be_bytes([k[4], k[5], k[6], k[7]]),
                tx: u16::from_be_bytes([k[8], k[9]]),
            };
            if u64::from(pos.block) > to {
                break;
            }
            out.push(InexactMark {
                user,
                pos,
                market: u16::from_be_bytes([k[10], k[11]]),
                reason: keys::reason_of(k[12]).ok_or(IndexError::Corrupt("inex reason"))?,
            });
        }
        Ok(out)
    }
}

/// Writes collected for one atomic [`Index::write`].
pub struct Batch<'a> {
    pub(crate) index: &'a Index,
    pub(crate) wb: WriteBatch,
}

impl std::fmt::Debug for Batch<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Batch")
            .field("writes", &self.wb.len())
            .finish()
    }
}

impl Batch<'_> {
    /// An account's transaction, with the number of the account's logs in it.
    pub fn acct(&mut self, user: u32, pos: Pos, logs: u8) {
        self.wb
            .put_cf(self.index.cf(ACCT), keys::acct(user, pos), [logs]);
    }

    /// A position the reducer could not make exact.
    pub fn inex(&mut self, mark: InexactMark) {
        self.wb.put_cf(
            self.index.cf(INEX),
            keys::inex(
                mark.user,
                mark.pos,
                mark.market,
                keys::reason_code(mark.reason),
            ),
            [],
        );
    }

    /// A transaction that names an address whose user id is not known yet. `value` lists, for each log that
    /// names it, the users the same log named otherwise.
    pub fn pend(&mut self, address: Address, pos: Pos, value: &[u8]) {
        self.wb
            .put_cf(self.index.cf(PEND), keys::pend(&address, pos), value);
    }

    /// Removes a pending entry: its address has a user now.
    pub(crate) fn delete_pend(&mut self, address: Address, pos: Pos) {
        self.wb
            .delete_cf(self.index.cf(PEND), keys::pend(&address, pos));
    }

    /// The registration of an address.
    pub fn addr(&mut self, address: Address, user: u32) {
        self.wb
            .put_cf(self.index.cf(ADDR), address.as_slice(), user.to_be_bytes());
    }

    /// A transaction's hash and position.
    pub fn txh(&mut self, hash: &B256, pos: Pos) {
        self.wb.put_cf(self.index.cf(TXH), keys::txh(hash, pos), []);
    }
}
