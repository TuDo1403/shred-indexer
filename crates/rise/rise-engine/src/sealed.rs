//! The sealed side of a run: owns the sealed state and applies every sealed block the pending side sends,
//! in chain order, then does what the block asks for: the event log, the causes that make the state
//! untrustworthy, the stop, the grid check of a new market, the history snapshot and the periodic
//! snapshot. A rollback asks it for a copy of its state through the same channel, so the copy is of exactly
//! the blocks sent before the request.

use std::{ops::ControlFlow, path::Path, sync::Arc, time::Instant};

use crate::{
    glue::{Glue, Since},
    progress::Progress,
    stopped::Stopped,
};
use alloy::primitives::B256;
use rise_log::LogHandle;
use rise_plugin::Dapp;
use rise_source::Block;
use rise_store::Header;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tracing::{error, info, warn};

use crate::{
    latency::Histogram,
    options::{ReportOf, RunOptions, RunPaths},
    phase::{Event, Phase},
    status::Status,
};

/// What the pending side sends the sealed side.
#[allow(
    missing_debug_implementations,
    reason = "it holds the dapp, which need not be Debug"
)]
pub enum ToSealed<D> {
    /// The next sealed block, in chain order.
    Block {
        /// The block, shared with the orderer's output: never copied.
        block: Arc<Block>,
        /// Whether pending already held exactly this block.
        from_shreds: bool,
    },
    /// Answer with a copy of the sealed side after every block sent before this. `old` is the pending state the
    /// rollback rejects: the copy takes its reporting switches (`Dapp::copy_for`), and it is freed here once the
    /// answer is sent, not on the pending thread.
    Copy {
        /// The pending state the rollback rejects.
        old: Box<D>,
        /// Where the copy is sent.
        answer: oneshot::Sender<D>,
    },
}

/// The sealed side, from the snapshot the run started at to the end of the run.
#[allow(
    missing_debug_implementations,
    reason = "it holds the dapp and its glue, which need not be Debug"
)]
pub struct SealedSide<'a, D: Dapp, G: Glue<D>> {
    /// The sealed state.
    reducer: D,
    /// Reducer errors and undecodable logs the sealed state reported so far: what a block's causes are
    /// measured from.
    reported: Since,
    glue: Arc<G>,
    paths: &'a RunPaths,
    options: &'a RunOptions,
    /// The event log writer, handed every sealed block.
    log: Option<&'a LogHandle>,
    /// The snapshot the run started from: its chain, and the block before the first one applied.
    header: Header,
    /// Shared with the pending side.
    progress: Arc<Progress>,
    /// What this side saw.
    report: ReportOf<D, G>,
    /// Block, hash and timestamp of the last block applied.
    end: (u64, B256, u64),
    /// Catching up until a block seals from shreds, then live; ended when a cause ends the run.
    phase: Phase,
    /// When the run started: the catch-up line says how long catching up took.
    started: Instant,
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
    /// The full set written beside the feed's ring, when the run has a feed and asks for one.
    feed_full: Option<FeedFull>,
    /// Where the periodic snapshot's check of the accounts and its failures are left, when the run has one.
    status: Option<Arc<Status>>,
}

/// How the sealed side ended.
#[allow(
    missing_debug_implementations,
    reason = "it holds the dapp, which need not be Debug"
)]
pub struct SealedEnd<D: Dapp, G: Glue<D>> {
    /// The sealed state.
    pub reducer: D,
    /// Block, hash and timestamp of the last block applied.
    pub end: (u64, B256, u64),
    /// Where the sealed side left the run: catching up, live, or ended on a cause.
    pub phase: Phase,
    /// What the sealed side counted.
    pub report: ReportOf<D, G>,
    /// Why the stop could not be recorded: the run's error.
    pub stop_error: Option<eyre::Report>,
}

impl<'a, D: Dapp, G: Glue<D>> SealedSide<'a, D, G> {
    /// The sealed side of a run from the snapshot `header` with the state in `reducer`. The run starts now.
    // Seven: the state, the run's inputs and the log; a struct for them would only move the same fields.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        reducer: D,
        glue: Arc<G>,
        paths: &'a RunPaths,
        options: &'a RunOptions,
        log: Option<&'a LogHandle>,
        header: Header,
        progress: Arc<Progress>,
    ) -> Self {
        Self {
            progress,
            reducer,
            reported: Since::default(),
            glue,
            paths,
            options,
            log,
            report: ReportOf::<D, G> {
                start_block: header.block + 1,
                ..ReportOf::<D, G>::default()
            },
            end: (header.block, header.block_hash, header.timestamp),
            // The start state was checked before this side was made.
            phase: Phase::Starting.on(Event::Started),
            header,
            started: Instant::now(),
            history_stopped: false,
            condemned: false,
            stop_error: None,
            history_writing: Vec::new(),
            writing: None,
            since_snapshot: 0,
            snapshot_copy: Histogram::default(),
            feed_full: None,
            status: None,
        }
    }

    /// Writes the full set beside the ring at `ring`, which the writer began as run `run`, every
    /// `options.feed_full_every` sealed blocks (none when that is 0).
    pub fn with_feed_full(mut self, ring: Option<(&Path, u64)>) -> Self {
        self.feed_full = ring
            .filter(|_| self.options.feed_full_every != 0)
            .map(|(ring, run)| FeedFull::new(ring.to_path_buf(), run));
        self
    }

    /// The run's status, where the periodic snapshot leaves its figures.
    pub fn with_status(mut self, status: Option<Arc<Status>>) -> Self {
        self.status = status;
        self
    }

    /// Ends when the channel closes (the pending side ended) or when the run ends itself: a stop cause with
    /// `OnError::Stop`, or a stop that could not be recorded. Ending drops `from`, which is how the pending
    /// side learns of it. The report holds what this side counted: the blocks applied, the causes,
    /// the catch-up, the snapshot writes and the time of their copies.
    pub async fn run(mut self, mut from: mpsc::Receiver<ToSealed<D>>) -> SealedEnd<D, G> {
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
                    let copy = self.reducer.copy_for(&old);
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
        if let Some(write) = self.feed_full.as_mut().and_then(|full| full.writing.take()) {
            // Its own counters say how it went.
            drop(write.await);
        }
        for write in self.history_writing {
            if write.await.unwrap_or(false) {
                self.report.history_snapshots_written += 1;
            } else {
                self.report.history_snapshot_failures += 1;
            }
        }
        self.report.snapshot_copy = self.snapshot_copy.summary();
        self.report.reducer_errors = self.reported.errors;
        SealedEnd {
            reducer: self.reducer,
            end: self.end,
            phase: self.phase,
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
            if let Err(error) = rise_history::record_stop(log_dir, first.block, &first.cause) {
                error!(block = first.block, %error, "the stop could not be recorded: ending the run");
                self.stop_error = Some(
                    eyre::Report::new(error)
                        .wrap_err("recording the stop in the event log directory"),
                );
                self.progress.stop_at(first.block, first.tx_index);
                return ControlFlow::Break(());
            }
        }

        let stop = self.options.on_error.stops() || forked.is_some();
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
                self.phase = self.phase.on(Event::Cause);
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
            self.progress.clear(block.number);
        }

        let caught_up = self.phase.is_live();
        self.phase = self.phase.on(Event::Sealed { from_shreds });
        if self.phase.is_live() && !caught_up {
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

        self.feed_full(block).await;
        self.snapshots(block).await;
        ControlFlow::Continue(())
    }

    /// Applies `block`, hands it to the event log and settles what the dapp settles; what makes the state
    /// untrustworthy.
    async fn apply(&mut self, block: &Arc<Block>) -> Vec<Stopped> {
        let since = self.reported;
        self.reducer.begin_block(block.number, block.timestamp);
        for tx in &block.txs {
            let applied = self.reducer.apply(block.number, block.timestamp, tx, None);
            self.reported.errors += u64::from(applied.errors);
            self.reported.undecodable += u64::from(applied.undecodable);
        }
        self.report.blocks += 1;
        // First, so that nothing below can keep a sealed block out of the log; a refusal is a gap the
        // writer and the backfill account for, and costs one clone and one failed send.
        if let Some(log) = self.log {
            log.push(Arc::clone(block));
        }
        self.end = (block.number, block.hash, block.timestamp);
        // After the log has the block: a read from the node can take seconds.
        self.glue.settle(&mut self.reducer, block).await;

        self.glue.causes(&self.reducer, block, since).await
    }
}

mod snapshots;

use snapshots::{FeedFull, reap};
