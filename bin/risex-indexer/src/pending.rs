//! The pending side of a run: follows the chain with [`drive`], applies every shred's transactions to the
//! pending state and keeps the liquidatable monitor on it. A sealed block only moves pending's block time
//! here and is sent on to the sealed side (see [`crate::sealed`]); a rollback waits for the sealed side's
//! copy of its state.

use std::{
    future::Future,
    ops::ControlFlow,
    sync::Arc,
    time::{Duration, Instant},
};

use risex_order::{Apply, Ordered};
use risex_source::{BlockSource, shred::StreamItem};
use risex_views::At;
use tokio::sync::{mpsc, oneshot};
use tracing::debug;

use crate::{
    drive::{FollowReport, drive},
    monitor::{Monitor, MonitorReport},
    reducer::Reducer,
    sealed::ToSealed,
};

/// The pending side, from the snapshot the run started at to the end of the run.
pub(crate) struct PendingSide {
    /// The pending state.
    pub(crate) reducer: Reducer,
    /// Started on `reducer`'s state, when the run has one.
    pub(crate) monitor: Option<Monitor>,
    /// To the sealed side.
    pub(crate) to: mpsc::Sender<ToSealed>,
}

/// How the pending side ended.
pub(crate) struct PendingEnd {
    pub(crate) followed: FollowReport,
    /// The pending state.
    pub(crate) reducer: Reducer,
    /// Reducer errors of the pending state: transactions a shred carried and pending could not apply.
    pub(crate) pending_errors: u64,
    pub(crate) monitor: Option<MonitorReport>,
    /// The most messages that waited for the sealed side when one more was sent.
    pub(crate) sealed_backlog_max: u64,
}

impl PendingSide {
    /// Follows the chain from `start` (see [`drive`]) until `stop` and the drain, or until the sealed side
    /// ended the run. Dropping the sender at the end is how the sealed side learns that nothing more comes.
    pub(crate) async fn run<B: BlockSource + Send + 'static>(
        self,
        start: u64,
        shreds: mpsc::Receiver<StreamItem>,
        sealed: B,
        poll: Duration,
        stop: impl Future<Output = ()>,
        hurry: impl Future<Output = ()>,
    ) -> eyre::Result<PendingEnd> {
        let Self {
            mut reducer,
            mut monitor,
            to,
        } = self;
        let mut pending_errors = 0;
        let mut sealed_backlog_max = 0;
        let on_item = async |item: &Ordered, received: Option<Instant>| {
            // The sealed side ended the run. This is seen at the next item, not at once: a run that gets no
            // shred and no sealed block after it ends on the operator's signal, as a run on a dead link does.
            if to.is_closed() {
                return ControlFlow::Break(());
            }
            match item {
                Ordered::Tx {
                    block,
                    timestamp,
                    tx,
                } => {
                    let before = reducer.errors;
                    reducer.apply(*block, *timestamp, tx);
                    // Pending applies what a rollback may take back: only the sealed side's errors are the
                    // run's.
                    let failed = reducer.errors - before;
                    if let Some(monitor) = monitor.as_mut() {
                        let at = At {
                            block: *block,
                            tx: tx.tx_index,
                        };
                        monitor.after_tx(&mut reducer.state, failed != 0, at, received);
                    }
                    if failed != 0 {
                        pending_errors += failed;
                        let rows = &reducer.error_rows;
                        let newest = rows.len() - (failed as usize).min(rows.len());
                        for row in rows.iter().skip(newest) {
                            debug!(block, tx = %tx.tx_hash, error = %row.error, "reducer error on the pending state");
                        }
                    }
                }
                Ordered::Seal { block, from_shreds } => {
                    // Pending is told too: a block without transactions gave it nothing to apply.
                    reducer.begin_block(block.number, block.timestamp);
                    if let Some(monitor) = monitor.as_mut() {
                        let at = At {
                            block: block.number,
                            tx: 0,
                        };
                        monitor.time_moved(&reducer.state, at);
                        monitor.sealed(block.number);
                    }
                    let waiting = to.max_capacity() - to.capacity();
                    sealed_backlog_max = sealed_backlog_max.max(waiting as u64);
                    let block = ToSealed::Block {
                        block: Arc::clone(block),
                        from_shreds: *from_shreds,
                    };
                    // Waits while the channel is full: a sealed block is never dropped.
                    if to.send(block).await.is_err() {
                        return ControlFlow::Break(());
                    }
                }
                Ordered::Rollback { block, .. } => {
                    // Behind every block sent before it: the copy is of the sealed state at `block - 1`.
                    let (answer, copy) = oneshot::channel();
                    if to.send(ToSealed::Copy(answer)).await.is_err() {
                        return ControlFlow::Break(());
                    }
                    let Ok(copy) = copy.await else {
                        return ControlFlow::Break(());
                    };
                    reducer.restore(copy);
                    if let Some(monitor) = monitor.as_mut() {
                        let at = At {
                            block: *block,
                            tx: 0,
                        };
                        monitor.rolled_back(&reducer.state, at);
                    }
                }
            }
            ControlFlow::Continue(())
        };
        let followed = drive(start, shreds, sealed, poll, stop, hurry, on_item).await?;
        Ok(PendingEnd {
            followed,
            reducer,
            pending_errors,
            monitor: monitor.map(Monitor::finish),
            sealed_backlog_max,
        })
    }
}
