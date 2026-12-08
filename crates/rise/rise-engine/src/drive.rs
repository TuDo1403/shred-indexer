//! The loop that turns a shred stream and a block source into ordered transactions, seals and rollbacks, with
//! the latency stages of each, shared by `follow` and `run`.

use std::{
    collections::BTreeMap,
    future::Future,
    ops::ControlFlow,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use eyre::WrapErr;
use rise_order::{Ordered, Orderer};
use rise_source::{
    BlockSource,
    shred::{RawStorage, StreamItem},
};
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::{
    latency::Histogram,
    phase::{Event, PhaseCell},
};

mod fetch;
mod report;
#[cfg(test)]
mod tests;

pub(crate) use fetch::block_in_time;
pub use fetch::{FETCH_TIMEOUT, FetchStats, fetch};
use fetch::{Task, Timed};
pub use report::{FollowReport, LatencyReport, SlowCall, SlowShred};
use report::{LeadTimes, Stages, keep_slowest};

/// This many blocks in a row applied from their receipts, after shreds had sealed blocks, mean the
/// stream is lost: pending is not ahead of the chain any more.
pub(crate) const STREAM_LOST_AFTER: u64 = 60;

/// Whether the shred stream carried a run or a follow: catch-up ended (`after_catch_up` is the blocks from the
/// first one sealed from shreds on, `None` if none ever was), the stream was not lost at the end, and at least
/// half of the blocks after catch-up sealed from shreds. The one place these terms are written: the verdicts of
/// `run` ([`RunReport::ok`](crate::options::RunReport::ok)) and of `follow` ([`FollowReport::ok`]) both call it.
pub(crate) fn stream_held(
    after_catch_up: Option<u64>,
    receipts_since_shreds: u64,
    receipts_after_catch_up: u64,
) -> bool {
    after_catch_up.is_some_and(|blocks| {
        receipts_since_shreds < STREAM_LOST_AFTER && receipts_after_catch_up * 2 <= blocks
    })
}

/// How often the loop makes its [`DriveTick`] when the caller wants one, and how many of those pass between two
/// status lines: the line stays at one a minute.
const TICK: Duration = Duration::from_secs(5);
const TICKS_PER_LINE: u32 = 12;

/// What the loop holds that a status reader cannot reach: copied at the tick (see [`Step::Tick`]).
#[derive(Debug, Clone)]
pub struct DriveTick {
    /// Sealed blocks the loop took.
    pub blocks: u64,
    /// The block pending is in.
    pub pending_tip: u64,
    /// The next block to seal.
    pub next_sealed: u64,
    /// The orderer's counters.
    pub orderer: rise_order::Stats,
    /// Gaps in the shred stream.
    pub stream_gaps: u64,
    /// Seconds since any shred arrived.
    pub seconds_since_shred: u64,
    /// Blocks in a row applied from receipts.
    pub receipts_since_shreds: u64,
    /// Shred to applied, cumulative.
    pub applied: Histogram,
    /// Sealed fetch requests given up after their timeout.
    pub fetch_timeouts: u64,
    /// Failed sealed fetch requests.
    pub fetch_errors: u64,
    /// The longest a block took to arrive, whole seconds.
    pub stalled_seconds_max: u64,
    /// Seconds since the sealed side last took a block, as the ticks saw it (to within one tick).
    pub seconds_since_sealed: u64,
}

/// What the loop hands its caller.
#[derive(Debug)]
pub enum Step<'a> {
    /// A step in the order a `Follower` must apply it: with the time the shred that produced it arrived, when
    /// there is one, and whether it is the last of those that are ready now (the end of a burst: a caller that
    /// batches its work flushes there).
    Item(&'a Ordered, Option<Instant>, bool),
    /// The loop's figures, every few seconds, only when the caller asked for them (`ticks`). The caller's
    /// reply is not looked at: a tick never ends the run.
    Tick(Box<DriveTick>),
}

/// How long without any shred, while sealed blocks arrive, before the log says so; and how often after.
const STREAM_SILENT: Duration = Duration::from_secs(10);

const STREAM_SILENT_WARN_EVERY: Duration = Duration::from_secs(60);

/// Follows the chain from block `start`: `shreds` feed pending, `sealed` is polled every `poll` for the next
/// sealed block. Every step is handed to `on_item` in the order a `Follower` must apply it, with the
/// time the shred that produced it arrived, when there is one, and whether it is the last of those that are
/// ready now (the end of a burst: a caller that batches its work flushes there).
///
/// Ends at once when `on_item` breaks. Otherwise runs until `stop` resolves, then keeps fetching sealed
/// blocks until every block pending holds is sealed. While it waits for those it still takes the shreds
/// of the block pending is in, and no later one, so a stop does not look like a block cut short. If
/// they have not sealed `DRAIN_TIMEOUT` after the stop, or `hurry` resolves first (a second signal),
/// the run ends where the sealed side stands and the report names the blocks left unsealed.
///
/// The sealed fetch, and with it the source's own tasks, runs on `fetch_on`: a block's receipts are
/// megabytes of JSON to decode, and the runtime `drive` is polled by may be a thread kept for the shreds.
///
/// With `ticks`, `on_item` also gets a [`Step::Tick`] every five seconds and the status line comes at every
/// twelfth, with the same fields; without, nothing is built and the line comes every 60 s as before.
///
/// `phase` is the run's phase: the loop moves it at the stop (a run that is told to stop while the sealed side has
/// already ended it stays ended) and takes no more shreds, and ends once what pending held has sealed, when it says
/// the run is stopping. A caller with no run to share it with passes a fresh one.
///
/// `extra` is read for the status line every 60 s: what the caller wants said beside the loop's own counters,
/// so that the loop need not know the host. The digest fields of the report are left for the caller.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change"
)]
// Eleven because where the fetch runs is the caller's choice; a struct for them would only move the same fields.
#[allow(clippy::too_many_arguments)]
pub async fn drive_steps<B: BlockSource + Send + 'static>(
    start: u64,
    mut shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    fetch_on: &tokio::runtime::Handle,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    extra: impl Fn() -> String,
    ticks: bool,
    phase: &PhaseCell,
    mut on_item: impl AsyncFnMut(Step<'_>) -> ControlFlow<()>,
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
    // After the stop, the last block whose shreds are still taken. Whether the stop came is the run's phase, which
    // this loop moves at the stop and then holds the result of: no read of the shared cell per turn.
    let mut last_block = u64::MAX;
    let mut now = phase.get();
    let mut shreds_open = true;
    // Shreds taken since the sealed fetch was last given a turn.
    let mut streak = 0;
    // When any shred last arrived, and when its absence was last warned about.
    let mut shred_seen = tokio::time::Instant::now();
    let mut silence_warned = None::<tokio::time::Instant>;

    let fetch_stats = Arc::new(FetchStats::default());
    // On its own task: decoding a block's receipts must not keep the loop from taking shreds. A source that
    // spawns tasks of its own (`Ahead`) spawns them from in there, so on `fetch_on` too.
    let fetch_task = |source, number| {
        Task(fetch_on.spawn(fetch(source, number, poll, Arc::clone(&fetch_stats))))
    };
    let mut fetching = Timed {
        inner: Box::pin(fetch_task(sealed, start)),
        polls: Histogram::default(),
        total: Duration::ZERO,
    };
    // Armed at the stop.
    let give_up = tokio::time::sleep(DRAIN_TIMEOUT);
    tokio::pin!(stop, hurry, give_up);
    let period = if ticks { TICK } else { Duration::from_secs(60) };
    let mut status = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    let mut ticked = 0u32;
    // The block count at the last tick and when it last changed: a sealed side that stands still is seen
    // here, at the tick, and not by anything per block.
    let (mut seen_blocks, mut sealed_moved) = (0u64, Instant::now());

    'follow: loop {
        // The shred this turn took, if it is one to time: when it was read from the socket, and what
        // is known of it so far. Reset every turn, so a seal or a tick never times an earlier shred.
        let mut timed = None::<(Instant, SlowShred)>;
        tokio::select! {
            biased;
            () = &mut stop, if !now.stopping() => {
                now = phase.apply(Event::Stop);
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
            }, if now.stopping() => {
                report.unsealed = Some((orderer.next_sealed(), orderer.pending_tip()));
                break 'follow;
            }
            item = shreds.recv(), if shreds_open && streak < FAIR_AFTER => match item {
                Some(StreamItem::Shred { shred, recv, parsed, storage }) => {
                    streak += 1;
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
                        orderer.on_shred(shred, storage.map(RawStorage::into_text), &mut out);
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
                Some(StreamItem::Disconnected { bytes, seconds, reason }) => warn!(bytes, seconds, reason, "shred stream disconnected"),
                None => {
                    shreds_open = false;
                    report.stream_closed = true;
                    warn!("shred stream closed: every block is applied from its receipts from here");
                }
            },
            fetched = &mut fetching => {
                // The loop never aborts the task while it runs: this is a panic in the source.
                streak = 0;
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
            // The shreds are held back for this turn, and the fetch above was polled and was not ready.
            () = std::future::ready(()), if streak >= FAIR_AFTER => streak = 0,
            _ = status.tick() => {
                ticked += 1;
                if ticks {
                    if report.blocks != seen_blocks {
                        (seen_blocks, sealed_moved) = (report.blocks, Instant::now());
                    }
                    let tick = DriveTick {
                        seconds_since_sealed: sealed_moved.elapsed().as_secs(),
                        blocks: report.blocks,
                        pending_tip: orderer.pending_tip(),
                        next_sealed: orderer.next_sealed(),
                        orderer: *orderer.stats(),
                        stream_gaps: report.stream_gaps,
                        seconds_since_shred: shred_seen.elapsed().as_secs(),
                        receipts_since_shreds: report.receipts_since_shreds,
                        applied: stages.shred_to_applied.clone(),
                        fetch_timeouts: fetch_stats.timeouts.load(Ordering::Relaxed),
                        fetch_errors: fetch_stats.errors.load(Ordering::Relaxed),
                        stalled_seconds_max: fetch_stats.stalled_seconds_max.load(Ordering::Relaxed),
                    };
                    let _ = on_item(Step::Tick(Box::new(tick))).await;
                }
                if !ticks || ticked.is_multiple_of(TICKS_PER_LINE) {
                    info!(
                        blocks = report.blocks,
                        pending_tip = orderer.pending_tip(),
                        stats = ?orderer.stats(),
                        stream_gaps = report.stream_gaps,
                        seconds_since_shred = shred_seen.elapsed().as_secs(),
                        receipts_since_shreds = report.receipts_since_shreds,
                        receipts_after_catch_up = report.receipts_after_catch_up,
                        shreds_after_rollback = report.shreds_after_rollback,
                        host = %extra(),
                        applied_p50_us = stages.shred_to_applied.quantile_us(500),
                        applied_p99_us = stages.shred_to_applied.quantile_us(990),
                        "following"
                    );
                }
            }
        }
        let items = out.len();
        for (at, item) in out.drain(..).enumerate() {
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
            // The shred whose turn this is, when it is one to time: what its transactions are measured from.
            let last = at + 1 == items;
            let flow = on_item(Step::Item(
                &item,
                timed.as_ref().map(|(recv, _)| *recv),
                last,
            ))
            .await;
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
        if now.stopping() && !orderer.pending_ahead() {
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

/// [`drive_steps`] for a caller that wants the steps only: no tick is made, and `on_item` is called as it
/// always was.
// Nine: `drive_steps` without its ticks and phase.
#[allow(clippy::too_many_arguments)]
pub async fn drive<B: BlockSource + Send + 'static>(
    start: u64,
    shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    fetch_on: &tokio::runtime::Handle,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    extra: impl Fn() -> String,
    mut on_item: impl AsyncFnMut(&Ordered, Option<Instant>, bool) -> ControlFlow<()>,
) -> eyre::Result<FollowReport> {
    let steps = async |step: Step<'_>| match step {
        Step::Item(item, received, last) => on_item(item, received, last).await,
        Step::Tick(_) => ControlFlow::Continue(()),
    };
    drive_steps(
        start,
        shreds,
        sealed,
        poll,
        fetch_on,
        stop,
        hurry,
        extra,
        false,
        &PhaseCell::default(),
        steps,
    )
    .await
}

/// How many shreds in a row the loop takes before its next turn goes to the sealed fetch: the select takes a
/// ready shred before anything else, so a stream that is never idle would otherwise keep a seal waiting.
const FAIR_AFTER: usize = 64;

/// How long after the stop the blocks pending holds may take to seal before the run gives up.
pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(60);
