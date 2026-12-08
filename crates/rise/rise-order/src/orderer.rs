//! The ordering state machine.
//!
//! Two cursors move over the chain. `next_sealed` is the first block whose sealed receipts have not arrived.
//! `pending_tip` is the block the pending state is in: every earlier block has been emitted in full, and
//! `pending_tip >= next_sealed` always. Shreds are buffered per block from `next_sealed` on, and a block's
//! buffer lives until that block seals, because the seal check compares the buffer with the receipts.
//!
//! When a block seals, pending either holds it already (a seal from shreds), holds a clean prefix of it and
//! is given the rest (a completion), or is rolled back and given the whole block. So a rollback means that
//! pending held something the chain does not, or held it in the wrong block or at the wrong time.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::Arc,
};

use alloy::primitives::{B256, Log};
use rise_source::{
    Block, TxLogs,
    shred::{Shred, ShredTx},
};

/// How many blocks past the sealed tip shreds are buffered for.
///
/// Buffers live until their block seals, so with the sealed side stalled they would grow without bound.
/// A block further ahead gets no buffer, like a block joined part-way, and is applied from its receipts.
pub const MAX_AHEAD: u64 = 64;

/// One step for the consumer's states, in the order it must be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ordered {
    /// Apply to pending.
    Tx {
        /// Block of the transaction.
        block: u64,
        /// Timestamp of that block.
        timestamp: u64,
        /// The transaction and its logs, shared with the buffer that holds them until the block seals.
        tx: Arc<TxLogs>,
        /// The storage words of the shred this transaction ends, as the text the stream gave: `Some` only on
        /// the last transaction of a shred that came with a text (the stream gives one that had none the text
        /// `null`, which holds no words). Held opaquely.
        storage: Option<Arc<str>>,
    },
    /// Pending no longer matches the chain from this block on: reset pending to sealed, which is at
    /// `block - 1`.
    Rollback {
        /// The block whose sealed receipts disagreed with what pending holds.
        block: u64,
        /// Which part of the seal check failed.
        cause: Cause,
    },
    /// Apply to sealed. `from_shreds` is true when pending already held exactly this block.
    Seal {
        /// The sealed block, wrapped once so a consumer can share it without copying its logs.
        block: Arc<Block>,
        /// Whether the shreds of this block matched it.
        from_shreds: bool,
    },
}

/// Why a block's shreds did not match its sealed receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// A shred of the block was missed or arrived out of order.
    Broken,
    /// The logs match and the block timestamp does not.
    Timestamp,
    /// The shreds seen are a strict prefix of the block: its last transactions never arrived as shreds.
    Incomplete,
    /// A transaction or a log differs.
    Logs,
}

/// A sealed block the orderer cannot take.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OrderError {
    /// Sealed blocks must arrive one by one in chain order.
    #[error("sealed block {got} arrived, {expected} was next")]
    OutOfOrder {
        /// The block the orderer is waiting for.
        expected: u64,
        /// The block it was given.
        got: u64,
    },
}

/// Counters since the orderer started.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Stats {
    /// Transactions taken from shreds into a buffer.
    pub shred_txs: u64,
    /// Blocks whose shreds matched their sealed receipts.
    pub seals_from_shreds: u64,
    /// Blocks applied from their sealed receipts.
    pub seals_from_receipts: u64,
    /// Blocks whose pending transactions had to be undone.
    pub rollbacks: u64,
    /// Blocks whose sealed receipts came before their last shreds while pending held a clean prefix of
    /// them: pending was given the rest and nothing was undone. Counted in `seals_from_receipts` too.
    pub completed_blocks: u64,
    /// Blocks whose shred sequence was not contiguous.
    pub broken_blocks: u64,
    /// Blocks whose shreds matched in logs and differed in timestamp.
    pub timestamp_mismatches: u64,
    /// Blocks that matched while the shreds and the receipts disagreed on transactions without logs.
    pub logless_differences: u64,
}

/// The shreds of one block.
#[derive(Debug)]
struct Buf {
    /// Block timestamp, as the block's first shred gave it.
    timestamp: u64,
    /// Transactions in shred order; their `tx_index` is their position here.
    txs: Vec<Arc<TxLogs>>,
    /// The shred index that continues the block.
    next_idx: u32,
    /// The storage text of a shred, by the position in `txs` of the shred's last transaction.
    storage: BTreeMap<usize, Arc<str>>,
    /// How many of `txs` pending already holds.
    emitted: usize,
    /// A shred was missed: nothing more is taken into or emitted from this buffer.
    broken: bool,
}

/// The transactions that emitted logs, as the seal check compares them. Transactions without logs change no
/// reducer state, so the comparison ignores them (shreds do carry them).
fn log_bearing<'a>(
    txs: impl IntoIterator<Item = &'a TxLogs>,
) -> impl Iterator<Item = (B256, &'a [Log])> {
    txs.into_iter()
        .filter(|tx| !tx.logs.is_empty())
        .map(|tx| (tx.tx_hash, tx.logs.as_slice()))
}

/// Every transaction's position and hash: where shreds and receipts can differ without the logs differing.
fn ids<'a>(txs: impl IntoIterator<Item = &'a TxLogs>) -> impl Iterator<Item = (u32, B256)> {
    txs.into_iter().map(|tx| (tx.tx_index, tx.tx_hash))
}

impl Buf {
    /// Why pending, fed from this buffer, does not hold exactly `block`; `None` when it does.
    fn mismatch(&self, block: &Block) -> Option<Cause> {
        // Shreds of a block can still arrive after pending moved past it (a later block's first shred
        // overtook them). They sit in the buffer unemitted, so pending lacks them.
        if self.broken || self.emitted != self.txs.len() {
            return Some(Cause::Broken);
        }
        let mut sealed = log_bearing(&block.txs);
        let is_prefix =
            log_bearing(self.txs.iter().map(|tx| &**tx)).all(|tx| sealed.next() == Some(tx));
        match (is_prefix, sealed.next()) {
            (false, _) => Some(Cause::Logs),
            (true, Some(_)) => Some(Cause::Incomplete),
            (true, None) => (self.timestamp != block.timestamp).then_some(Cause::Timestamp),
        }
    }
}

/// Merges shreds and sealed blocks into one ordered stream. See the module documentation.
#[derive(Debug)]
pub struct Orderer {
    next_sealed: u64,
    pending_tip: u64,
    bufs: BTreeMap<u64, Buf>,
    stats: Stats,
}

/// The transaction of a shred as a source transaction; a failed transaction has no logs. Its
/// `first_log_index` is 0: the frame's own log count is only known to [`Orderer::on_shred`], which sets it.
pub fn tx_logs(tx: &ShredTx, tx_index: u32) -> TxLogs {
    owned_tx_logs(tx.clone(), tx_index, 0)
}

/// [`tx_logs`] of a shred transaction that is given up: its topics and data are moved, not copied.
/// `log_index` is the chain's index of the transaction's first log; a transaction without logs has 0, as in
/// a receipt.
fn owned_tx_logs(tx: ShredTx, tx_index: u32, log_index: u32) -> TxLogs {
    let logs = if tx.ok() {
        tx.receipt
            .logs
            .into_iter()
            .map(|l| Log::new_unchecked(l.address, l.topics, l.data))
            .collect()
    } else {
        Vec::new()
    };
    TxLogs {
        tx_index,
        tx_hash: tx.transaction.hash,
        from: tx.transaction.from.unwrap_or_default(),
        first_log_index: if logs.is_empty() { 0 } else { log_index },
        logs,
    }
}

impl Orderer {
    /// `start` is the first block not yet in the state.
    pub const fn new(start: u64) -> Self {
        Self {
            next_sealed: start,
            pending_tip: start,
            bufs: BTreeMap::new(),
            stats: Stats {
                shred_txs: 0,
                seals_from_shreds: 0,
                seals_from_receipts: 0,
                rollbacks: 0,
                completed_blocks: 0,
                broken_blocks: 0,
                timestamp_mismatches: 0,
                logless_differences: 0,
            },
        }
    }

    /// Takes the next shred of the stream and appends what pending can now apply to `out`.
    pub fn on_shred(&mut self, shred: Shred, storage: Option<Arc<str>>, out: &mut Vec<Ordered>) {
        if shred.block_number < self.next_sealed {
            return;
        }
        let buf = match self.bufs.entry(shred.block_number) {
            Entry::Occupied(e) => e.into_mut(),
            // Pending would lack the transactions of the block's earlier shreds, so a block joined part-way
            // cannot be emitted; it is applied from its sealed receipts.
            Entry::Vacant(e)
                if shred.shred_idx == 0 && shred.block_number - self.next_sealed < MAX_AHEAD =>
            {
                e.insert(Buf {
                    timestamp: shred.block_timestamp,
                    txs: Vec::new(),
                    storage: BTreeMap::new(),
                    next_idx: 0,
                    emitted: 0,
                    broken: false,
                })
            }
            Entry::Vacant(_) => return,
        };
        if buf.broken {
            return;
        }
        // The shred's own count of the transactions before it catches one lost with the index kept.
        let lost = shred
            .starting_tx_index
            .is_some_and(|at| at as usize != buf.txs.len());
        if shred.shred_idx != buf.next_idx || lost {
            buf.broken = true;
            self.stats.broken_blocks += 1;
            return;
        }
        buf.next_idx += 1;
        let first = buf.txs.len() as u32;
        self.stats.shred_txs += shred.transactions.len() as u64;
        // Logs are numbered across the block, so each transaction starts where the one before it ended. A
        // frame without the shred's first index leaves them all 0, as a source that does not carry it does.
        let mut logs_before = 0u32;
        buf.txs.extend(
            shred
                .transactions
                .into_iter()
                .zip(first..)
                .map(|(tx, index)| {
                    let at = shred
                        .starting_log_index
                        .map_or(0, |start| start.saturating_add(logs_before));
                    logs_before = logs_before.saturating_add(tx.receipt.logs.len() as u32);
                    Arc::new(owned_tx_logs(tx, index, at))
                }),
        );
        // A shred without transactions has no last one, and nothing it could mark.
        if let Some(storage) = storage
            && buf.txs.len() as u32 > first
        {
            buf.storage.insert(buf.txs.len() - 1, storage);
        }
        self.drain(out);
    }

    /// The stream reported a discontinuity before its next shred.
    ///
    /// The shreds lost may be the last ones of the newest block, which nothing else would reveal: its
    /// buffer looks complete and the next block starts at index 0. So that buffer is not trusted further.
    pub fn on_gap(&mut self) {
        if let Some(buf) = self.bufs.values_mut().next_back().filter(|b| !b.broken) {
            buf.broken = true;
            self.stats.broken_blocks += 1;
        }
    }

    /// Takes the next sealed block, which must be [`Self::next_sealed`], and appends to `out` its seal and
    /// whatever pending needs to agree with it.
    pub fn on_sealed(&mut self, block: Block, out: &mut Vec<Ordered>) -> Result<(), OrderError> {
        let n = block.number;
        if n != self.next_sealed {
            return Err(OrderError::OutOfOrder {
                expected: self.next_sealed,
                got: n,
            });
        }
        let block = Arc::new(block);
        let buf = self.bufs.remove(&n);
        // A block with no buffer was joined part-way, which is a block with shreds missing.
        let mismatch = buf
            .as_ref()
            .map_or(Some(Cause::Broken), |b| b.mismatch(&block));
        self.stats.timestamp_mismatches += u64::from(mismatch == Some(Cause::Timestamp));
        if let Some(cause) = mismatch {
            // The receipts came before the block's last shreds. Pending, still in this block and at its
            // timestamp, holds a clean prefix of it, so it is given the rest instead of being undone.
            let held = buf
                .as_ref()
                .filter(|b| {
                    cause == Cause::Incomplete
                        && self.pending_tip == n
                        && b.emitted > 0
                        && b.timestamp == block.timestamp
                })
                .map(|b| log_bearing(b.txs.iter().map(|tx| &**tx)).count());
            let rest = if let Some(held) = held {
                self.stats.completed_blocks += 1;
                // After the last log-bearing transaction pending holds: the log-less ones before it
                // change no state, and their hashes need not be the shreds'. A log-less one after it that
                // pending was already given is given again, which changes no state either.
                held.checked_sub(1)
                    .and_then(|last| {
                        block
                            .txs
                            .iter()
                            .enumerate()
                            .filter(|(_, tx)| !tx.logs.is_empty())
                            .nth(last)
                    })
                    .map_or(0, |(i, _)| i + 1)
            } else {
                // Pending holds something the chain may not: a transaction of this block, or, when it is
                // in a later block, everything it emitted after this one. Without that there is nothing to
                // undo, and catching up from receipts alone never costs a rollback.
                if self.pending_tip > n || buf.is_some_and(|b| b.emitted > 0) {
                    out.push(Ordered::Rollback { block: n, cause });
                    self.stats.rollbacks += 1;
                    for later in self.bufs.values_mut() {
                        later.emitted = 0;
                    }
                }
                0
            };
            out.extend(block.txs[rest..].iter().map(|tx| Ordered::Tx {
                block: n,
                timestamp: block.timestamp,
                tx: Arc::new(tx.clone()),
                storage: None,
            }));
            self.stats.seals_from_receipts += 1;
            self.pending_tip = n + 1;
            out.push(Ordered::Seal {
                block,
                from_shreds: false,
            });
        } else {
            let same_txs =
                buf.is_some_and(|b| ids(b.txs.iter().map(|tx| &**tx)).eq(ids(&block.txs)));
            self.stats.logless_differences += u64::from(!same_txs);
            self.stats.seals_from_shreds += 1;
            self.pending_tip = self.pending_tip.max(n + 1);
            out.push(Ordered::Seal {
                block,
                from_shreds: true,
            });
        }
        self.next_sealed = n + 1;
        self.drain(out);
        Ok(())
    }

    /// Whether pending holds a transaction of a block that has not sealed.
    pub fn pending_ahead(&self) -> bool {
        self.bufs.values().any(|b| b.emitted > 0)
    }

    /// The first block whose sealed receipts have not arrived.
    pub const fn next_sealed(&self) -> u64 {
        self.next_sealed
    }

    /// The block pending is in: all earlier blocks are fully emitted.
    pub const fn pending_tip(&self) -> u64 {
        self.pending_tip
    }

    /// Counters since the start.
    pub const fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Emits every buffered transaction that directly continues pending.
    fn drain(&mut self, out: &mut Vec<Ordered>) {
        while let Some(buf) = self.bufs.get_mut(&self.pending_tip) {
            if buf.broken {
                return;
            }
            out.extend(
                buf.txs[buf.emitted..]
                    .iter()
                    .enumerate()
                    .map(|(i, tx)| Ordered::Tx {
                        block: self.pending_tip,
                        timestamp: buf.timestamp,
                        tx: Arc::clone(tx),
                        storage: buf.storage.get(&(buf.emitted + i)).cloned(),
                    }),
            );
            buf.emitted = buf.txs.len();
            // The block is over only once the next one has started.
            if !self.bufs.contains_key(&(self.pending_tip + 1)) {
                return;
            }
            self.pending_tip += 1;
        }
    }
}
