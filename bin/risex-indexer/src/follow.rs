//! Follows the chain live: shreds feed a pending state as they arrive, and every block is checked against
//! its sealed receipts.
//!
//! The state here is a [`Digest`], a running hash of what was applied. It proves the ordering mechanism in
//! two steps. At every seal, [`SealCheck`] compares what pending held at the end of that block
//! with the sealed digest. At the end, once everything pending holds has sealed, the two digests must be
//! equal. The second alone would prove little: a rollback copies sealed over pending and so hides any
//! difference before it.

use std::{
    collections::BTreeMap,
    future::Future,
    ops::ControlFlow,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use alloy::primitives::{B256, Keccak256};
use eyre::WrapErr;
use risex_order::{Apply, Follower, Ordered, Orderer, Stats};
use risex_source::{Block, BlockSource, SourceError, TxLogs, shred::StreamItem};
use serde::Serialize;
use tokio::{
    sync::mpsc,
    task::{JoinError, JoinHandle},
};
use tracing::{info, warn};

use crate::latency::{Histogram, Summary};

/// A running hash of the log-bearing transactions applied: keccak(prev ‖ block ‖ timestamp ‖ tx hash ‖ logs).
///
/// Transactions without logs are skipped because the seal check does not compare them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Digest {
    /// Log-bearing transactions applied.
    pub txs: u64,
    /// The hash after the last of them.
    pub hash: B256,
}

impl Apply for Digest {
    fn apply(&mut self, block: u64, timestamp: u64, tx: &TxLogs) {
        if tx.logs.is_empty() {
            return;
        }
        let mut hasher = Keccak256::new();
        hasher.update(self.hash);
        hasher.update(block.to_be_bytes());
        hasher.update(timestamp.to_be_bytes());
        hasher.update(tx.tx_hash);
        for log in &tx.logs {
            // Lengths are hashed so that no two different log lists share an encoding.
            hasher.update(log.address);
            hasher.update((log.data.topics().len() as u64).to_be_bytes());
            for topic in log.data.topics() {
                hasher.update(topic);
            }
            hasher.update((log.data.data.len() as u64).to_be_bytes());
            hasher.update(&log.data.data);
        }
        self.hash = hasher.finalize();
        self.txs += 1;
    }
}

/// Drives a [`Follower`] and checks every seal: pending, at the end of the sealed block, must have been
/// exactly the sealed state. That holds for a block applied from its receipts too, and it is the only check
/// of a completed block, whose pending transactions came partly from shreds and partly from receipts.
#[derive(Debug, Default)]
pub struct SealCheck {
    /// The pending digest after the last transaction emitted for each unsealed block.
    pending_at: BTreeMap<u64, Digest>,
    /// Seals where pending had not held the sealed state.
    pub mismatches: u64,
}

impl SealCheck {
    /// Applies `item` to `follower` and checks it.
    pub fn on(&mut self, item: &Ordered, follower: &mut Follower<Digest>) {
        match item {
            Ordered::Tx { block, .. } => {
                follower.on(item);
                self.pending_at.insert(*block, follower.pending().clone());
            }
            Ordered::Rollback { block, .. } => {
                follower.on(item);
                self.pending_at.split_off(block);
            }
            Ordered::Seal { block, .. } => {
                // A block pending emitted nothing for left pending where the block before did, which is
                // where sealed stands now.
                let held = self
                    .pending_at
                    .remove(&block.number)
                    .unwrap_or_else(|| follower.sealed().clone());
                follower.on(item);
                self.mismatches += u64::from(held != *follower.sealed());
            }
        }
    }
}

/// How long after the stop the blocks pending holds may take to seal before the run gives up.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(60);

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
    /// Requests for a sealed block that were not answered within [`FETCH_TIMEOUT`].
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
    /// One consumer call for a sealed block: the sealed apply and everything the consumer does at a seal.
    pub on_seal: Summary,
    /// One consumer call for a rollback: the copy of the sealed state over the pending one.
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
fn keep_slowest(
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
struct Stages {
    shred_queue: Histogram,
    shred_queue_first: Histogram,
    shred_parse: Histogram,
    shred_handover: Histogram,
    shred_to_applied: Histogram,
    on_tx: Histogram,
    on_seal: Histogram,
    on_rollback: Histogram,
    shreds_untimed: u64,
    slowest: Vec<SlowShred>,
    slowest_tx: Vec<SlowCall>,
    slowest_seal: Vec<SlowCall>,
    tail_shred_late: Histogram,
}

impl Stages {
    const SLOWEST: usize = 16;
    const SLOWEST_SEALS: usize = 8;

    /// Records a shred whose transactions pending now holds.
    fn applied(&mut self, total: Duration, mut shred: SlowShred) {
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

    fn report<F>(self, fetching: &Timed<F>) -> LatencyReport {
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

/// How long one request for a sealed block may take. An endpoint that accepts a request and never
/// answers would otherwise hold the sealed side forever, silently.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// The first wait after a failed fetch; doubled per failure up to [`BACKOFF_MAX`].
const BACKOFF_MIN: Duration = Duration::from_millis(200);
const BACKOFF_MAX: Duration = Duration::from_secs(5);

/// The least time between two warnings of the same kind about one block.
const WARN_EVERY: Duration = Duration::from_secs(30);

/// Counters of the sealed fetch, shared between the follow loop and the fetch in flight.
#[derive(Debug, Default)]
pub struct FetchStats {
    /// Requests given up after [`FETCH_TIMEOUT`].
    pub timeouts: AtomicU64,
    /// Failed requests, timeouts included. "Not available yet" is not a failure.
    pub errors: AtomicU64,
    /// The longest one block took from the first request for it to its arrival, whole seconds.
    pub stalled_seconds_max: AtomicU64,
    /// The newest block seen in shreds: how far the chain is known to be.
    pub tip: AtomicU64,
}

/// `source.block(number)`, given up after [`FETCH_TIMEOUT`].
pub async fn block_in_time<B: BlockSource>(
    source: &mut B,
    number: u64,
) -> Result<Block, SourceError> {
    tokio::time::timeout(FETCH_TIMEOUT, source.block(number))
        .await
        .unwrap_or(Err(SourceError::Timeout {
            block: number,
            seconds: FETCH_TIMEOUT.as_secs(),
        }))
}

/// A future that times each of its polls: how long it kept the task that polls it.
struct Timed<F> {
    inner: Pin<Box<F>>,
    polls: Histogram,
    total: Duration,
}

impl<F: Future> Future for Timed<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let began = Instant::now();
        let polled = self.inner.as_mut().poll(cx);
        let took = began.elapsed();
        self.polls.record(took);
        self.total += took;
        polled
    }
}

/// A spawned task as a future, aborted when dropped: it does not outlive whoever awaits it.
struct Task<T>(JoinHandle<T>);

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T> Future for Task<T> {
    type Output = Result<T, JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

/// Fetches sealed block `number`, for as long as it takes.
///
/// While the node does not have the block yet it is asked again every `poll`. A request that fails or
/// is not answered in time is retried after a backoff, so a broken endpoint is not hammered. Both say so
/// in the log, at most once per [`WARN_EVERY`]: a sealed side that does not advance must be visible.
///
/// Owns the source and hands it back, so the caller can keep one fetch in flight across its loop turns.
pub async fn fetch<B: BlockSource>(
    mut source: B,
    number: u64,
    poll: Duration,
    stats: Arc<FetchStats>,
) -> (B, Block) {
    let asked = tokio::time::Instant::now();
    let mut backoff = BACKOFF_MIN;
    // Failures since the last warning about them, and when that was.
    let (mut failures, mut warned) = (0u64, None::<tokio::time::Instant>);
    let mut stall_warned = asked;
    loop {
        source.chain_tip(stats.tip.load(Ordering::Relaxed));
        let wait = match block_in_time(&mut source, number).await {
            Ok(block) => {
                // A stall that was reported must be seen to end.
                if warned.is_some() || stall_warned != asked {
                    let seconds = asked.elapsed().as_secs();
                    info!(block = number, seconds, "sealed side advances again");
                }
                return (source, block);
            }
            Err(SourceError::NotYetAvailable(_)) => {
                backoff = BACKOFF_MIN;
                poll
            }
            Err(error) => {
                if matches!(error, SourceError::Timeout { .. }) {
                    stats.timeouts.fetch_add(1, Ordering::Relaxed);
                }
                stats.errors.fetch_add(1, Ordering::Relaxed);
                failures += 1;
                if warned.is_none_or(|at| at.elapsed() >= WARN_EVERY) {
                    warn!(block = number, %error, failures, retry_in = ?backoff, "sealed block fetch failed");
                    (failures, warned) = (0, Some(tokio::time::Instant::now()));
                }
                let wait = backoff;
                backoff = (backoff * 2).min(BACKOFF_MAX);
                wait
            }
        };
        tokio::time::sleep(wait).await;
        let stalled = asked.elapsed().as_secs();
        stats
            .stalled_seconds_max
            .fetch_max(stalled, Ordering::Relaxed);
        if stall_warned.elapsed() >= WARN_EVERY {
            warn!(seconds = stalled, "sealed side stalled at block {number}");
            stall_warned = tokio::time::Instant::now();
        }
    }
}

/// This many blocks in a row applied from their receipts, after shreds had sealed blocks, mean the
/// stream is lost: pending is not ahead of the chain any more.
pub const STREAM_LOST_AFTER: u64 = 60;

/// How long without any shred, while sealed blocks arrive, before the log says so; and how often after.
const STREAM_SILENT: Duration = Duration::from_secs(10);
const STREAM_SILENT_WARN_EVERY: Duration = Duration::from_secs(60);

/// Lead times in whole milliseconds, counted per value: a process that runs for weeks keeps the same
/// 16 KiB. The last bucket also holds everything longer.
struct LeadTimes {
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

    fn record(&mut self, lead: Duration) {
        let bucket = (lead.as_millis() as usize).min(Self::BUCKETS - 1);
        self.counts[bucket] = self.counts[bucket].saturating_add(1);
        self.total += 1;
    }

    /// The `p`-th percentile in milliseconds, 0 when nothing was recorded.
    fn percentile(&self, p: u64) -> u64 {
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

/// Follows the chain from block `start`: `shreds` feed pending, `sealed` is polled every `poll` for the next
/// sealed block. Every step is handed to `on_item` in the order a [`Follower`] must apply it.
///
/// Ends at once when `on_item` breaks. Otherwise runs until `stop` resolves, then keeps fetching sealed
/// blocks until every block pending holds is sealed. While it waits for those it still takes the shreds
/// of the block pending is in, and no later one, so a stop does not look like a block cut short. If
/// they have not sealed [`DRAIN_TIMEOUT`] after the stop, or `hurry` resolves first (a second signal),
/// the run ends where the sealed side stands and the report names the blocks left unsealed.
///
/// The digest fields of the report are left for the caller.
pub async fn drive<B: BlockSource + Send + 'static>(
    start: u64,
    mut shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    mut on_item: impl AsyncFnMut(&Ordered) -> ControlFlow<()>,
) -> eyre::Result<FollowReport> {
    let mut orderer = Orderer::new(start);
    // The last block that rolled back, to tell a shred that came too late from one that never came,
    // and whether a late shred of it was already logged: one line per block, the rest are counted.
    let mut rolled_back = None;
    let mut late_logged = false;
    // The last block applied from its receipts after catch-up, and when its fetch ended.
    let mut from_receipts = None::<(u64, Instant)>;
    let mut out = Vec::new();
    let mut report = FollowReport::default();
    // When the latest shred of each unsealed block arrived.
    let mut last_shred: BTreeMap<u64, Instant> = BTreeMap::new();
    let mut leads = LeadTimes::default();
    let mut stages = Stages::default();
    // After the stop, the last block whose shreds are still taken.
    let mut last_block = u64::MAX;
    let mut shreds_open = true;
    // When any shred last arrived, and when its absence was last warned about.
    let mut shred_seen = tokio::time::Instant::now();
    let mut silence_warned = None::<tokio::time::Instant>;

    let fetch_stats = Arc::new(FetchStats::default());
    // On its own task: decoding a block's receipts must not keep the loop from taking shreds.
    let fetch_task = |source, number| {
        Task(tokio::spawn(fetch(
            source,
            number,
            poll,
            Arc::clone(&fetch_stats),
        )))
    };
    let mut fetching = Timed {
        inner: Box::pin(fetch_task(sealed, start)),
        polls: Histogram::default(),
        total: Duration::ZERO,
    };
    // Armed at the stop.
    let give_up = tokio::time::sleep(DRAIN_TIMEOUT);
    tokio::pin!(stop, hurry, give_up);
    let period = Duration::from_secs(60);
    let mut status = tokio::time::interval_at(tokio::time::Instant::now() + period, period);

    'follow: loop {
        // The shred this turn took, if it is one to time: when it was read from the socket, and what
        // is known of it so far. Reset every turn, so a seal or a tick never times an earlier shred.
        let mut timed = None::<(Instant, SlowShred)>;
        tokio::select! {
            biased;
            () = &mut stop, if last_block == u64::MAX => {
                last_block = orderer.pending_tip();
                give_up.as_mut().reset(tokio::time::Instant::now() + DRAIN_TIMEOUT);
                info!(last_block, "stopping: waiting for the blocks pending holds to seal");
            }
            // The drain is over, whether or not it finished: a second signal, or the timeout.
            () = async {
                tokio::select! {
                    () = &mut hurry => {}
                    () = &mut give_up => {}
                }
            }, if last_block != u64::MAX => {
                report.unsealed = Some((orderer.next_sealed(), orderer.pending_tip()));
                break 'follow;
            }
            item = shreds.recv(), if shreds_open => match item {
                Some(StreamItem::Shred { shred, recv, parsed }) => {
                    let block = shred.block_number;
                    shred_seen = tokio::time::Instant::now();
                    fetch_stats.tip.fetch_max(block, Ordering::Relaxed);
                    if (orderer.next_sealed()..=last_block).contains(&block) {
                        last_shred.insert(block, recv);
                        // Before the first seal from shreds they wait behind receipts by design.
                        if orderer.stats().seals_from_shreds != 0 {
                            let taken = Instant::now();
                            let queue = taken.saturating_duration_since(recv);
                            stages.shred_queue.record(queue);
                            stages.shred_parse.record(parsed.saturating_duration_since(recv));
                            if shred.shred_idx == 0 {
                                stages.shred_queue_first.record(queue);
                            } else {
                                stages.shred_handover.record(taken.saturating_duration_since(parsed));
                            }
                            let queue_us = u64::try_from(queue.as_micros()).unwrap_or(u64::MAX);
                            let shred_idx = shred.shred_idx;
                            timed = Some((recv, SlowShred { block, shred_idx, txs: 0, queue_us, total_us: 0 }));
                        }
                        orderer.on_shred(&shred, &mut out);
                    } else if block < orderer.next_sealed() {
                        report.late_shreds += 1;
                        if let Some((_, fetched)) = from_receipts.filter(|(n, _)| *n == block) {
                            stages.tail_shred_late.record(recv.saturating_duration_since(fetched));
                        }
                        if rolled_back == Some(block) {
                            report.shreds_after_rollback += 1;
                            if !late_logged {
                                late_logged = true;
                                warn!(block, shred_idx = shred.shred_idx, "shred of the rolled-back block arrived after its seal");
                            }
                        }
                    }
                }
                Some(StreamItem::Gap { after, next, reason }) => {
                    report.stream_gaps += 1;
                    orderer.on_gap();
                    warn!(?after, ?next, ?reason, "shred stream gap");
                }
                Some(StreamItem::Connected) => info!("shred stream connected"),
                Some(StreamItem::Disconnected { bytes, seconds }) => warn!(bytes, seconds, "shred stream disconnected"),
                None => {
                    shreds_open = false;
                    report.stream_closed = true;
                    warn!("shred stream closed: every block is applied from its receipts from here");
                }
            },
            fetched = &mut fetching => {
                // The loop never aborts the task while it runs: this is a panic in the source.
                let (source, block) = fetched.wrap_err("the sealed fetch task failed")?;
                let fetched = Instant::now();
                let number = block.number;
                let before = orderer.stats().seals_from_shreds;
                orderer.on_sealed(block, &mut out)?;
                report.blocks += 1;
                let from_shreds = orderer.stats().seals_from_shreds > before;
                let recv = last_shred.remove(&number);
                if let Some(recv) = recv.filter(|_| from_shreds) {
                    leads.record(fetched.saturating_duration_since(recv));
                }
                // Receive times of blocks that sealed without being asked for here do not pile up.
                last_shred = last_shred.split_off(&orderer.next_sealed());
                report.receipts_since_shreds =
                    if from_shreds { 0 } else { report.receipts_since_shreds + 1 };
                // Before the first seal from shreds the run is catching up, which is not a stream fault.
                if !from_shreds && orderer.stats().seals_from_shreds != 0 {
                    report.receipts_after_catch_up += 1;
                    from_receipts = Some((number, fetched));
                    if report.receipts_since_shreds == STREAM_LOST_AFTER {
                        warn!(
                            sealed = number,
                            blocks = STREAM_LOST_AFTER,
                            "pending is not ahead: these last blocks all came from their receipts"
                        );
                    }
                }
                // Sealed blocks advance and shreds do not arrive: pending is no longer ahead.
                let silent = shred_seen.elapsed();
                report.stream_silent_seconds_max =
                    report.stream_silent_seconds_max.max(silent.as_secs());
                if silent >= STREAM_SILENT
                    && silence_warned.is_none_or(|at| at.elapsed() >= STREAM_SILENT_WARN_EVERY)
                {
                    warn!(
                        seconds = silent.as_secs(),
                        sealed = number,
                        "no shred arrived while sealed blocks advance"
                    );
                    silence_warned = Some(tokio::time::Instant::now());
                }
                fetching.inner.set(fetch_task(source, number + 1));
            }
            _ = status.tick() => info!(
                blocks = report.blocks,
                pending_tip = orderer.pending_tip(),
                stats = ?orderer.stats(),
                stream_gaps = report.stream_gaps,
                seconds_since_shred = shred_seen.elapsed().as_secs(),
                receipts_since_shreds = report.receipts_since_shreds,
                receipts_after_catch_up = report.receipts_after_catch_up,
                shreds_after_rollback = report.shreds_after_rollback,
                applied_p50_us = stages.shred_to_applied.quantile_us(500),
                applied_p99_us = stages.shred_to_applied.quantile_us(990),
                "following"
            ),
        }
        for item in out.drain(..) {
            if let Ordered::Rollback { block, cause } = &item {
                rolled_back = Some(*block);
                late_logged = false;
                warn!(
                    block,
                    ?cause,
                    "rollback: pending did not match the sealed block"
                );
            }
            let began = Instant::now();
            let flow = on_item(&item).await;
            let took = began.elapsed();
            match item {
                Ordered::Tx { .. } => {
                    stages.on_tx.record(took);
                    keep_slowest(&mut stages.slowest_tx, Stages::SLOWEST, &item, began, took);
                    if let Some((_, shred)) = &mut timed {
                        shred.txs += 1;
                    }
                }
                Ordered::Seal { .. } => {
                    stages.on_seal.record(took);
                    keep_slowest(
                        &mut stages.slowest_seal,
                        Stages::SLOWEST_SEALS,
                        &item,
                        began,
                        took,
                    );
                }
                Ordered::Rollback { .. } => stages.on_rollback.record(took),
            }
            // The consumer ends the run: nothing it was given can be taken further.
            if flow.is_break() {
                break 'follow;
            }
        }
        match timed {
            Some((_, SlowShred { txs: 0, .. })) => stages.shreds_untimed += 1,
            Some((recv, shred)) => stages.applied(recv.elapsed(), shred),
            None => {}
        }
        if last_block != u64::MAX && !orderer.pending_ahead() {
            break;
        }
    }

    report.stats = *orderer.stats();
    report.latency = stages.report(&fetching);
    report.lead_ms_p50 = leads.percentile(50);
    report.lead_ms_p99 = leads.percentile(99);
    report.fetch_timeouts = fetch_stats.timeouts.load(Ordering::Relaxed);
    report.fetch_errors = fetch_stats.errors.load(Ordering::Relaxed);
    report.stalled_seconds_max = fetch_stats.stalled_seconds_max.load(Ordering::Relaxed);
    Ok(report)
}

/// Follows the chain with a [`Digest`] as the state and checks the ordering: see the module documentation
/// and [`drive`].
pub async fn run<B: BlockSource + Send + 'static>(
    start: u64,
    shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    stop: impl Future<Output = ()>,
) -> eyre::Result<FollowReport> {
    let mut follower = Follower::new(Digest::default());
    let mut check = SealCheck::default();
    let on_item = async |item: &Ordered| {
        check.on(item, &mut follower);
        ControlFlow::Continue(())
    };
    let hurry = std::future::pending();
    let mut report = drive(start, shreds, sealed, poll, stop, hurry, on_item).await?;
    // Pending and sealed could not be compared.
    if let Some((first, _)) = report.unsealed {
        eyre::bail!(
            "block {first} did not seal within {DRAIN_TIMEOUT:?} of the stop; pending still holds it"
        );
    }
    report.seal_digest_mismatches = check.mismatches;
    report.digests_equal = follower.pending() == follower.sealed();
    info!(
        pending = ?follower.pending(),
        sealed = ?follower.sealed(),
        "digests at the end"
    );
    Ok(report)
}
