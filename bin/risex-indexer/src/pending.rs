//! The pending side of a run: follows the chain with [`drive`], applies every shred's transactions to the
//! pending state and keeps the liquidatable monitor on it. A sealed block only moves pending's block time
//! here and is sent on to the sealed side (see [`crate::sealed`]); a rollback waits for the sealed side's
//! copy of its state.
//!
//! In the binary it runs on a thread of its own (see [`on_thread`]), so a sealed block's work never runs
//! between two shreds.

use std::{
    convert::Infallible,
    future::Future,
    ops::ControlFlow,
    sync::Arc,
    time::{Duration, Instant},
};

use eyre::{WrapErr, eyre};
use risex_order::{Apply, Ordered};
use risex_source::{BlockSource, shred::StreamItem};
use risex_views::At;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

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
    // Eight as `drive`, whose arguments these are with the side itself.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run<B: BlockSource + Send + 'static>(
        self,
        start: u64,
        shreds: mpsc::Receiver<StreamItem>,
        sealed: B,
        poll: Duration,
        fetch_on: &tokio::runtime::Handle,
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
        let mut queue_was_full = false;
        let on_item = async |item: &Ordered, received: Option<Instant>, last: bool| {
            // The sealed side ended the run: nothing more is applied. With no item coming, the stop below
            // ends the loop.
            if to.is_closed() {
                return ControlFlow::Break(());
            }
            match item {
                Ordered::Tx {
                    block,
                    timestamp,
                    tx,
                } => {
                    // Notes of an earlier block are published before this block's time reaches the state.
                    if let Some(monitor) = monitor.as_mut() {
                        monitor.before_tx(&reducer.state, *block);
                    }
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
                        monitor.note_tx(&mut reducer.state, failed != 0, at, received);
                        // No more transactions are ready: whoever waits for the verdicts of what is noted
                        // does not wait for the next shred.
                        if last {
                            monitor.flush(&reducer.state);
                        }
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
                    // Published before `begin_block` moves the time, and so every mark.
                    if let Some(monitor) = monitor.as_mut() {
                        monitor.flush(&reducer.state);
                    }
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
                    // Once per episode: a full queue stops this loop until the sealed side takes a block.
                    let full = waiting == to.max_capacity();
                    if full && !queue_was_full {
                        warn!(
                            block = block.number,
                            "the sealed queue is full: pending waits for the sealed side"
                        );
                    }
                    queue_was_full = full;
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
                    // No flush before the wait for the copy: that would publish verdicts from a state the
                    // orderer just rejected, for the whole wait. What was noted and not published is
                    // republished from the restored state by `rolled_back`.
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
        // The sealed side ending the run is a stop too: without it a pending side that had already sent
        // every block it will get waits for an item that never comes. Pending ahead of the last seal then
        // drains like any stop, bounded by the drain's timeout, and breaks at its next item.
        let stop = async {
            tokio::select! { () = stop => {}, () = to.closed() => {}, }
        };
        let followed = drive(start, shreds, sealed, poll, fetch_on, stop, hurry, on_item).await?;
        // Notes can remain only when the loop broke off between two transactions of a step: they are of
        // transactions applied to the pending state, which stands, so their verdicts are published as any.
        if let Some(monitor) = monitor.as_mut() {
            monitor.flush(&reducer.state);
        }
        Ok(PendingEnd {
            followed,
            reducer,
            pending_errors,
            monitor: monitor.map(Monitor::finish),
            sealed_backlog_max,
        })
    }
}

/// Runs the pending side on a thread named "pending" with a current-thread runtime (`enable_all`), and
/// resolves when the thread ends. A panic there is an error here.
///
/// `shreds` is called on that runtime and the future it returns is awaited there after the pending side
/// ends, whether it ended well or not.
///
/// `stop` and `hurry` are the run's signals sent across (see [`forward`]); a sender dropped unsent is no
/// signal. The sealed fetch runs on `fetch_on`, never on this thread (see [`drive`]).
// Eight as `PendingSide::run`, whose arguments these are.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_thread<B, S, C>(
    side: PendingSide,
    start: u64,
    shreds: S,
    sealed: B,
    poll: Duration,
    fetch_on: tokio::runtime::Handle,
    stop: oneshot::Receiver<()>,
    hurry: oneshot::Receiver<()>,
) -> impl Future<Output = eyre::Result<PendingEnd>>
where
    B: BlockSource + Send + 'static,
    S: FnOnce() -> (mpsc::Receiver<StreamItem>, C) + Send + 'static,
    C: Future<Output = ()>,
{
    on_own_thread(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .wrap_err("building the pending side's runtime")?;
        let (stop, hurry) = (signal(stop), signal(hurry));
        runtime.block_on(async {
            // Started here, inside the runtime, so the stream's task runs on this thread too.
            let (items, close) = shreds();
            let ended = side
                .run(start, items, sealed, poll, &fetch_on, stop, hurry)
                .await;
            close.await;
            ended
        })
    })
}

/// Runs `body` on a thread named "pending" and resolves with what it returns. The result comes back over
/// a channel, so no runtime thread blocks on a join; a panic drops the sender unsent, which is an error here.
fn on_own_thread<T: Send + 'static>(
    body: impl FnOnce() -> eyre::Result<T> + Send + 'static,
) -> impl Future<Output = eyre::Result<T>> {
    let (done, result) = oneshot::channel();
    let started = std::thread::Builder::new()
        .name("pending".into())
        // The monitor and the reducer run here: the main thread's 8 MiB, not the 2 MiB default.
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            // Nobody receives only when the run was dropped first: there is no one left to tell.
            let _ = done.send(body());
        });
    async move {
        started.wrap_err("starting the pending thread")?;
        result
            .await
            .unwrap_or_else(|_| Err(eyre!("the pending thread panicked")))
    }
}

/// Resolves when `signal` is sent. A sender dropped unsent is no signal: this then never resolves.
async fn signal(signal: oneshot::Receiver<()>) {
    if signal.await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Sends on `to` when `signal` resolves, and never resolves itself: polled until the pending side ends,
/// it keeps `to` until then, so the thread never sees a sender dropped unsent while it runs.
pub(crate) async fn forward(
    signal: impl Future<Output = ()>,
    to: oneshot::Sender<()>,
) -> Infallible {
    signal.await;
    // Nobody receives only when the pending side ended already: there is no one left to tell.
    let _ = to.send(());
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::on_own_thread;

    /// Review Focus 3: what the thread returns never comes when it panics; that is the error, not a hang.
    #[test]
    fn a_panic_on_the_thread_is_an_error() {
        let ended = on_own_thread(|| -> eyre::Result<()> { panic!("the pending side broke") });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let error = runtime.block_on(ended).unwrap_err();
        assert_eq!(error.to_string(), "the pending thread panicked");
    }
}
