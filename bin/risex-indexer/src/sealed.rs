//! The sealed side of a run: owns the sealed state and applies every sealed block the pending side sends,
//! in chain order, then does what the block asks for: the event log, the causes that make the state
//! untrustworthy, the stop, the grid check of a new market, the history snapshot and the periodic
//! snapshot. A rollback asks it for a copy of its state through the same channel, so the copy is of exactly
//! the blocks sent before the request.

use std::{
    ops::ControlFlow,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use alloy::primitives::B256;
use risex_log::LogHandle;
use risex_order::Apply;
use risex_source::Block;
use risex_state::state::State;
use risex_store::Header;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tracing::{error, info, warn};

use crate::{
    exact::Exact,
    grid::confirm_grid,
    latency::Histogram,
    options::{BookConfigs, OnError, RunOptions, RunPaths, RunReport, Stopped},
    reducer::Reducer,
    storage::read_words,
};

/// How many blocks pass without a storage read after one failed: a minute of blocks at one a second.
const READ_PAUSE_BLOCKS: u64 = 60;

/// What the pending side sends the sealed side.
pub(crate) enum ToSealed {
    /// The next sealed block, in chain order.
    Block {
        /// The block, shared with the orderer's output: never copied.
        block: Arc<Block>,
        /// Whether pending already held exactly this block.
        from_shreds: bool,
    },
    /// Answer with a copy of the sealed side after every block sent before this. `old` is the pending state the
    /// rollback rejects: it is freed here once the answer is sent, not on the pending thread, and its reporting
    /// setting is the copy's.
    Copy {
        old: Box<Reducer>,
        answer: oneshot::Sender<Reducer>,
    },
}

/// What the sealed side tells the pending side beyond the channel: how far its checks have come. The
/// pending side runs ahead, so a seal it sees may be of a block the sealed side has not looked at yet.
#[derive(Debug)]
pub(crate) struct Progress {
    /// The last block whose causes passed: a reducer error, a log that does not decode, a grid the order
    /// book did not confirm. Starts at the snapshot's block.
    cleared: AtomicU64,
    /// Where the sealed side ended the run on a cause, or could not record one.
    stopped: Mutex<Option<(u64, u32)>>,
    /// The first cause the run went on past (`OnError::Continue`): from there `cleared` stands still and
    /// nothing is saved, since the state is not one to start from.
    condemned: Mutex<Option<(u64, u32)>>,
}

impl Progress {
    pub(crate) const fn new(snapshot_block: u64) -> Self {
        Self {
            cleared: AtomicU64::new(snapshot_block),
            stopped: Mutex::new(None),
            condemned: Mutex::new(None),
        }
    }

    /// The last block whose causes passed.
    pub(crate) fn cleared(&self) -> u64 {
        self.cleared.load(Ordering::Acquire)
    }

    /// The block and transaction of the cause the sealed side ended the run on, if it did.
    pub(crate) fn stopped(&self) -> Option<(u64, u32)> {
        *self
            .stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The block and transaction of the first cause the run went on past, if there was one.
    pub(crate) fn condemned(&self) -> Option<(u64, u32)> {
        *self
            .condemned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn condemn(&self, block: u64, tx_index: u32) {
        *self
            .condemned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((block, tx_index));
    }

    pub(crate) fn stop_at(&self, block: u64, tx_index: u32) {
        *self
            .stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((block, tx_index));
    }
}

/// The sealed side, from the snapshot the run started at to the end of the run.
pub(crate) struct SealedSide<'a, G> {
    /// The sealed state.
    reducer: Reducer,
    /// Settles the marks of a block from the node's storage, when the run has the layout files.
    exact: Option<Exact>,
    /// No storage is read for a block before this one: a read just failed after its retries, and asking again
    /// for every block with a mark would hold the sealed side for seconds each, until the node answers.
    reads_paused_until: u64,
    paths: &'a RunPaths,
    options: &'a RunOptions,
    books: &'a G,
    /// The event log writer, handed every sealed block.
    log: Option<&'a LogHandle>,
    /// The snapshot the run started from: its chain, and the block before the first one applied.
    header: Header,
    /// Shared with the pending side.
    progress: Arc<Progress>,
    /// What this side saw.
    report: RunReport,
    /// Block, hash and timestamp of the last block applied.
    end: (u64, B256, u64),
    /// When the run started: the catch-up line says how long catching up took.
    started: Instant,
    /// Markets of `Reducer::opened` already confirmed.
    confirmed: usize,
    /// Set when a cause was seen and recorded in the log directory: no history snapshot is written after it.
    history_stopped: bool,
    /// A cause was counted against the state and the run went on: see [`Progress::condemned`].
    condemned: bool,
    /// Why the stop could not be recorded: the run ends, since history would claim state through the cause.
    stop_error: Option<eyre::Report>,
    /// History snapshot writes in flight: they are one an hour, and each has its own temporary file.
    history_writing: Vec<JoinHandle<bool>>,
    /// The snapshot write in flight, and the sealed blocks since the last one started.
    writing: Option<JoinHandle<bool>>,
    since_snapshot: u64,
    /// The copies of the sealed state handed to periodic snapshot writes.
    snapshot_copy: Histogram,
}

/// How the sealed side ended.
pub(crate) struct SealedEnd {
    /// The sealed state.
    pub(crate) reducer: Reducer,
    /// Block, hash and timestamp of the last block applied.
    pub(crate) end: (u64, B256, u64),
    pub(crate) report: RunReport,
    /// Why the stop could not be recorded: the run's error.
    pub(crate) stop_error: Option<eyre::Report>,
}

impl<'a, G: BookConfigs> SealedSide<'a, G> {
    /// The sealed side of a run from the snapshot `header` with the state in `reducer`. The run starts now.
    // Eight: the state and its settling, the run's inputs and the log; a struct for them would only move the same fields.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        exact: Option<Exact>,
        reducer: Reducer,
        paths: &'a RunPaths,
        options: &'a RunOptions,
        books: &'a G,
        log: Option<&'a LogHandle>,
        header: Header,
        progress: Arc<Progress>,
    ) -> Self {
        Self {
            progress,
            reducer,
            exact,
            reads_paused_until: 0,
            paths,
            options,
            books,
            log,
            report: RunReport {
                start_block: header.block + 1,
                ..RunReport::default()
            },
            end: (header.block, header.block_hash, header.timestamp),
            header,
            started: Instant::now(),
            confirmed: 0,
            history_stopped: false,
            condemned: false,
            stop_error: None,
            history_writing: Vec::new(),
            writing: None,
            since_snapshot: 0,
            snapshot_copy: Histogram::default(),
        }
    }

    /// Ends when the channel closes (the pending side ended) or when the run ends itself: a stop cause with
    /// `OnError::Stop`, or a stop that could not be recorded. Ending drops `from`, which is how the pending
    /// side learns of it. The report holds what this side counted: the blocks applied, the causes,
    /// the catch-up, the snapshot writes and the time of their copies.
    pub(crate) async fn run(mut self, mut from: mpsc::Receiver<ToSealed>) -> SealedEnd {
        while let Some(message) = from.recv().await {
            match message {
                ToSealed::Block { block, from_shreds } => {
                    if self.on_block(&block, from_shreds).await.is_break() {
                        break;
                    }
                }
                ToSealed::Copy { old, answer } => {
                    // The copy never reports, and pending keeps its own reporting setting. It is sent before
                    // the old state is freed, which is what the pending side waits behind. An answer nobody
                    // waits for any more is dropped.
                    let copy = copy_for_pending(&self.reducer, &old);
                    let _ = answer.send(copy);
                    drop(old);
                }
            }
        }
        // At once, not after the writes below: what the channel still holds is never applied, and the
        // pending side ends at its next item.
        drop(from);
        // Before the last write: the two would share the temporary file.
        if let Some(write) = self.writing.take() {
            reap(write, &mut self.report).await;
        }
        for write in self.history_writing {
            if write.await.unwrap_or(false) {
                self.report.history_snapshots_written += 1;
            } else {
                self.report.history_snapshot_failures += 1;
            }
        }
        self.report.snapshot_copy = self.snapshot_copy.summary();
        if let Some(exact) = &self.exact {
            self.report.sealed_exact_patched = exact.patched;
            self.report.sealed_exact_unpatched = exact.unpatched;
        }
        SealedEnd {
            reducer: self.reducer,
            end: self.end,
            report: self.report,
            stop_error: self.stop_error,
        }
    }

    /// Applies `block`, then hands it to the event log, finds what makes the state untrustworthy, records
    /// and logs it, says when catch-up ended, and writes the snapshots due. `Break` ends the run.
    async fn on_block(&mut self, block: &Arc<Block>, from_shreds: bool) -> ControlFlow<()> {
        // A block that does not follow the last one applied is another fork's: nothing of it is applied or
        // logged, and the run ends whatever `on_error` says.
        let forked = block.parent_hash.filter(|parent| *parent != self.end.1);
        let causes = if let Some(parent) = forked {
            vec![Stopped {
                block: block.number,
                tx_index: 0,
                tx_hash: B256::ZERO,
                cause: format!(
                    "block {} has parent {parent}, but the last block applied is {} ({}): a reorganisation or forks mixed",
                    block.number, self.end.0, self.end.1
                ),
            }]
        } else {
            self.apply(block).await
        };

        // Durable before anything else can fail, and whatever `on_error` says: a replay of the log cannot see
        // an unconfirmed grid or a log that does not decode, so state in history must end before the cause.
        if let (Some(log_dir), Some(first), false) = (
            &self.paths.log,
            causes.iter().min_by_key(|c| c.tx_index),
            self.history_stopped,
        ) {
            self.history_stopped = true;
            if let Err(error) = risex_history::record_stop(log_dir, first.block, &first.cause) {
                error!(block = first.block, %error, "the stop could not be recorded: ending the run");
                self.stop_error = Some(
                    eyre::Report::new(error)
                        .wrap_err("recording the stop in the event log directory"),
                );
                self.progress.stop_at(first.block, first.tx_index);
                return ControlFlow::Break(());
            }
        }

        let stop = self.options.on_error == OnError::Stop || forked.is_some();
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
        if let Some(first) = causes.into_iter().min_by_key(|c| c.tx_index) {
            if stop {
                self.progress.stop_at(first.block, first.tx_index);
                self.report.stopped_on = Some(first);
                return ControlFlow::Break(());
            }
            // With `OnError::Continue` the operator chose to go on, not to trust the state: it is neither
            // called settled nor saved from here.
            if !self.condemned {
                self.condemned = true;
                self.progress.condemn(first.block, first.tx_index);
                warn!(
                    block = first.block,
                    "the run goes on past a cause: no snapshot is written from here"
                );
            }
        }
        if !self.condemned {
            self.progress.cleared.store(block.number, Ordering::Release);
        }

        if from_shreds && self.report.catch_up_blocks.is_none() {
            let blocks = block.number - self.report.start_block;
            let seconds = self.started.elapsed().as_secs();
            info!(
                blocks,
                seconds,
                tip = block.number,
                "caught up: shreds seal blocks from here"
            );
            self.report.catch_up_blocks = Some(blocks);
            self.report.catch_up_seconds = Some(seconds);
        }

        self.snapshots(block).await;
        ControlFlow::Continue(())
    }

    /// Applies `block`, hands it to the event log and settles its marks; what makes the state untrustworthy.
    async fn apply(&mut self, block: &Arc<Block>) -> Vec<Stopped> {
        let reported = self.reducer.errors;
        let undecodable_before = self.reducer.undecodable;
        self.reducer.begin_block(block.number, block.timestamp);
        for tx in &block.txs {
            self.reducer.apply(block.number, block.timestamp, tx);
        }
        self.report.blocks += 1;
        // First, so that nothing below can keep a sealed block out of the log; a refusal is a gap the
        // writer and the backfill account for, and costs one clone and one failed send.
        if let Some(log) = self.log {
            log.push(Arc::clone(block));
        }
        self.end = (block.number, block.hash, block.timestamp);
        // After the log has the block: a read from the node can take seconds.
        self.settle_marks(block).await;

        self.causes(block, reported, undecodable_before).await
    }

    /// Settles the marks `block` raised from the contracts' storage at its end. A block that raised none
    /// makes no call. A read that fails after its retries leaves the marks, counted as unpatched and logged:
    /// an unsettled mark has never been a cause to stop, and a failed read is no more than that.
    async fn settle_marks(&mut self, block: &Block) {
        let Some(exact) = self
            .exact
            .as_mut()
            .filter(|_| !self.reducer.open.is_empty())
        else {
            return;
        };
        if block.number < self.reads_paused_until {
            exact.unpatched += self.reducer.open.len() as u64;
            self.reducer.open.clear();
            return;
        }
        let wanted = exact.wanted(&self.reducer.state, &self.reducer.open);
        match read_words(self.books, &wanted, block.hash).await {
            Ok(words) => {
                exact.patch(&mut self.reducer, &words);
            }
            Err(error) => {
                warn!(block = block.number, %error, "the storage a mark needs could not be read: marks stay");
                exact.unpatched += self.reducer.open.len() as u64;
                self.reducer.open.clear();
                self.reads_paused_until = block.number + READ_PAUSE_BLOCKS;
            }
        }
    }
}

impl<'a, G: BookConfigs> SealedSide<'a, G> {
    /// Everything in `block`, just applied, that makes the sealed state untrustworthy: logs of tracked
    /// contracts that did not decode, new reducer errors, and grids of new markets the order book does not
    /// confirm. `reported` and `undecodable_before` are the reducer's counts before the block.
    pub(super) async fn causes(
        &mut self,
        block: &Block,
        reported: u64,
        undecodable_before: u64,
    ) -> Vec<Stopped> {
        let mut causes = Vec::new();
        // The logs of tracked contracts that did not decode: the reducer set them aside when it applied the
        // block, and the rows of this block's are the newest ones. It keeps only the most recent
        // `ROWS_KEPT` of every emitter's: when this block alone overflowed them, a tracked one may be gone,
        // and the block's own logs are read again.
        let sealed = &self.reducer;
        let rows = &sealed.undecodable_rows;
        let added = sealed.undecodable - undecodable_before;
        let mut undecodable = Vec::new();
        if added as usize <= rows.len() {
            for row in rows.iter().skip(rows.len() - added as usize) {
                undecodable.push((
                    row.block,
                    row.tx_index,
                    row.tx,
                    row.address,
                    row.error.clone(),
                ));
            }
        } else {
            for tx in &block.txs {
                for log in &tx.logs {
                    if let Err(error) = risex_abi::decode(log) {
                        undecodable.push((
                            block.number,
                            tx.tx_index,
                            tx.tx_hash,
                            log.address,
                            error.to_string(),
                        ));
                    }
                }
            }
        }
        for (block, tx_index, tx_hash, address, error) in undecodable {
            let Some(name) = self.options.tracked.name(&address) else {
                continue;
            };
            self.report.undecodable += 1;
            causes.push(Stopped {
                block,
                tx_index,
                tx_hash,
                cause: format!("a log of {name} ({address}) does not decode: {error}"),
            });
        }
        // The rows of this block's errors are the newest ones.
        let new = ((sealed.errors - reported) as usize).min(sealed.error_rows.len());
        let new = sealed.error_rows.iter().skip(sealed.error_rows.len() - new);
        causes.extend(new.map(|row| Stopped {
            block: row.block,
            tx_index: row.tx_index,
            tx_hash: row.tx,
            cause: row.error.clone(),
        }));
        for &(market, tx_index, tx_hash) in &sealed.opened[self.confirmed..] {
            let Some(grid) = sealed.state.market(market) else {
                continue;
            };
            let grid = (grid.step_size, grid.step_price);
            match confirm_grid(self.books, market, grid, block.hash).await {
                Ok(()) => info!(
                    market,
                    ?grid,
                    block = block.number,
                    "new market, grid confirmed"
                ),
                Err(cause) => {
                    self.report.unconfirmed_grids += 1;
                    causes.push(Stopped {
                        block: block.number,
                        tx_index,
                        tx_hash,
                        cause,
                    });
                }
            }
        }
        self.confirmed = sealed.opened.len();
        causes
    }
}

impl<'a, G: BookConfigs> SealedSide<'a, G> {
    /// Starts the history snapshot and the periodic snapshot of the sealed state as of `block`, when due.
    pub(super) async fn snapshots(&mut self, block: &Block) {
        if let Some(log_dir) = &self.paths.log
            && self.options.history_every != 0
            && !self.history_stopped
            && block.number.is_multiple_of(self.options.history_every)
        {
            // The copy is this side's only cost of history, once per interval.
            self.history_writing.push(write_history_snapshot(
                log_dir.clone(),
                self.header.chain_id,
                (block.number, block.hash, block.timestamp),
                self.reducer.state.clone(),
            ));
        }

        self.since_snapshot += 1;
        if self.options.snapshot_every != 0
            && self.since_snapshot >= self.options.snapshot_every
            && !self.condemned
        {
            // One write at a time: they share the temporary file. A write still running is not waited
            // for, the next block tries again.
            if self
                .writing
                .as_ref()
                .is_some_and(|task| !task.is_finished())
            {
                return;
            }
            if let Some(write) = self.writing.take() {
                reap(write, &mut self.report).await;
            }
            self.since_snapshot = 0;
            // The copy is the price of not holding the reducer while the file is written.
            let began = Instant::now();
            let copy = self.reducer.state.clone();
            self.snapshot_copy.record(began.elapsed());
            self.writing = Some(write_snapshot(
                self.paths.out_snapshot.clone(),
                self.header.chain_id,
                (block.number, block.hash, block.timestamp),
                copy,
            ));
        }
    }
}

/// The copy of the sealed state that replaces the pending state `old` after a rollback: it never reports
/// or remembers on its own (a copy starts with both off), so it takes what `old` was asked to do, which is
/// what the monitor and the settling of marks from storage depend on.
fn copy_for_pending(sealed: &Reducer, old: &Reducer) -> Reducer {
    let mut copy = sealed.clone();
    copy.state.report_touched(old.state.reporting());
    copy.state.report_forgotten(old.state.forgetting());
    copy
}

/// Runs `write` on a blocking thread and logs the outcome when it ends, `what` naming what is written.
/// Whether it was written.
fn spawn_write<E: std::fmt::Display + Send + 'static>(
    what: &'static str,
    block: u64,
    write: impl FnOnce() -> Result<(), E> + Send + 'static,
) -> JoinHandle<bool> {
    tokio::spawn(async move {
        match tokio::task::spawn_blocking(write).await {
            Ok(Ok(())) => {
                info!(block, "{what} written");
                true
            }
            Ok(Err(error)) => {
                error!(block, %error, "{what} write failed");
                false
            }
            Err(error) => {
                error!(block, %error, "{what} write failed");
                false
            }
        }
    })
}

/// Writes the sealed state as of `block` to `path`. Whether it was written.
fn write_snapshot(
    path: PathBuf,
    chain_id: u64,
    (block, hash, timestamp): (u64, B256, u64),
    state: State,
) -> JoinHandle<bool> {
    spawn_write("snapshot", block, move || {
        risex_store::write(&path, chain_id, block, hash, timestamp, &state).map(|_| ())
    })
}

/// Writes the sealed state as the history snapshot of `block` in the event log directory `dir`. Whether it
/// was written.
fn write_history_snapshot(
    dir: PathBuf,
    chain_id: u64,
    point: (u64, B256, u64),
    state: State,
) -> JoinHandle<bool> {
    spawn_write("history snapshot", point.0, move || {
        risex_history::write_snapshot(&dir, chain_id, point, &state).map(|_| ())
    })
}

/// Takes the result of a finished snapshot write into the report. A failed write does not end the run:
/// the snapshot before it stays, and the next interval tries again.
pub(super) async fn reap(task: JoinHandle<bool>, report: &mut RunReport) {
    if task.await.unwrap_or(false) {
        report.snapshots_written += 1;
    } else {
        report.snapshot_failures += 1;
    }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::Address;
    use risex_state::state::{Contracts, State};

    use super::copy_for_pending;
    use crate::reducer::Reducer;

    fn reducer() -> Reducer {
        let c = Address::repeat_byte;
        Reducer::new(State::new(Contracts {
            perps_manager: c(1),
            orders_manager: c(2),
            collateral_manager: c(3),
            fee_manager: c(4),
            funding: c(5),
            account_registry: c(6),
            oracle: c(7),
            stork: c(8),
        }))
    }

    /// A rollback replaces pending's state by a copy of the sealed one: the copy keeps what pending asked its
    /// state to report and to remember, or the settling of the gaps stops working after the first rollback.
    #[test]
    fn the_copy_for_pending_keeps_the_pending_settings() {
        let sealed = reducer();
        let mut old = reducer();
        old.state.report_touched(true);
        old.state.report_forgotten(true);
        let copy = copy_for_pending(&sealed, &old);
        assert!(copy.state.reporting());
        assert!(copy.state.forgetting());
        let plain = copy_for_pending(&sealed, &reducer());
        assert!(!plain.state.reporting() && !plain.state.forgetting());
    }
}
