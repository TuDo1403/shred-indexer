//! The pending side of a run: follows the chain with [`drive`](crate::drive::drive), applies every shred's transactions to the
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

use crate::{
    glue::{Figures, Glue, Observer},
    phase::Event,
    progress::Progress,
};
use eyre::{WrapErr, eyre};
use rise_order::Ordered;
use rise_plugin::{At, Dapp};
use rise_source::{BlockSource, shred::StreamItem};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, warn};

use crate::{
    drive::{FollowReport, Step, drive_steps},
    sealed::ToSealed,
    status::{Status, Ticked},
};

/// The pending side, from the snapshot the run started at to the end of the run.
#[allow(
    missing_debug_implementations,
    reason = "it holds the dapp's observer, which need not be Debug"
)]
pub struct PendingSide<D: Dapp, G: Glue<D>> {
    /// The pending state.
    pub reducer: D,
    /// Started on `reducer`'s state, when the run has one.
    pub monitor: Option<G::Observer>,
    /// The dapp's side of the run.
    pub glue: Arc<G>,
    /// To the sealed side.
    pub to: mpsc::Sender<ToSealed<D>>,
    /// How far the sealed side's checks have come.
    pub progress: Arc<Progress>,
    /// Where the copy of what only this side owns is left at the status tick; none without `--metrics`.
    pub status: Option<Arc<Status>>,
}

/// How the pending side ended.
#[allow(
    missing_debug_implementations,
    reason = "it holds the dapp, which need not be Debug"
)]
pub struct PendingEnd<D, M> {
    /// What the loop counted.
    pub followed: FollowReport,
    /// The pending state.
    pub reducer: D,
    /// Reducer errors of the pending state: transactions a shred carried and pending could not apply.
    pub pending_errors: u64,
    /// What the observer did.
    pub monitor: Option<M>,
    /// The most messages that waited for the sealed side when one more was sent.
    pub sealed_backlog_max: u64,
}

/// What [`PendingSide::run`] ends with.
pub type PendingEndOf<D, G> = PendingEnd<D, <<G as Glue<D>>::Observer as Observer<D>>::Report>;

impl<D: Dapp, G: Glue<D>> PendingSide<D, G> {
    /// Follows the chain from `start` (see [`drive`](crate::drive::drive)) until `stop` and the drain, or until the sealed side
    /// ended the run. Dropping the sender at the end is how the sealed side learns that nothing more comes.
    // Eight as `drive`, whose arguments these are with the side itself.
    #[allow(clippy::too_many_arguments)]
    // The loop's one closure holds every kind of step; splitting it would move its captured state around.
    #[expect(clippy::too_many_lines)]
    pub async fn run<B: BlockSource + Send + 'static>(
        self,
        start: u64,
        shreds: mpsc::Receiver<StreamItem>,
        sealed: B,
        poll: Duration,
        fetch_on: &tokio::runtime::Handle,
        stop: impl Future<Output = ()>,
        hurry: impl Future<Output = ()>,
    ) -> eyre::Result<PendingEndOf<D, G>> {
        let Self {
            mut reducer,
            mut monitor,
            glue,
            to,
            progress,
            status: readers,
        } = self;
        let mut pending_errors = 0;
        let mut sealed_backlog_max = 0;
        let mut queue_was_full = false;
        // A monitor shard whose thread ended: the run ends with an error, not with verdicts missing.
        let mut dead_shard = None;
        // The last block whose first reducer error was logged at `warn`.
        let mut warned_block = None;
        // The block the sealed side did not take before the hurry: it and the blocks after it are unsealed.
        let mut hurried = None;
        // The hurry is awaited by the loop and by a hand-over that waits on a full channel.
        let hurry = futures_util::FutureExt::shared(Box::pin(hurry));
        // The status line's words about the monitor and the sealed channel, read through shared counters.
        let live = monitor.as_ref().map(Observer::live);
        let status = || {
            let backlog = to.max_capacity() - to.capacity();
            live.as_ref().map_or_else(
                || format!("sealed_backlog={backlog}"),
                |live| format!("{live} sealed_backlog={backlog}"),
            )
        };
        let on_item = async |step: Step<'_>| {
            let (item, received, last) = match step {
                Step::Item(item, received, last) => (item, received, last),
                // The only thing done for a reader, and only at the tick: nothing is added per step.
                Step::Tick(drive) => {
                    if let Some(readers) = &readers {
                        let Figures {
                            markets,
                            markets_without_mark,
                        } = glue.figures(reducer.state());
                        readers.tick(Ticked {
                            at: Instant::now(),
                            drive: *drive,
                            sealed_backlog: to.max_capacity() - to.capacity(),
                            sealed_backlog_max,
                            pending_errors,
                            markets,
                            markets_without_mark,
                            monitor_dead: monitor.as_ref().and_then(Observer::dead),
                        });
                    }
                    return ControlFlow::Continue(());
                }
            };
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
                    storage,
                } => {
                    // Notes of an earlier block are published before this block's time reaches the state.
                    if let Some(monitor) = monitor.as_mut() {
                        monitor.before_tx(&reducer, *block);
                    }
                    // Pending applies what a rollback may take back: only the sealed side's errors are the
                    // run's.
                    let failed = u64::from(
                        reducer
                            .apply(*block, *timestamp, tx, storage.as_deref())
                            .errors,
                    );
                    if let Some(monitor) = monitor.as_mut() {
                        let at = At {
                            block: *block,
                            tx: tx.tx_index,
                        };
                        monitor.note_tx(&mut reducer, failed != 0, at, received);
                        // No more transactions are ready: whoever waits for the verdicts of what is noted
                        // does not wait for the next shred.
                        if last {
                            monitor.flush(&reducer);
                        }
                    }
                    if failed != 0 {
                        pending_errors += failed;
                        log_error(&reducer, *block, tx.tx_hash, &mut warned_block);
                    }
                }
                Ordered::Seal { block, from_shreds } => {
                    // The first seal from shreds ends the catch-up: once a block, not once a shred.
                    progress.phase().apply(Event::Sealed {
                        from_shreds: *from_shreds,
                    });
                    // Published before `begin_block` moves the time, and so every mark.
                    if let Some(monitor) = monitor.as_mut() {
                        monitor.flush(&reducer);
                    }
                    // Pending is told too: a block without transactions gave it nothing to apply.
                    reducer.begin_block(block.number, block.timestamp);
                    if let Some(monitor) = monitor.as_mut() {
                        // Before the settling: a doubt is not settled by a step that can read a cause the
                        // run went on past. The monitor keeps the cause: a rollback restores a state it
                        // condemned.
                        if let Some((block, tx)) = progress.condemned() {
                            monitor.condemned(At { block, tx });
                        }
                        time_moved(monitor, &reducer, block.number, progress.cleared());
                    }
                    note_backlog(
                        &to,
                        block.number,
                        &mut sealed_backlog_max,
                        &mut queue_was_full,
                    );
                    let number = block.number;
                    let block = ToSealed::Block {
                        block: Arc::clone(block),
                        from_shreds: *from_shreds,
                    };
                    // Waits while the channel is full: a sealed block is never dropped, but a hurry ends the wait.
                    tokio::select! {
                        biased;
                        sent = to.send(block) => if sent.is_err() { return ControlFlow::Break(()) },
                        () = hurry.clone() => {
                            warn!(block = number, "the sealed side did not take the block before the hurry");
                            hurried = Some(number);
                            return ControlFlow::Break(());
                        }
                    }
                }
                Ordered::Rollback { block, .. } => {
                    if restore(&mut reducer, &to).await.is_break() {
                        // `reducer` is not pending's state: nothing is published from it.
                        if let Some(monitor) = monitor.as_mut() {
                            monitor.rollback_lost();
                        }
                        return ControlFlow::Break(());
                    }
                    // No flush before the wait for the copy: that would publish verdicts from a state the
                    // orderer just rejected, for the whole wait. What was noted and not published is
                    // republished from the restored state by `rolled_back`.
                    if let Some(monitor) = monitor.as_mut() {
                        let at = At {
                            block: *block,
                            tx: 0,
                        };
                        // The sealed side answered after applying every block sent: a cause it went on past
                        // is readable now, and told before the copy's verdicts are.
                        if let Some((block, tx)) = progress.condemned() {
                            monitor.condemned(At { block, tx });
                        }
                        monitor.rolled_back(&reducer, at);
                    }
                }
            }
            if let Some(shard) = monitor.as_ref().and_then(Observer::dead) {
                // Logged where it is found: the run's error text only comes after the drain.
                error!("monitor shard {shard} ended: its verdicts stopped");
                dead_shard = Some(shard);
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        };
        // The sealed side ending the run is a stop too: without it a pending side that had already sent
        // every block it will get waits for an item that never comes. It also ends the drain: blocks pending
        // holds past the cause will never be applied, so waiting for the chain to seal them is no use.
        let stop = async {
            tokio::select! { () = stop => {}, () = to.closed() => {}, }
        };
        let hurry_or_closed = async {
            tokio::select! { () = hurry.clone() => {}, () = to.closed() => {}, }
        };
        let mut followed = drive_steps(
            start,
            shreds,
            sealed,
            poll,
            fetch_on,
            stop,
            hurry_or_closed,
            status,
            readers.is_some(),
            progress.phase(),
            on_item,
        )
        .await?;
        if followed.unsealed.is_none() {
            followed.unsealed = hurried.map(|number| (number, number));
        }
        let monitor = monitor.map(|monitor| {
            let incomplete = !monitor.may_publish();
            finish_observer(monitor, &reducer, &progress, incomplete)
        });
        if let Some(shard) = dead_shard {
            eyre::bail!("monitor shard {shard} ended: its verdicts stopped");
        }
        Ok(PendingEnd {
            followed,
            reducer,
            pending_errors,
            monitor,
            sealed_backlog_max,
        })
    }
}

/// Replaces `reducer`, which a rollback rejects, by the sealed side's copy of its state at the block before
/// the rollback: behind every block sent before it. The old state goes to the sealed side, which frees it
/// there and not here; an empty state stands in for it meanwhile. `Break` when the sealed side ended, and
/// `reducer` is then not pending's current state: the empty stand-in when the copy never came, or the state
/// the orderer rejected when the request was refused.
async fn restore<D: Dapp>(reducer: &mut D, to: &mpsc::Sender<ToSealed<D>>) -> ControlFlow<()> {
    let (answer, copy) = oneshot::channel();
    let stand_in = reducer.stand_in();
    let old = Box::new(std::mem::replace(reducer, stand_in));
    if let Err(refused) = to.send(ToSealed::Copy { old, answer }).await {
        if let ToSealed::Copy { old, .. } = refused.0 {
            *reducer = *old;
        }
        return ControlFlow::Break(());
    }
    match copy.await {
        Ok(copy) => {
            *reducer = copy;
            ControlFlow::Continue(())
        }
        Err(_) => ControlFlow::Break(()),
    }
}

/// The pending state's time moved to `block`, which sealed. Pending is ahead of the sealed side: the doubt
/// over a block is over only once the sealed side's checks (`cleared`) passed it.
fn time_moved<D: Dapp>(monitor: &mut impl Observer<D>, pending: &D, block: u64, cleared: u64) {
    monitor.time_moved(pending, At { block, tx: 0 });
    monitor.sealed_through(block, cleared);
}

/// Counts how many messages wait for the sealed side, and warns once per episode that the queue is full: a
/// full queue stops the pending loop until the sealed side takes a block.
fn note_backlog<D>(to: &mpsc::Sender<ToSealed<D>>, block: u64, max: &mut u64, was_full: &mut bool) {
    let waiting = to.max_capacity() - to.capacity();
    *max = (*max).max(waiting as u64);
    let full = waiting == to.max_capacity();
    if full && !*was_full {
        warn!(
            block,
            "the sealed queue is full: pending waits for the sealed side"
        );
    }
    *was_full = full;
}

/// Logs the error the pending state counted in the transaction `tx` of `block`: the first of each block at
/// `warn`, the others at `debug` (`pending_errors` counts them all). `warned` is the last block warned of.
fn log_error<D: Dapp>(
    reducer: &D,
    block: u64,
    tx: alloy::primitives::B256,
    warned: &mut Option<u64>,
) {
    let Some(error) = reducer.first_error() else {
        return;
    };
    if warned.replace(block) == Some(block) {
        debug!(block, %tx, error, "reducer error on the pending state");
    } else {
        warn!(block, %tx, error, "reducer error on the pending state (the rest of the block's are counted)");
    }
}

/// Ends the observer on the pending state. Notes can remain only when the loop broke off between two
/// transactions of a step: they are of transactions applied to a state that stands, so their verdicts are
/// published as any. If the sealed side ended the run on a cause, pending may have seen nothing wrong, or
/// ahead of the sealed side's check: the state is not to be trusted from there, and nothing will settle it.
pub fn finish_observer<D: Dapp, O: Observer<D>>(
    mut observer: O,
    pending: &D,
    progress: &Progress,
    rollback_incomplete: bool,
) -> O::Report {
    // Not after a rollback that did not complete: `pending` is then not pending's (see `restore`) and what is
    // noted is dropped, not published from it.
    if !rollback_incomplete {
        observer.flush(pending);
    }
    if let Some((block, tx)) = progress.stopped() {
        observer.stopped(At { block, tx });
    }
    observer.finish()
}

/// Runs the pending side on a thread named "pending" with a current-thread runtime (`enable_all`), and
/// resolves when the thread ends. A panic there is an error here.
///
/// `stop` and `hurry` are the run's signals sent across (see [`forward`]); a sender dropped unsent is no
/// signal. The sealed fetch runs on `fetch_on`, never on this thread (see [`drive`](crate::drive::drive)).
// Eight as `PendingSide::run`, whose arguments these are.
#[allow(clippy::too_many_arguments)]
pub fn on_thread<D: Dapp, G: Glue<D>, B: BlockSource + Send + 'static>(
    side: PendingSide<D, G>,
    start: u64,
    shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    fetch_on: tokio::runtime::Handle,
    stop: oneshot::Receiver<()>,
    hurry: oneshot::Receiver<()>,
) -> impl Future<Output = eyre::Result<PendingEndOf<D, G>>> {
    on_own_thread(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .wrap_err("building the pending side's runtime")?;
        let (stop, hurry) = (signal(stop), signal(hurry));
        runtime.block_on(side.run(start, shreds, sealed, poll, &fetch_on, stop, hurry))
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
pub async fn forward(signal: impl Future<Output = ()>, to: oneshot::Sender<()>) -> Infallible {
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
