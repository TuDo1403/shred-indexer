//! The store: tables in one `RocksDB`, coverage per table, and the queries.
//!
//! One process writes ([`Index::open`]); any number of others read ([`Index::open_read_only`]) through a
//! `RocksDB` secondary instance that catches up with [`Index::refresh`]. A secondary needs a directory of its own
//! for its bookkeeping; it is made inside the store's directory and removed when the reader is dropped.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use alloy::primitives::{Address, B256};
use rocksdb::{
    BlockBasedOptions, ColumnFamilyDescriptor, DB, DBCompressionType, Direction, IteratorMode,
    Options, ReadOptions, SliceTransform, WriteBatch,
};

use crate::{BUILDER_VERSION, Pos, keys};

/// A table that has a coverage: the block ranges it answers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Table {
    /// An account's transactions.
    Acct,
    /// Transactions by hash.
    Txh,
    /// The blocks that hold an event kind.
    Kind,
    /// The positions the reducer could not make exact.
    Inex,
}

impl Table {
    /// The byte under which the table's coverage is kept.
    const fn id(self) -> u8 {
        match self {
            Self::Acct => 0,
            Self::Txh => 1,
            Self::Kind => 2,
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
    /// The engine failed.
    #[error("engine: {0}")]
    Engine(#[from] rocksdb::Error),
    /// A stored value that does not parse.
    #[error("corrupt {0}")]
    Corrupt(&'static str),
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
    /// The reason, as the builder codes the reducer's `Inexact`.
    pub reason: u8,
}

const ACCT: &str = "acct";
const ADDR: &str = "addr";
const TXH: &str = "txh";
const KIND: &str = "kind";
const INEX: &str = "inex";
const PEND: &str = "pend";
const COV: &str = "cov";

/// The store. Reads and writes go through `&self`: `RocksDB` is thread safe.
#[derive(Debug)]
pub struct Index {
    db: DB,
    /// The reader's own directory, removed on drop.
    secondary: Option<PathBuf>,
}

/// A column family with its keys' fixed prefix: a prefix bloom makes a scan for a user, a hash or a kind skip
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
        (KIND, Some(4)),
        (INEX, Some(4)),
        (PEND, Some(20)),
        (COV, None),
    ]
    .into_iter()
    .map(|(name, prefix)| ColumnFamilyDescriptor::new(name, cf_options(prefix)))
    .collect()
}

fn block32(block: u64) -> u32 {
    u32::try_from(block).unwrap_or(u32::MAX)
}

impl Index {
    /// Opens the store in `dir`, creating it, as the one writer.
    pub fn open(dir: &Path) -> Result<Self, IndexError> {
        let mut o = Options::default();
        o.create_if_missing(true);
        o.create_missing_column_families(true);
        Ok(Self {
            db: DB::open_cf_descriptors(&o, dir, descriptors())?,
            secondary: None,
        })
    }

    /// Opens the store in `dir` for reading only, beside a writer in this or another process. The store must
    /// exist. Call [`Self::refresh`] to see what the writer has written since.
    pub fn open_read_only(dir: &Path) -> Result<Self, IndexError> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let own = dir.join(format!(
            "secondary-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut o = Options::default();
        // A secondary keeps every file open: it is told nothing when the writer's compaction removes one.
        o.set_max_open_files(-1);
        let db = DB::open_cf_descriptors_as_secondary(&o, dir, &own, descriptors())?;
        Ok(Self {
            db,
            secondary: Some(own),
        })
    }

    /// A reader catches up with the writer; for the writer it does nothing.
    pub fn refresh(&self) -> Result<(), IndexError> {
        if self.secondary.is_some() {
            self.db.try_catch_up_with_primary()?;
        }
        Ok(())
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
            insert_range(&mut merged[at].1, (from, to));
        }
        let cov = self.cf(COV);
        for (table, ranges) in merged {
            let mut v = BUILDER_VERSION.to_be_bytes().to_vec();
            for (from, to) in ranges {
                v.extend_from_slice(&from.to_be_bytes());
                v.extend_from_slice(&to.to_be_bytes());
            }
            batch.wb.put_cf(cov, [table.id()], v);
        }
        self.db.write(batch.wb)?;
        Ok(())
    }

    fn cf(&self, name: &str) -> &rocksdb::ColumnFamily {
        // The families are created by `open`, and a secondary lists the same ones.
        self.db.cf_handle(name).expect("column family exists")
    }

    /// The inclusive block ranges the table covers, ascending, touching ranges merged.
    pub fn coverage(&self, table: Table) -> Result<Vec<(u64, u64)>, IndexError> {
        let Some(v) = self.db.get_cf(self.cf(COV), [table.id()])? else {
            return Ok(Vec::new());
        };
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

    /// `Ok` when `from..=to` lies inside one covered range, else the first block outside it.
    fn require(&self, table: Table, from: u64, to: u64) -> Result<(), IndexError> {
        let ranges = self.coverage(table)?;
        match ranges.iter().find(|r| r.0 <= from && from <= r.1) {
            None => Err(IndexError::NotCovered { table, block: from }),
            Some(r) if r.1 < to => Err(IndexError::NotCovered {
                table,
                block: r.1 + 1,
            }),
            Some(_) => Ok(()),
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
    /// starting after `cursor` in that direction, at most `limit`. The answer is what the store holds: the
    /// caller states the table's [`Self::coverage`] beside it.
    pub fn account_txs(
        &self,
        user: u32,
        cursor: Option<Pos>,
        newest_first: bool,
        limit: usize,
    ) -> Result<Vec<(Pos, u8)>, IndexError> {
        let mut ro = ReadOptions::default();
        ro.set_total_order_seek(true);
        let start = cursor.unwrap_or(if newest_first { Pos::MAX } else { Pos::MIN });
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
            if k[..4] != user.to_be_bytes() || out.len() == limit {
                break;
            }
            let pos = keys::acct_pos(&k);
            if cursor == Some(pos) {
                continue;
            }
            out.push((pos, *v.first().ok_or(IndexError::Corrupt("acct"))?));
        }
        Ok(out)
    }

    /// The positions whose hash starts with the same 8 bytes as `hash`, ascending. The caller compares the full
    /// hash in the log.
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
            if k[..8] != hash[..8] {
                break;
            }
            out.push(keys::txh_pos(&k));
        }
        Ok(out)
    }

    /// The blocks of `from..=to` that hold logs of `topic0`, with how many, ascending, at most `limit`.
    pub fn blocks_with(
        &self,
        topic0: B256,
        from: u64,
        to: u64,
        limit: usize,
    ) -> Result<Vec<(u64, u16)>, IndexError> {
        self.require(Table::Kind, from, to)?;
        let mut ro = ReadOptions::default();
        ro.set_prefix_same_as_start(true);
        let start = keys::kind(&topic0, block32(from));
        let mut out = Vec::new();
        for item in self.db.iterator_cf_opt(
            self.cf(KIND),
            ro,
            IteratorMode::From(&start, Direction::Forward),
        ) {
            let (k, v) = item?;
            let block = u64::from(keys::kind_block(&k));
            if k[..4] != topic0[..4] || block > to || out.len() == limit {
                break;
            }
            let count: [u8; 2] = v
                .as_ref()
                .try_into()
                .map_err(|_| IndexError::Corrupt("kind"))?;
            out.push((block, u16::from_be_bytes(count)));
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
        );
        let mut out = Vec::new();
        for item in self.db.iterator_cf_opt(
            self.cf(INEX),
            ro,
            IteratorMode::From(&start, Direction::Forward),
        ) {
            let (k, v) = item?;
            let pos = Pos {
                block: u32::from_be_bytes([k[4], k[5], k[6], k[7]]),
                tx: u16::from_be_bytes([k[8], k[9]]),
            };
            if k[..4] != user.to_be_bytes() || u64::from(pos.block) > to {
                break;
            }
            out.push(InexactMark {
                user,
                pos,
                market: u16::from_be_bytes([k[10], k[11]]),
                reason: *v.first().ok_or(IndexError::Corrupt("inex"))?,
            });
        }
        Ok(out)
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        if let Some(dir) = &self.secondary {
            // Best effort: a leftover directory is only bookkeeping of a reader that is gone.
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Adds `range` to ascending, disjoint, non-touching ranges, merging what it overlaps or touches.
fn insert_range(ranges: &mut Vec<(u64, u64)>, range: (u64, u64)) {
    let (mut from, mut to) = range;
    ranges.retain(|&(a, b)| {
        let apart = b.saturating_add(1) < from || to.saturating_add(1) < a;
        if !apart {
            from = from.min(a);
            to = to.max(b);
        }
        apart
    });
    ranges.push((from, to));
    ranges.sort_unstable();
}

/// Writes collected for one atomic [`Index::write`].
pub struct Batch<'a> {
    index: &'a Index,
    wb: WriteBatch,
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

    /// The registration of an address.
    pub fn addr(&mut self, address: Address, user: u32) {
        self.wb
            .put_cf(self.index.cf(ADDR), address.as_slice(), user.to_be_bytes());
    }

    /// A transaction's hash and position.
    pub fn txh(&mut self, hash: &B256, pos: Pos) {
        self.wb.put_cf(self.index.cf(TXH), keys::txh(hash, pos), []);
    }

    /// How many logs of `topic0` a block holds.
    pub fn kind(&mut self, topic0: &B256, block: u32, count: u16) {
        self.wb.put_cf(
            self.index.cf(KIND),
            keys::kind(topic0, block),
            count.to_be_bytes(),
        );
    }
}
