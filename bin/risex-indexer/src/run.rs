//! Runs the reducer live: a snapshot is loaded into a pending and a sealed state, the blocks since the
//! snapshot are caught up from their receipts, and from the live tip on shreds feed the pending state.
//!
//! A state that can no longer be trusted is not followed further and not saved: by default the run stops
//! on the first reducer error of the sealed side, on a log of a tracked contract that does not decode (how
//! a contract upgrade shows), and on a market opened on a grid the order book does not store. Re-seeding
//! is a fresh bootstrap by whoever supervises the process. [`OnError::Continue`] records and goes on,
//! for a verification run that has to see everything that goes wrong.

use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use alloy::primitives::{Address, B256, U256};
use eyre::{WrapErr, ensure};
use risex_log::{LogHandle, LogStats};
use risex_order::Stats;
use risex_source::{BlockSource, shred::StreamItem};
use risex_store::Header;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tracing::{error, info, warn};

use risex_config::Emitters;

use crate::{
    drive::{FETCH_TIMEOUT, FollowReport, LatencyReport, STREAM_LOST_AFTER, block_in_time},
    exact::Exact,
    latency::Summary,
    monitor::{Monitor, MonitorOptions, MonitorReport},
    pending::{PendingSide, forward, on_thread},
    reducer::Reducer,
    sealed::{Progress, SealedEnd, SealedSide},
    start::Start,
    write_jsonl,
};

/// Where a run reads and writes.
#[derive(Debug, Clone)]
pub struct RunPaths {
    /// Where the sealed state is written as a snapshot at the end.
    pub out_snapshot: PathBuf,
    /// Directory for `errors.jsonl` and `inexact.jsonl` of the sealed side.
    pub out: PathBuf,
    /// The event log directory, when the run keeps one: history snapshots are written there, and the stop
    /// when the run ends itself.
    pub log: Option<PathBuf>,
}

impl RunPaths {
    /// Takes the locks a run writes under: the log directory's (its open segment has one writer) and the
    /// snapshot's own (its temporary file is shared). Held until the result is dropped; a second run on the
    /// same files is refused, and a lock a dead process held is not one.
    pub fn lock(&self) -> eyre::Result<Vec<risex_store::FileLock>> {
        let mut held = Vec::new();
        if let Some(log) = &self.log {
            held.push(risex_store::FileLock::acquire(&log.join("LOCK"))?);
        }
        let mut snapshot = self.out_snapshot.as_os_str().to_owned();
        snapshot.push(".lock");
        held.push(risex_store::FileLock::acquire(Path::new(&snapshot))?);
        Ok(held)
    }
}

/// What a run does when the sealed state can no longer be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum OnError {
    /// End the run at once, without writing the state.
    #[default]
    Stop,
    /// Record it and go on: a verification run has to see everything that goes wrong.
    Continue,
}

/// How a run behaves.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// The chain the sealed endpoint serves. A snapshot of another chain is refused.
    pub chain_id: u64,
    /// What a reducer error, an undecodable log or an unconfirmed grid does.
    pub on_error: OnError,
    /// Sealed blocks between two writes of the sealed state to `RunPaths::out_snapshot` while the run
    /// goes on. 0 writes it at the end only.
    pub snapshot_every: u64,
    /// Sealed blocks between two history snapshots, written at every block whose number is a multiple of
    /// it, to the event log directory. 0, or no log directory, writes none.
    pub history_every: u64,
    /// How often the next sealed block is asked for while the node does not have it yet.
    pub poll: Duration,
    /// The tracked contracts: a log of one of them that does not decode is an error.
    pub tracked: Emitters,
    /// Keeps the set of liquidatable accounts current on the pending state, when given.
    pub monitor: Option<MonitorOptions>,
    /// Messages the pending side may send ahead of the sealed side, sealed blocks mostly; when that many
    /// wait, it waits. At least 1: a run with 0 is refused.
    pub sealed_queue: usize,
    /// Runs the pending side on a thread of its own with a runtime of its own, instead of beside the sealed
    /// side on the run's task: the sealed side's work then never runs between two shreds.
    pub pending_thread: bool,
    /// The storage layout files: with them a mark the reducer raises is set from the storage words of its
    /// shred or block (see [`crate::exact`]). Without them marks stay as the reducer leaves them.
    pub exact: Option<ExactFiles>,
}

/// The layout files a run places storage slots with.
#[derive(Debug, Clone)]
pub struct ExactFiles {
    /// The storage roots (`audit/roots.toml`).
    pub roots: PathBuf,
    /// The storage layout (`audit/layout/layout.json`).
    pub layout: PathBuf,
}

/// The one chain read a run makes besides blocks.
pub trait BookConfigs {
    /// `(step size, step price)` the order book stores for the perps `market`, at the block with hash
    /// `block` (`getBookConfig`).
    fn book_config(
        &self,
        market: u16,
        block: B256,
    ) -> impl Future<Output = eyre::Result<(u64, u64)>> + Send;

    /// The word of `slot` in `contract` at the end of the block with hash `block` (`eth_getStorageAt`). An
    /// endpoint that cannot say reads none: the marks of the sealed state are then left as they are.
    fn storage_word(
        &self,
        contract: Address,
        slot: U256,
        block: B256,
    ) -> impl Future<Output = eyre::Result<U256>> + Send {
        let _ = (contract, slot, block);
        async { Err(eyre::eyre!("this endpoint reads no storage")) }
    }
}

/// Why a run ended itself: what made the sealed state untrustworthy, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stopped {
    /// The sealed block.
    pub block: u64,
    /// Position of the transaction in it.
    pub tx_index: u32,
    /// The transaction.
    pub tx_hash: B256,
    /// The reducer error, the log that did not decode, or the grid that was not confirmed.
    pub cause: String,
}

/// What a run saw.
#[derive(Debug, Default, Serialize)]
pub struct RunReport {
    /// The first block applied: the snapshot's block + 1.
    pub start_block: u64,
    /// The block the written snapshot is as of: the last sealed block applied.
    pub end_block: u64,
    /// Sealed blocks applied.
    pub blocks: u64,
    /// Blocks applied from receipts before the first block sealed from shreds. `None` if none ever was.
    pub catch_up_blocks: Option<u64>,
    /// How long that took.
    pub catch_up_seconds: Option<u64>,
    /// The orderer's counters. When the run ended itself, they may count blocks past `stopped_on`.
    #[serde(flatten)]
    pub stats: Stats,
    /// Discontinuities the shred stream reported.
    pub stream_gaps: u64,
    /// Shreds that arrived after their block had sealed.
    pub late_shreds: u64,
    /// Of those, the shreds of a block that had rolled back: pending lost the block for want of them.
    pub shreds_after_rollback: u64,
    /// Reducer errors of the sealed side.
    pub reducer_errors: u64,
    /// Reducer errors of the pending side: transactions a shred carried and pending could not apply.
    /// One that the sealed block also carries is counted in `reducer_errors` as well.
    pub pending_errors: u64,
    /// Marks of the pending state set from the storage words of their shreds, and marks that stayed.
    pub exact_patched: u64,
    /// See `exact_patched`.
    pub exact_unpatched: u64,
    /// Of `exact_patched`, the gaps restored from what the state held before the mark: the shred did not list
    /// their word.
    pub exact_from_prior: u64,
    /// The same for the sealed state, whose marks are settled from the node's storage at their block.
    pub sealed_exact_patched: u64,
    /// See `sealed_exact_patched`.
    pub sealed_exact_unpatched: u64,
    /// Logs of tracked contracts, in sealed blocks, that did not decode.
    pub undecodable: u64,
    /// Markets opened during the run whose grid the order book did not confirm.
    pub unconfirmed_grids: u64,
    /// Why the run ended itself. `None` when it ran until it was told to stop.
    pub stopped_on: Option<Stopped>,
    /// Positions the sealed side reported as not exact, by reason.
    pub inexact: BTreeMap<String, u64>,
    /// Whether the pending state equalled the sealed state at the end, when everything pending held had
    /// sealed. When the run ended itself, pending may hold what it applied past `stopped_on`.
    pub states_equal: bool,
    /// Requests for a sealed block that were not answered in time.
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
    /// Blocks applied from their receipts after catch-up: the part of the run in which pending was not
    /// ahead. Compare with `blocks - catch_up_blocks`.
    pub receipts_after_catch_up: u64,
    /// Snapshots written while the run went on. The one at the end is not counted.
    pub snapshots_written: u64,
    /// Snapshot writes during the run that failed.
    pub snapshot_failures: u64,
    /// History snapshots written while the run went on.
    pub history_snapshots_written: u64,
    /// History snapshot writes that failed.
    pub history_snapshot_failures: u64,
    /// The blocks, first and last, that pending held and that had not sealed when the drain ended (its
    /// timeout, or a second signal). The snapshot is then of the sealed state before them.
    pub unsealed: Option<(u64, u64)>,
    /// What the event log writer did, when the run had one. Not part of [`RunReport::ok`]: a log that
    /// dropped blocks or failed leaves a gap for the backfill, and the indexer is as correct as before.
    pub log: Option<LogStats>,
    /// Where the time of the live path went.
    pub latency: LatencyReport,
    /// What the liquidatable monitor did, when the run had one.
    pub monitor: Option<MonitorReport>,
    /// The copy of the sealed state handed to a periodic snapshot write, microseconds.
    pub snapshot_copy: Summary,
    /// The most messages that waited for the sealed side when the pending side sent one more: how far
    /// behind the sealed side got, in blocks mostly.
    pub sealed_backlog_max: u64,
    /// `(block, 0)` frames the stream saw again: `StreamStats::first_copies`. Left for the caller.
    pub first_copies: u64,
    /// Of those, the ones that differed from the copy they repeat. Left for the caller.
    pub first_copies_differing: u64,
}

impl RunReport {
    /// Whether the run proved what it is for: nothing made the sealed state untrustworthy, pending equal
    /// to sealed at the end, and catch-up finished, so that blocks were sealed from shreds, still were
    /// at the end, and were for at least half of the blocks after catch-up. A run stopped while still
    /// catching up applied receipts only.
    pub const fn ok(&self) -> bool {
        let Some(catch_up) = self.catch_up_blocks else {
            return false;
        };
        self.stopped_on.is_none()
            && self.reducer_errors == 0
            && self.undecodable == 0
            && self.unconfirmed_grids == 0
            && self.unsealed.is_none()
            && self.states_equal
            && match &self.monitor {
                Some(monitor) => monitor.healthy(),
                None => true,
            }
            && self.receipts_since_shreds < STREAM_LOST_AFTER
            && self.receipts_after_catch_up * 2 <= self.blocks.saturating_sub(catch_up)
    }

    /// The process exit code: 0 when [`Self::ok`]; 2 when the run ended itself and wrote no state; 3
    /// when the drain did not finish, so the state written is of the last sealed block and pending held
    /// more; 1 otherwise.
    pub const fn exit_code(&self) -> u8 {
        if self.stopped_on.is_some() {
            2
        } else if self.unsealed.is_some() {
            3
        } else if self.ok() {
            0
        } else {
            1
        }
    }

    /// Takes what the follow loop counted. Its count of blocks is not taken: after a stop cause it holds
    /// blocks the sealed side never applied, and this report counts the sealed side's.
    pub(crate) fn take_followed(&mut self, followed: FollowReport) {
        self.stats = followed.stats;
        self.stream_gaps = followed.stream_gaps;
        self.late_shreds = followed.late_shreds;
        self.fetch_timeouts = followed.fetch_timeouts;
        self.fetch_errors = followed.fetch_errors;
        self.stalled_seconds_max = followed.stalled_seconds_max;
        self.stream_silent_seconds_max = followed.stream_silent_seconds_max;
        self.stream_closed = followed.stream_closed;
        self.receipts_since_shreds = followed.receipts_since_shreds;
        self.receipts_after_catch_up = followed.receipts_after_catch_up;
        self.shreds_after_rollback = followed.shreds_after_rollback;
        self.unsealed = followed.unsealed;
        self.latency = followed.latency;
    }
}

/// Attempts of the `getBookConfig` call before a grid counts as unconfirmed.
pub(crate) const GRID_ATTEMPTS: u32 = 5;

/// The most the confirmation of one grid holds its caller, all attempts together: in a run, the sealed
/// blocks queue up behind it.
pub(crate) const GRID_TOTAL: Duration = Duration::from_secs(10);

/// A confirmation that took longer than this is logged.
const GRID_SLOW: Duration = Duration::from_secs(1);

/// Confirms that the order book stores `grid` for `market` at the block with hash `block`: an
/// `OpenMarket` event carries the grid of one argument and the contract stores another's (R§5.3).
pub(crate) async fn confirm_grid(
    books: &impl BookConfigs,
    market: u16,
    grid: (u64, u64),
    block: B256,
) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    let deadline = started + GRID_TOTAL;
    let mut delay = Duration::from_millis(200);
    let mut last = String::new();
    let mut outcome = None;
    for attempt in 0..GRID_ATTEMPTS {
        if attempt != 0 {
            tokio::time::sleep(
                delay.min(deadline.saturating_duration_since(tokio::time::Instant::now())),
            )
            .await;
            delay *= 2;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        // In a run the sealed side waits for this, and the pending side only through a full queue or a
        // rollback: a call that is never answered must not hold them for ever.
        // One attempt never takes the whole budget: a call that hangs is asked again.
        let limit = FETCH_TIMEOUT.min(GRID_TOTAL / 3).min(left);
        let answer = tokio::time::timeout(limit, books.book_config(market, block))
            .await
            .unwrap_or_else(|_| Err(eyre::eyre!("no answer within {limit:?}")));
        match answer {
            Ok(stored) if stored == grid => {
                outcome = Some(Ok(()));
                break;
            }
            Ok(stored) => {
                outcome = Some(Err(format!(
                    "market {market} was opened on the grid {grid:?} (step size, step price), the order \
                     book stores {stored:?}"
                )));
                break;
            }
            Err(error) => last = format!("{error:#}"),
        }
    }
    let held = started.elapsed();
    if held > GRID_SLOW {
        warn!(
            market,
            ?held,
            "confirming a market's grid held the sealed side"
        );
    }
    outcome.unwrap_or_else(|| {
        Err(format!(
            "the order book's grid of market {market} could not be read: {last}"
        ))
    })
}

/// The checks before the start: the snapshot is of the endpoint's chain, the sealed queue can hold a block,
/// and the endpoint's hash of the snapshot's block is the snapshot's. Returns the first block to follow.
async fn check_start(
    options: &RunOptions,
    header: &Header,
    sealed: &mut impl BlockSource,
) -> eyre::Result<u64> {
    ensure!(
        header.chain_id == options.chain_id,
        "the snapshot is of chain {}, the endpoint serves chain {}",
        header.chain_id,
        options.chain_id
    );
    ensure!(
        options.sealed_queue > 0,
        "the sealed queue must hold a block"
    );
    let at_snapshot = block_in_time(sealed, header.block)
        .await
        .wrap_err_with(|| format!("fetching the snapshot's block {}", header.block))?;
    ensure!(
        at_snapshot.hash == header.block_hash,
        "the snapshot is of block {} with hash {}, the endpoint has {} there",
        header.block,
        header.block_hash,
        at_snapshot.hash
    );
    let start = header.block + 1;
    info!(
        snapshot_block = header.block,
        start, "running from the snapshot"
    );
    Ok(start)
}

/// Follows the chain from `start` until `stop` resolves and the blocks pending
/// holds have sealed (see [`drive`]), then writes the sealed state as a snapshot at its last block, with
/// that block's hash and timestamp, and the sealed side's errors and inexact reports.
///
/// Before anything is applied the snapshot is checked against the endpoint: same chain, and the
/// endpoint's hash of the snapshot's block is the snapshot's. A run that ends itself (see [`OnError`])
/// writes the reports and no snapshot. While it runs, the sealed state is also written every
/// `options.snapshot_every` sealed blocks, to the same path, so that a process that dies leaves a
/// recent one. If the drain does not finish (see [`drive`]), the sealed state is written where it stands.
///
/// With `paths.log`, a history snapshot of the sealed state is also written every `options.history_every`
/// sealed blocks, on a blocking task, and a stop the run ends itself with is recorded in the log
/// directory's coverage so that state is not claimed through it.
///
/// With `log`, every sealed block is handed to the event log writer; the sealed side never waits for it.
/// The writer is finished, and its counters reported, after the last block and before the final snapshot.
///
/// The run is two halves joined by a channel of `options.sealed_queue` messages: the pending side follows
/// the chain and applies shreds to the pending state, the sealed side applies the sealed blocks it is sent
/// and does all of the above that a sealed block asks for. The sealed side is a future on this task; the
/// pending side is one beside it, or with `options.pending_thread` runs on a thread of its own (see
/// `pending::on_thread`) and `stop` and `hurry` are sent to it there. The sealed fetch runs on this runtime.
///
/// [`drive`]: crate::drive::drive
// Nine because the start and the log join what a run needs; a struct for them would only move the same fields.
#[allow(clippy::too_many_arguments)]
pub async fn run<B: BlockSource + Send + 'static>(
    paths: &RunPaths,
    options: &RunOptions,
    start: Start,
    shreds: mpsc::Receiver<StreamItem>,
    mut sealed: B,
    books: &impl BookConfigs,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    log: Option<LogHandle>,
) -> eyre::Result<RunReport> {
    let Start {
        header,
        state,
        from: _,
        replayed: _,
    } = start;
    let start = check_start(options, &header, &mut sealed).await?;
    let sealed_state = Reducer::new(state);
    let mut pending_state = sealed_state.clone();
    let monitor = options
        .monitor
        .as_ref()
        .map(|monitor| Monitor::start(monitor, &mut pending_state.state))
        .transpose()?;
    let (to, from) = mpsc::channel(options.sealed_queue);
    let progress = Arc::new(Progress::new(header.block));
    // What a shred's words cannot say, the state remembers: the gaps a mark made it forget.
    pending_state
        .state
        .report_forgotten(options.exact.is_some());
    let pending = PendingSide {
        exact: load_exact(options, pending_state.state.contracts())?,
        reducer: pending_state,
        monitor,
        to,
        progress: Arc::clone(&progress),
    };
    let log_ref = log.as_ref();
    let side = SealedSide::new(
        load_exact(options, sealed_state.state.contracts())?,
        sealed_state,
        paths,
        options,
        books,
        log_ref,
        header,
        Arc::clone(&progress),
    );
    let fetch_on = tokio::runtime::Handle::current();
    let (pending, sealed_end) = if options.pending_thread {
        let (stop_to, stop_from) = oneshot::channel();
        let (hurry_to, hurry_from) = oneshot::channel();
        let thread = on_thread(
            pending,
            start,
            shreds,
            sealed,
            options.poll,
            fetch_on,
            stop_from,
            hurry_from,
        );
        // The senders are kept until the pending side has ended: one dropped unsent is no signal there.
        let pending = async {
            tokio::select! {
                ended = thread => ended,
                never = forward(stop, stop_to) => match never {},
                never = forward(hurry, hurry_to) => match never {},
            }
        };
        tokio::join!(pending, guarded(side.run(from)))
    } else {
        let pending = pending.run(start, shreds, sealed, options.poll, &fetch_on, stop, hurry);
        tokio::join!(pending, guarded(side.run(from)))
    };
    // The handle is this function's, so that a panic of the sealed side leaves it to finish.
    // The last block is in the queue: wait for the writer to take what it holds, also when the run failed:
    // the blocks pushed are the log's, and a process that ends on the error would drop them from the queue.
    // Off the runtime: it syncs.
    let log = finish_log(log).await?;
    let SealedEnd {
        reducer: sealed,
        end,
        mut report,
        stop_error,
    } = sealed_end?;
    report.log = log;
    let pending = pending?;
    if let Some(error) = stop_error {
        return Err(error);
    }

    report.end_block = end.0;
    report.take_followed(pending.followed);
    report.pending_errors = pending.pending_errors;
    if let Some(exact) = &pending.exact {
        report.exact_patched = exact.patched;
        report.exact_unpatched = exact.unpatched;
        report.exact_from_prior = exact.from_prior;
    }
    report.monitor = pending.monitor;
    report.sealed_backlog_max = pending.sealed_backlog_max;
    report.reducer_errors = sealed.errors;
    report.inexact.clone_from(&sealed.inexact_counts);
    report.states_equal = pending.reducer.state == sealed.state;
    // After a stop cause no snapshot is written, and blocks unsealed are no news: the cause is the news.
    if let (Some((first, last)), None) = (report.unsealed, &report.stopped_on) {
        error!(
            first,
            last,
            sealed = end.0,
            "the drain ended with blocks unsealed: the snapshot is of the last sealed block"
        );
    }

    write_outputs(paths, options, &report, &sealed, end, &progress)?;
    Ok(report)
}

/// The layout files of the run, read, when it has them.
fn load_exact(
    options: &RunOptions,
    contracts: risex_state::state::Contracts,
) -> eyre::Result<Option<Exact>> {
    options
        .exact
        .as_ref()
        .map(|files| Exact::load(&files.roots, &files.layout, contracts))
        .transpose()
}

/// What the sealed side ended with, or the error a panic in it is: the pending side and the log writer are
/// then ended and finished like on any error, and the panic does not unwind through the run.
async fn guarded(sealed: impl Future<Output = SealedEnd>) -> eyre::Result<SealedEnd> {
    futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(sealed))
        .await
        .map_err(|_| eyre::eyre!("the sealed side panicked"))
}

/// Finishes the event log writer, off the runtime since it syncs, and returns its counters.
async fn finish_log(log: Option<LogHandle>) -> eyre::Result<Option<LogStats>> {
    let Some(log) = log else { return Ok(None) };
    tokio::task::spawn_blocking(move || log.finish())
        .await
        .map(Some)
        .wrap_err("the event log writer")
}

/// Writes the error and inexact rows, and the sealed state as the run's snapshot unless the run ended on a
/// cause or went on past one. `end` is the block, hash and timestamp the state is as of.
fn write_outputs(
    paths: &RunPaths,
    options: &RunOptions,
    report: &RunReport,
    sealed: &Reducer,
    end: (u64, B256, u64),
    progress: &Progress,
) -> eyre::Result<()> {
    std::fs::create_dir_all(&paths.out)
        .wrap_err_with(|| format!("creating {}", paths.out.display()))?;
    write_jsonl(&paths.out.join("errors.jsonl"), &sealed.error_rows)?;
    write_jsonl(&paths.out.join("inexact.jsonl"), &sealed.inexact)?;
    // A state that ended the run is not one to start from: the last good snapshot stays. The chain is the
    // snapshot's, checked at the start.
    if report.stopped_on.is_none() && progress.condemned().is_none() {
        risex_store::write(
            &paths.out_snapshot,
            options.chain_id,
            end.0,
            end.1,
            end.2,
            &sealed.state,
        )?;
    }
    Ok(())
}
