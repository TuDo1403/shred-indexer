use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use alloy::primitives::B256;
use rise_order::{Ordered, Stats};
use serde::Serialize;

use super::{fetch::Timed, stream_held};
use crate::latency::{Histogram, Summary};

/// Where the time of the live path went. Microseconds; only shreds taken after catch-up are sampled.
#[derive(Debug, Default, Clone, Serialize)]
pub struct LatencyReport {
    /// Socket read to the loop taking the shred: parse, the `(block, 0)` hold, the channel.
    pub shred_queue: Summary,
    /// The same, for shreds with index 0 only: they are the ones the stream may hold back.
    pub shred_queue_first: Summary,
    /// The part of `shred_queue` before the frame had become a shred: the parse.
    pub shred_parse: Summary,
    /// The part of `shred_queue` after the parse: the channel and the wake of the loop. Shreds with an
    /// index other than 0 only: a first shred's is its hold, already in `shred_queue_first`.
    pub shred_handover: Summary,
    /// Socket read to the pending state holding every transaction the shred released. Transactions a
    /// later shred releases (the orderer held them) are timed against that later shred.
    pub shred_to_applied: Summary,
    /// One consumer call for a pending transaction.
    pub on_tx: Summary,
    /// One consumer call for a sealed block. In `run` it is the pending side's part of a seal: the block
    /// time, the host's calls and the send to the sealed side, which includes waiting on a full queue.
    pub on_seal: Summary,
    /// One consumer call for a rollback. In `run` it is the wait for the sealed side's copy of its state
    /// and the restore of the pending state from it.
    pub on_rollback: Summary,
    /// One poll of the sealed fetch by the loop: for that long the loop took no shred. The fetch runs on
    /// its own task, so this is the poll of its handle. Whole run.
    pub fetch_poll: Summary,
    /// The sum of those polls.
    pub fetch_poll_total_us: u64,
    /// Shreds taken after catch-up that released no transaction in their turn, so were not timed.
    pub shreds_untimed: u64,
    /// The slowest `shred_to_applied` samples, slowest first, at most 16.
    pub slowest: Vec<SlowShred>,
    /// The slowest consumer calls for a pending transaction, slowest first, at most 16.
    pub slowest_tx: Vec<SlowCall>,
    /// The slowest consumer calls for a sealed block, slowest first, at most 8.
    pub slowest_seal: Vec<SlowCall>,
    /// For blocks applied from their receipts after catch-up: from the end of the sealed fetch to the
    /// arrival of each shred of that block that came afterwards. How far the receipts beat the stream.
    pub tail_shred_late: Summary,
}

/// One of the slowest consumer calls of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlowCall {
    /// Block of the transaction, or the sealed block.
    pub block: u64,
    /// The transaction's index and hash; `None` for a seal.
    pub tx_index: Option<u32>,
    /// See `tx_index`.
    pub tx_hash: Option<B256>,
    /// Logs of the transaction, or transactions of the sealed block.
    pub items: u32,
    /// How long the call took.
    pub micros: u64,
    /// Wall clock at the start of the call, milliseconds since the Unix epoch: to find the log lines
    /// around it.
    pub at_unix_ms: u64,
}

/// Puts the consumer call for `item`, which began at `began` and took `took`, into `slowest` if it is
/// among the `keep` slowest so far. The wall clock is read only then, not per call.
pub(super) fn keep_slowest(
    slowest: &mut Vec<SlowCall>,
    keep: usize,
    item: &Ordered,
    began: Instant,
    took: Duration,
) {
    let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
    let at = slowest.partition_point(|s| s.micros >= micros);
    if at >= keep {
        return;
    }
    let (block, tx_index, tx_hash, items) = match item {
        Ordered::Tx { block, tx, .. } => {
            (*block, Some(tx.tx_index), Some(tx.tx_hash), tx.logs.len())
        }
        Ordered::Seal { block, .. } => (block.number, None, None, block.txs.len()),
        Ordered::Rollback { .. } => return,
    };
    let started = SystemTime::now().checked_sub(began.elapsed());
    let at_unix_ms = started
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    slowest.truncate(keep - 1);
    slowest.insert(
        at,
        SlowCall {
            block,
            tx_index,
            tx_hash,
            items: u32::try_from(items).unwrap_or(u32::MAX),
            micros,
            at_unix_ms,
        },
    );
}

/// One of the slowest shreds of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SlowShred {
    /// Block of the shred.
    pub block: u64,
    /// Its index in that block.
    pub shred_idx: u32,
    /// Transactions handed to the consumer in the shred's turn.
    pub txs: u32,
    /// Socket read to the loop taking the shred.
    pub queue_us: u64,
    /// Socket read to the pending state holding those transactions.
    pub total_us: u64,
}

/// The histograms behind a [`LatencyReport`].
#[derive(Debug, Default)]
pub(super) struct Stages {
    pub(super) shred_queue: Histogram,
    pub(super) shred_queue_first: Histogram,
    pub(super) shred_parse: Histogram,
    pub(super) shred_handover: Histogram,
    pub(super) shred_to_applied: Histogram,
    pub(super) on_tx: Histogram,
    pub(super) on_seal: Histogram,
    pub(super) on_rollback: Histogram,
    pub(super) shreds_untimed: u64,
    slowest: Vec<SlowShred>,
    pub(super) slowest_tx: Vec<SlowCall>,
    pub(super) slowest_seal: Vec<SlowCall>,
    pub(super) tail_shred_late: Histogram,
}

impl Stages {
    pub(super) const SLOWEST: usize = 16;
    pub(super) const SLOWEST_SEALS: usize = 8;

    /// Records a shred whose transactions pending now holds.
    pub(super) fn applied(&mut self, total: Duration, mut shred: SlowShred) {
        self.shred_to_applied.record(total);
        shred.total_us = u64::try_from(total.as_micros()).unwrap_or(u64::MAX);
        let at = self
            .slowest
            .partition_point(|s| s.total_us >= shred.total_us);
        if at < Self::SLOWEST {
            self.slowest.truncate(Self::SLOWEST - 1);
            self.slowest.insert(at, shred);
        }
    }

    pub(super) fn report<F>(self, fetching: &Timed<F>) -> LatencyReport {
        LatencyReport {
            shred_queue: self.shred_queue.summary(),
            shred_queue_first: self.shred_queue_first.summary(),
            shred_parse: self.shred_parse.summary(),
            shred_handover: self.shred_handover.summary(),
            fetch_poll: fetching.polls.summary(),
            fetch_poll_total_us: u64::try_from(fetching.total.as_micros()).unwrap_or(u64::MAX),
            shred_to_applied: self.shred_to_applied.summary(),
            on_tx: self.on_tx.summary(),
            on_seal: self.on_seal.summary(),
            on_rollback: self.on_rollback.summary(),
            shreds_untimed: self.shreds_untimed,
            slowest: self.slowest,
            slowest_tx: self.slowest_tx,
            slowest_seal: self.slowest_seal,
            tail_shred_late: self.tail_shred_late.summary(),
        }
    }
}

/// Lead times in whole milliseconds, counted per value: a process that runs for weeks keeps the same
/// 16 KiB. A lead time is read to the millisecond, which `latency::Histogram`'s buckets (up to 12.5 % wide) do not
/// give. The last bucket also holds everything longer.
pub(super) struct LeadTimes {
    counts: [u32; Self::BUCKETS],
    total: u64,
}

impl Default for LeadTimes {
    fn default() -> Self {
        Self {
            counts: [0; Self::BUCKETS],
            total: 0,
        }
    }
}

impl LeadTimes {
    const BUCKETS: usize = 4096;

    pub(super) fn record(&mut self, lead: Duration) {
        let bucket = (lead.as_millis() as usize).min(Self::BUCKETS - 1);
        self.counts[bucket] = self.counts[bucket].saturating_add(1);
        self.total += 1;
    }

    /// The `p`-th percentile in milliseconds, 0 when nothing was recorded.
    pub(super) fn percentile(&self, p: u64) -> u64 {
        // The rank a sorted list of the values would be read at.
        let rank = (self.total * p / 100).min(self.total.saturating_sub(1));
        let mut seen = 0;
        for (ms, count) in self.counts.iter().enumerate() {
            seen += u64::from(*count);
            if seen > rank {
                return ms as u64;
            }
        }
        0
    }
}

/// What a follow run saw.
#[derive(Debug, Default, Serialize)]
pub struct FollowReport {
    /// Sealed blocks applied.
    pub blocks: u64,
    /// The orderer's counters.
    #[serde(flatten)]
    pub stats: Stats,
    /// Discontinuities the shred stream reported.
    pub stream_gaps: u64,
    /// Median, over blocks sealed from shreds, of how long pending held the whole block before its sealed
    /// receipts were fetched: from the receipt of its last shred to the end of the fetch.
    pub lead_ms_p50: u64,
    /// The 99th percentile of the same.
    pub lead_ms_p99: u64,
    /// Shreds that arrived after their block had sealed.
    pub late_shreds: u64,
    /// Of those, the shreds of a block that had rolled back: pending lost the block for want of them.
    pub shreds_after_rollback: u64,
    /// Seals where pending had not held exactly the sealed state. Must be 0.
    pub seal_digest_mismatches: u64,
    /// Whether the pending digest equalled the sealed digest at the end.
    pub digests_equal: bool,
    /// Requests for a sealed block that were not answered within [`FETCH_TIMEOUT`](super::FETCH_TIMEOUT).
    pub fetch_timeouts: u64,
    /// Requests for a sealed block that failed, timeouts included.
    pub fetch_errors: u64,
    /// The longest one sealed block took to arrive after it was first asked for, seconds.
    pub stalled_seconds_max: u64,
    /// The longest time without any shred, as seen when a sealed block arrived, seconds.
    pub stream_silent_seconds_max: u64,
    /// Whether the shred channel closed: the stream task ended.
    pub stream_closed: bool,
    /// Blocks applied from their receipts since the last one that sealed from shreds.
    pub receipts_since_shreds: u64,
    /// Blocks applied from their receipts after the first one that sealed from shreds: the part of the
    /// run in which pending was not ahead.
    pub receipts_after_catch_up: u64,
    /// The blocks, first and last, that pending held and that had not sealed when the drain ended: the
    /// timeout passed or a second signal came. `None` when everything sealed.
    pub unsealed: Option<(u64, u64)>,
    /// Where the time of the live path went.
    pub latency: LatencyReport,
    /// `(block, 0)` frames the stream saw again: `StreamStats::first_copies`. Left for the caller.
    pub first_copies: u64,
    /// Of those, the ones that differed from the copy they repeat. Left for the caller.
    pub first_copies_differing: u64,
}

impl FollowReport {
    /// Whether the follow proved the ordering: every seal and the end compared equal, and the stream carried it
    /// (the terms of `run`'s verdict, from one function: a block sealed from shreds, at least half of the blocks from
    /// the first one on sealed from shreds, and fewer than `STREAM_LOST_AFTER` in a row from receipts at the end).
    /// With no block sealed from shreds both sides are the receipts and the digests are equal whatever the order
    /// was, so that is a follow that compared nothing.
    pub fn ok(&self) -> bool {
        // A follow has no catch-up count. The blocks from the first one sealed from shreds on are those that sealed
        // from shreds and those applied from their receipts since that one.
        let sealed = self.stats.seals_from_shreds;
        self.digests_equal
            && self.seal_digest_mismatches == 0
            && stream_held(
                (sealed != 0).then_some(sealed + self.receipts_after_catch_up),
                self.receipts_since_shreds,
                self.receipts_after_catch_up,
            )
    }
}
