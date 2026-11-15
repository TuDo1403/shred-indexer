//! Runs the reducer live: a snapshot is loaded into a [`Follower`], the blocks since the snapshot are
//! caught up from their receipts, and from the live tip on shreds feed the pending state.
//!
//! A state that can no longer be trusted is not followed further and not saved: by default the run stops
//! on the first reducer error of the sealed side, on a log of a tracked contract that does not decode (how
//! a contract upgrade shows), and on a market opened on a grid the order book does not store. Re-seeding
//! is a fresh bootstrap by whoever supervises the process. [`OnError::Continue`] records and goes on,
//! for a verification run that has to see everything that goes wrong.

use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    ops::ControlFlow,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use alloy::primitives::B256;
use eyre::{WrapErr, ensure};
use risex_log::{LogHandle, LogStats};
use risex_order::{Apply, Follower, Ordered, Stats};
use risex_source::{Block, BlockSource, SourceError, TxLogs, shred::StreamItem};
use risex_state::state::State;
use serde::{Deserialize, Serialize};
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::{debug, error, info, warn};

use risex_config::Emitters;

use crate::{
    follow::{FETCH_TIMEOUT, LatencyReport, STREAM_LOST_AFTER, block_in_time, drive},
    latency::{Histogram, Summary},
    start::Start,
};

/// One reducer error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorRow {
    /// Block of the transaction.
    pub block: u64,
    /// Position of the transaction in its block.
    pub tx_index: u32,
    /// The transaction.
    pub tx: B256,
    /// The error.
    pub error: String,
}

/// One position the reducer reported as not exact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InexactRow {
    /// Block of the transaction.
    pub block: u64,
    /// The transaction.
    pub tx: B256,
    /// Market of the position.
    pub market: u16,
    /// Owner of the position.
    pub user: u32,
    /// The `Inexact` variant, by name.
    pub reason: String,
}

/// How many of the most recent error rows, and of the inexact rows, a [`Reducer`] keeps. The counts go
/// on: a process that runs for weeks must not grow with what it reports.
pub const ROWS_KEPT: usize = 1_000;

/// Appends `row`, dropping the oldest once [`ROWS_KEPT`] are held.
fn push_capped<T>(rows: &mut VecDeque<T>, row: T) {
    if rows.len() == ROWS_KEPT {
        rows.pop_front();
    }
    rows.push_back(row);
}

/// The reducer state as a followed state. Errors and inexact reports are counted and the most recent
/// are kept with their block and transaction. They are copied with the state: a rollback also takes
/// back what pending reported.
#[derive(Debug, Clone)]
pub struct Reducer {
    /// The reducer state.
    pub state: State,
    /// Reducer errors so far.
    pub errors: u64,
    /// The last block a transaction with logs was applied in, or that sealed. 0 before the first.
    pub last_block: u64,
    /// The most recent errors, at most [`ROWS_KEPT`].
    pub error_rows: VecDeque<ErrorRow>,
    /// The most recent positions reported as not exact, at most [`ROWS_KEPT`].
    pub inexact: VecDeque<InexactRow>,
    /// Positions reported as not exact so far, by reason.
    pub inexact_counts: BTreeMap<String, u64>,
    /// Markets an `OpenMarket` event created, as `(market, transaction index, transaction)`, in order.
    /// One per listing, so never trimmed.
    pub opened: Vec<(u16, u32, B256)>,
}

impl Reducer {
    /// A reducer that continues from `state`.
    pub const fn new(state: State) -> Self {
        Self {
            state,
            errors: 0,
            last_block: 0,
            error_rows: VecDeque::new(),
            inexact: VecDeque::new(),
            inexact_counts: BTreeMap::new(),
            opened: Vec::new(),
        }
    }
}

impl Apply for Reducer {
    fn begin_block(&mut self, block: u64, timestamp: u64) {
        // Pending may already be in a later block: its time is that block's.
        if block > self.last_block {
            self.state.begin_block(timestamp);
            self.last_block = block;
        }
    }

    fn apply(&mut self, block: u64, timestamp: u64, tx: &TxLogs) {
        // A transaction without logs changes nothing, and the sealed side may see one that pending never
        // did: shreds need not carry it.
        if tx.logs.is_empty() {
            return;
        }
        if block != self.last_block {
            self.state.begin_block(timestamp);
            self.last_block = block;
        }
        for error in self.state.apply_tx(&tx.logs) {
            self.errors += 1;
            let row = ErrorRow {
                block,
                tx_index: tx.tx_index,
                tx: tx.tx_hash,
                error: error.to_string(),
            };
            push_capped(&mut self.error_rows, row);
        }
        let opened = self.state.opened_markets();
        self.opened
            .extend(opened.into_iter().map(|m| (m, tx.tx_index, tx.tx_hash)));
        for (market, user, why) in self.state.take_inexact() {
            let reason = format!("{why:?}");
            *self.inexact_counts.entry(reason.clone()).or_default() += 1;
            let row = InexactRow {
                block,
                tx: tx.tx_hash,
                market,
                user,
                reason,
            };
            push_capped(&mut self.inexact, row);
        }
    }
}

/// A block source that fetches up to `depth` consecutive blocks at once while its caller is behind the
/// chain, and hands them out in order.
///
/// A run starts from a snapshot that is thousands of blocks old, and one block takes most of a second to
/// fetch: one at a time, catch-up would barely outrun the chain. A block the inner source does not have
/// yet means the caller reached the tip; from then on blocks are fetched one at a time, so that polling
/// for the next block costs one request. When the chain is seen to be [`BEHIND`] blocks ahead again (the
/// endpoint stalled, say) the full depth returns: one at a time would never close the distance.
#[derive(Debug)]
pub struct Ahead<B> {
    source: B,
    /// Fetches at once while behind.
    full_depth: usize,
    /// Fetches at once now: `full_depth`, or 1 at the tip.
    depth: usize,
    /// The newest block the caller has seen the chain produce. 0 until it says.
    tip: u64,
    /// Fetches in flight, for consecutive blocks.
    inflight: VecDeque<(u64, JoinHandle<Result<Block, SourceError>>)>,
}

impl<B> Ahead<B> {
    /// Fetches up to `depth` blocks of `source` at once.
    pub const fn new(source: B, depth: usize) -> Self {
        Self {
            source,
            full_depth: depth,
            depth,
            tip: 0,
            inflight: VecDeque::new(),
        }
    }

    fn cancel(&mut self) {
        for (_, task) in self.inflight.drain(..) {
            task.abort();
        }
    }
}

/// How far the chain must be ahead of the block asked for before [`Ahead`] counts as behind.
const BEHIND: u64 = 8;

impl<B: BlockSource + Clone + Send + 'static> BlockSource for Ahead<B> {
    fn chain_tip(&mut self, newest: u64) {
        self.tip = newest;
    }

    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        // Only a caller that asks for consecutive blocks is served from the fetches in flight.
        if self.inflight.front().is_some_and(|(n, _)| *n != number) {
            self.cancel();
        }
        let mut next = self.inflight.back().map_or(number, |(n, _)| n + 1);
        while self.inflight.len() < self.depth.max(1) {
            let mut source = self.source.clone();
            // Bounded here too: a fetch whose handle is dropped must not wait for ever.
            let task = tokio::spawn(async move { block_in_time(&mut source, next).await });
            self.inflight.push_back((next, task));
            next += 1;
        }
        let Some((_, task)) = self.inflight.pop_front() else {
            unreachable!("at least one fetch was started")
        };
        let result = task
            .await
            .unwrap_or_else(|e| Err(SourceError::Transport(e.to_string())));
        match &result {
            // The source has blocks and the chain is far ahead: read ahead again.
            Ok(_) if self.tip >= number + BEHIND => self.depth = self.full_depth,
            Ok(_) => {}
            Err(error) => {
                // The later blocks would be handed out after a block that was not: fetch them again.
                self.cancel();
                // Also when the chain is known to be ahead: a source that lags it and says so is asked
                // for one block per poll, not for sixteen it cannot have.
                if matches!(error, SourceError::NotYetAvailable(_)) {
                    self.depth = 1;
                }
            }
        }
        result
    }
}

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
    /// The orderer's counters.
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
    /// Logs of tracked contracts, in sealed blocks, that did not decode.
    pub undecodable: u64,
    /// Markets opened during the run whose grid the order book did not confirm.
    pub unconfirmed_grids: u64,
    /// Why the run ended itself. `None` when it ran until it was told to stop.
    pub stopped_on: Option<Stopped>,
    /// Positions the sealed side reported as not exact, by reason.
    pub inexact: BTreeMap<String, u64>,
    /// Whether the pending state equalled the sealed state at the end, when everything pending held had
    /// sealed.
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
    /// The copy of the sealed state handed to a periodic snapshot write, microseconds.
    pub snapshot_copy: Summary,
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
}

fn write_jsonl<T: Serialize>(path: &std::path::Path, rows: &VecDeque<T>) -> eyre::Result<()> {
    let mut text = String::new();
    for row in rows {
        text.push_str(&serde_json::to_string(row)?);
        text.push('\n');
    }
    std::fs::write(path, text).wrap_err_with(|| format!("writing {}", path.display()))
}

/// Writes the sealed state as of `block` on a blocking thread and logs the outcome when the write ends.
/// Whether it was written.
fn write_snapshot(
    path: PathBuf,
    chain_id: u64,
    (block, hash, timestamp): (u64, B256, u64),
    state: State,
) -> JoinHandle<bool> {
    tokio::spawn(async move {
        let write = tokio::task::spawn_blocking(move || {
            risex_store::write(&path, chain_id, block, hash, timestamp, &state).map(|_| ())
        });
        match write.await {
            Ok(Ok(())) => {
                info!(block, "snapshot written");
                true
            }
            Ok(Err(error)) => {
                error!(block, %error, "snapshot write failed");
                false
            }
            Err(error) => {
                error!(block, %error, "snapshot write failed");
                false
            }
        }
    })
}

/// Writes the sealed state as the history snapshot of `block` in the event log directory `dir`, on a
/// blocking thread, and logs the outcome. Whether it was written.
fn write_history_snapshot(
    dir: PathBuf,
    chain_id: u64,
    point: (u64, B256, u64),
    state: State,
) -> JoinHandle<bool> {
    tokio::spawn(async move {
        let block = point.0;
        let write = tokio::task::spawn_blocking(move || {
            risex_history::write_snapshot(&dir, chain_id, point, &state)
        });
        match write.await {
            Ok(Ok(_)) => {
                info!(block, "history snapshot written");
                true
            }
            Ok(Err(error)) => {
                error!(block, %error, "history snapshot write failed");
                false
            }
            Err(error) => {
                error!(block, %error, "history snapshot write failed");
                false
            }
        }
    })
}

/// Takes the result of a finished snapshot write into the report. A failed write does not end the run:
/// the snapshot before it stays, and the next interval tries again.
async fn reap(task: JoinHandle<bool>, report: &mut RunReport) {
    if task.await.unwrap_or(false) {
        report.snapshots_written += 1;
    } else {
        report.snapshot_failures += 1;
    }
}

/// Attempts of the `getBookConfig` call before a grid counts as unconfirmed.
const GRID_ATTEMPTS: u32 = 5;

/// Confirms that the order book stores `grid` for `market` at the block with hash `block`: an
/// `OpenMarket` event carries the grid of one argument and the contract stores another's (R§5.3).
pub(crate) async fn confirm_grid(
    books: &impl BookConfigs,
    market: u16,
    grid: (u64, u64),
    block: B256,
) -> Result<(), String> {
    let mut delay = Duration::from_millis(200);
    let mut last = String::new();
    for attempt in 0..GRID_ATTEMPTS {
        if attempt != 0 {
            tokio::time::sleep(delay).await;
            delay *= 2;
        }
        // The follow loop waits for this: a call that is never answered must not hold it for ever.
        let answer = tokio::time::timeout(FETCH_TIMEOUT, books.book_config(market, block))
            .await
            .unwrap_or_else(|_| Err(eyre::eyre!("no answer within {FETCH_TIMEOUT:?}")));
        match answer {
            Ok(stored) if stored == grid => return Ok(()),
            Ok(stored) => {
                return Err(format!(
                    "market {market} was opened on the grid {grid:?} (step size, step price), the order \
                     book stores {stored:?}"
                ));
            }
            Err(error) => last = format!("{error:#}"),
        }
    }
    Err(format!(
        "the order book's grid of market {market} could not be read: {last}"
    ))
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
/// With `log`, every sealed block is handed to the event log writer; the loop never waits for it. The
/// writer is finished, and its counters reported, after the last block and before the final snapshot.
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
    ensure!(
        header.chain_id == options.chain_id,
        "the snapshot is of chain {}, the endpoint serves chain {}",
        header.chain_id,
        options.chain_id
    );
    let at_snapshot = block_in_time(&mut sealed, header.block)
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
    let mut follower = Follower::new(Reducer::new(state));
    let mut end = (header.block, header.block_hash, header.timestamp);
    let started = Instant::now();
    let mut report = RunReport {
        start_block: start,
        ..RunReport::default()
    };
    // Markets of `Reducer::opened` already confirmed.
    let mut confirmed = 0;
    // Set when a cause was seen and recorded in the log directory: no history snapshot is written after it.
    let mut history_stopped = false;
    // Why the stop could not be recorded: the run ends, since history would claim state through the cause.
    let mut stop_error: Option<eyre::Report> = None;
    // History snapshot writes in flight: they are one an hour, and each has its own temporary file.
    let mut history_writing: Vec<JoinHandle<bool>> = Vec::new();
    // The snapshot write in flight, and the sealed blocks since the last one started.
    let mut writing: Option<JoinHandle<bool>> = None;
    let mut since_snapshot = 0;
    let mut snapshot_copy = Histogram::default();
    let on_item = async |item: &Ordered| {
        let reported = follower.sealed().errors;
        let pending_errors = follower.pending().errors;
        follower.on(item);
        let (block, from_shreds) = match item {
            Ordered::Tx { block, tx, .. } => {
                // Pending applies what a rollback may take back: only the sealed side's errors are the
                // run's.
                let failed = follower.pending().errors.saturating_sub(pending_errors);
                if failed != 0 {
                    report.pending_errors += failed;
                    debug!(block, tx = %tx.tx_hash, "reducer error on the pending state");
                }
                return ControlFlow::Continue(());
            }
            Ordered::Rollback { .. } => return ControlFlow::Continue(()),
            Ordered::Seal { block, from_shreds } => (block, *from_shreds),
        };
        // First, so that nothing below can keep a sealed block out of the log; a refusal is a gap the
        // writer and the backfill account for, and costs the loop one clone and one failed send.
        if let Some(log) = &log {
            log.push(Arc::clone(block));
        }
        end = (block.number, block.hash, block.timestamp);

        // Everything in this block that makes the sealed state untrustworthy.
        let mut causes = Vec::new();
        for tx in &block.txs {
            for log in &tx.logs {
                let Some(name) = options.tracked.name(&log.address) else {
                    continue;
                };
                if let Err(error) = risex_abi::decode(log) {
                    report.undecodable += 1;
                    causes.push(Stopped {
                        block: block.number,
                        tx_index: tx.tx_index,
                        tx_hash: tx.tx_hash,
                        cause: format!(
                            "a log of {name} ({}) does not decode: {error}",
                            log.address
                        ),
                    });
                }
            }
        }
        let sealed = follower.sealed();
        // The rows of this block's errors are the newest ones.
        let new = ((sealed.errors - reported) as usize).min(sealed.error_rows.len());
        let new = sealed.error_rows.iter().skip(sealed.error_rows.len() - new);
        causes.extend(new.map(|row| Stopped {
            block: row.block,
            tx_index: row.tx_index,
            tx_hash: row.tx,
            cause: row.error.clone(),
        }));
        for &(market, tx_index, tx_hash) in &sealed.opened[confirmed..] {
            let Some(grid) = sealed.state.market(market) else {
                continue;
            };
            let grid = (grid.step_size, grid.step_price);
            match confirm_grid(books, market, grid, block.hash).await {
                Ok(()) => info!(
                    market,
                    ?grid,
                    block = block.number,
                    "new market, grid confirmed"
                ),
                Err(cause) => {
                    report.unconfirmed_grids += 1;
                    causes.push(Stopped {
                        block: block.number,
                        tx_index,
                        tx_hash,
                        cause,
                    });
                }
            }
        }
        confirmed = sealed.opened.len();

        // Durable before anything else can fail, and whatever `on_error` says: a replay of the log cannot see
        // an unconfirmed grid or a log that does not decode, so state in history must end before the cause.
        if let (Some(log_dir), Some(first), false) = (
            &paths.log,
            causes.iter().min_by_key(|c| c.tx_index),
            history_stopped,
        ) {
            history_stopped = true;
            if let Err(error) = risex_history::record_stop(log_dir, first.block, &first.cause) {
                error!(block = first.block, %error, "the stop could not be recorded: ending the run");
                stop_error = Some(
                    eyre::Report::new(error)
                        .wrap_err("recording the stop in the event log directory"),
                );
                return ControlFlow::Break(());
            }
        }

        let stop = options.on_error == OnError::Stop;
        for cause in &causes {
            let Stopped {
                block,
                tx_index,
                tx_hash,
                cause,
            } = cause;
            if stop {
                error!(block, tx_index, tx = %tx_hash, cause, "the sealed state cannot be trusted: stopping");
            } else {
                warn!(block, tx_index, tx = %tx_hash, cause, "the sealed state cannot be trusted");
            }
        }
        if let Some(first) = causes
            .into_iter()
            .min_by_key(|c| c.tx_index)
            .filter(|_| stop)
        {
            report.stopped_on = Some(first);
            return ControlFlow::Break(());
        }

        if from_shreds && report.catch_up_blocks.is_none() {
            let blocks = block.number - start;
            let seconds = started.elapsed().as_secs();
            info!(
                blocks,
                seconds,
                tip = block.number,
                "caught up: shreds seal blocks from here"
            );
            report.catch_up_blocks = Some(blocks);
            report.catch_up_seconds = Some(seconds);
        }

        if let Some(log_dir) = &paths.log
            && options.history_every != 0
            && !history_stopped
            && block.number.is_multiple_of(options.history_every)
        {
            // The copy is the loop's only cost of history, once per interval.
            history_writing.push(write_history_snapshot(
                log_dir.clone(),
                header.chain_id,
                (block.number, block.hash, block.timestamp),
                follower.sealed().state.clone(),
            ));
        }

        since_snapshot += 1;
        if options.snapshot_every != 0 && since_snapshot >= options.snapshot_every {
            // One write at a time: they share the temporary file. A write still running is not waited
            // for, the next block tries again.
            if writing.as_ref().is_some_and(|task| !task.is_finished()) {
                return ControlFlow::Continue(());
            }
            if let Some(write) = writing.take() {
                reap(write, &mut report).await;
            }
            since_snapshot = 0;
            // The copy is the price of not holding the reducer while the file is written.
            let began = Instant::now();
            let copy = follower.sealed().state.clone();
            snapshot_copy.record(began.elapsed());
            writing = Some(write_snapshot(
                paths.out_snapshot.clone(),
                header.chain_id,
                (block.number, block.hash, block.timestamp),
                copy,
            ));
        }
        ControlFlow::Continue(())
    };
    let followed = drive(start, shreds, sealed, options.poll, stop, hurry, on_item).await?;
    // The last block is in the queue: wait for the writer to take what it holds. Off the runtime: it syncs.
    if let Some(log) = log {
        report.log = Some(
            tokio::task::spawn_blocking(move || log.finish())
                .await
                .wrap_err("the event log writer")?,
        );
    }
    // Before the last write: the two would share the temporary file.
    if let Some(write) = writing {
        reap(write, &mut report).await;
    }
    for write in history_writing {
        if write.await.unwrap_or(false) {
            report.history_snapshots_written += 1;
        } else {
            report.history_snapshot_failures += 1;
        }
    }
    if let Some(error) = stop_error {
        return Err(error);
    }

    let sealed = follower.sealed();
    report.end_block = end.0;
    report.blocks = followed.blocks;
    report.stats = followed.stats;
    report.stream_gaps = followed.stream_gaps;
    report.late_shreds = followed.late_shreds;
    report.fetch_timeouts = followed.fetch_timeouts;
    report.fetch_errors = followed.fetch_errors;
    report.stalled_seconds_max = followed.stalled_seconds_max;
    report.stream_silent_seconds_max = followed.stream_silent_seconds_max;
    report.stream_closed = followed.stream_closed;
    report.receipts_since_shreds = followed.receipts_since_shreds;
    report.receipts_after_catch_up = followed.receipts_after_catch_up;
    report.shreds_after_rollback = followed.shreds_after_rollback;
    report.unsealed = followed.unsealed;
    report.latency = followed.latency;
    report.snapshot_copy = snapshot_copy.summary();
    report.reducer_errors = sealed.errors;
    report.inexact.clone_from(&sealed.inexact_counts);
    report.states_equal = follower.pending().state == sealed.state;
    if let Some((first, last)) = report.unsealed {
        error!(
            first,
            last,
            sealed = end.0,
            "the drain ended with blocks unsealed: the snapshot is of the last sealed block"
        );
    }

    std::fs::create_dir_all(&paths.out)
        .wrap_err_with(|| format!("creating {}", paths.out.display()))?;
    write_jsonl(&paths.out.join("errors.jsonl"), &sealed.error_rows)?;
    write_jsonl(&paths.out.join("inexact.jsonl"), &sealed.inexact)?;
    // A state that ended the run is not one to start from: the last good snapshot stays.
    if report.stopped_on.is_none() {
        risex_store::write(
            &paths.out_snapshot,
            header.chain_id,
            end.0,
            end.1,
            end.2,
            &sealed.state,
        )?;
    }
    Ok(report)
}
