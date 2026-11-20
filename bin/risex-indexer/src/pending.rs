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
use risex_state::state::{Contracts, State};
use risex_views::At;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, warn};

use crate::{
    drive::{FollowReport, Step, drive_steps},
    exact::Exact,
    monitor::{Monitor, MonitorReport},
    reducer::Reducer,
    sealed::{Progress, ToSealed},
    status::{Status, Ticked, marks},
};

/// The pending side, from the snapshot the run started at to the end of the run.
pub(crate) struct PendingSide {
    /// The pending state.
    pub(crate) reducer: Reducer,
    /// Started on `reducer`'s state, when the run has one.
    pub(crate) monitor: Option<Monitor>,
    /// To the sealed side.
    pub(crate) to: mpsc::Sender<ToSealed>,
    /// How far the sealed side's checks have come.
    pub(crate) progress: Arc<Progress>,
    /// Sets the marks a shred's storage words settle, when the run has the layout files.
    pub(crate) exact: Option<Exact>,
    /// Where the copy of what only this side owns is left at the status tick; none without `--metrics`.
    pub(crate) status: Option<Arc<Status>>,
}

/// How the pending side ended.
pub(crate) struct PendingEnd {
    pub(crate) followed: FollowReport,
    /// The pending state.
    pub(crate) reducer: Reducer,
    /// Reducer errors of the pending state: transactions a shred carried and pending could not apply.
    pub(crate) pending_errors: u64,
    pub(crate) monitor: Option<MonitorReport>,
    /// Marks settled from storage and marks left, when the run had the layout files.
    pub(crate) exact: Option<Exact>,
    /// The most messages that waited for the sealed side when one more was sent.
    pub(crate) sealed_backlog_max: u64,
}

impl PendingSide {
    /// Follows the chain from `start` (see [`drive`]) until `stop` and the drain, or until the sealed side
    /// ended the run. Dropping the sender at the end is how the sealed side learns that nothing more comes.
    // Eight as `drive`, whose arguments these are with the side itself.
    #[allow(clippy::too_many_arguments)]
    // The loop's one closure holds every kind of step; splitting it would move its captured state around.
    #[expect(clippy::too_many_lines)]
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
            progress,
            mut exact,
            status: readers,
        } = self;
        let contracts = reducer.state.contracts();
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
        let live = monitor.as_ref().map(Monitor::live);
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
                        let (markets, markets_without_mark) = marks(&reducer.state);
                        readers.tick(Ticked {
                            at: Instant::now(),
                            drive: *drive,
                            sealed_backlog: to.max_capacity() - to.capacity(),
                            sealed_backlog_max,
                            pending_errors,
                            markets,
                            markets_without_mark,
                            monitor_dead: monitor.as_ref().and_then(Monitor::dead),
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
                        monitor.before_tx(&reducer.state, *block);
                    }
                    let before = reducer.errors;
                    reducer.apply(*block, *timestamp, tx);
                    Exact::at_shred_end(exact.as_mut(), &mut reducer, storage.as_ref());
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
                        log_errors(&reducer, failed, *block, tx.tx_hash, &mut warned_block);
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
                        // Before the settling: a doubt is not settled by a step that can read a cause the
                        // run went on past. The monitor keeps the cause: a rollback restores a state it
                        // condemned.
                        if let Some((block, tx)) = progress.condemned() {
                            monitor.condemned(At { block, tx });
                        }
                        time_moved(monitor, &reducer.state, block.number, progress.cleared());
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
                    if restore(&mut reducer, &to, contracts).await.is_break() {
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
                        monitor.rolled_back(&reducer.state, at);
                    }
                }
            }
            if let Some(shard) = monitor.as_ref().and_then(Monitor::dead) {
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
            on_item,
        )
        .await?;
        if followed.unsealed.is_none() {
            followed.unsealed = hurried.map(|number| (number, number));
        }
        let monitor = monitor.map(|monitor| {
            let incomplete = !monitor.may_publish();
            finish_monitor(monitor, &reducer.state, &progress, incomplete)
        });
        if let Some(shard) = dead_shard {
            eyre::bail!("monitor shard {shard} ended: its verdicts stopped");
        }
        Ok(PendingEnd {
            followed,
            reducer,
            pending_errors,
            monitor,
            exact,
            sealed_backlog_max,
        })
    }
}

/// Replaces `reducer`, which a rollback rejects, by the sealed side's copy of its state at the block before
/// the rollback: behind every block sent before it. The old state goes to the sealed side, which frees it
/// there and not here; an empty state stands in for it meanwhile. `Break` when the sealed side ended, and
/// `reducer` is then not pending's current state: the empty stand-in when the copy never came, or the state
/// the orderer rejected when the request was refused.
async fn restore(
    reducer: &mut Reducer,
    to: &mpsc::Sender<ToSealed>,
    contracts: Contracts,
) -> ControlFlow<()> {
    let (answer, copy) = oneshot::channel();
    let old = Box::new(std::mem::replace(
        reducer,
        Reducer::new(State::new(contracts)),
    ));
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
fn time_moved(monitor: &mut Monitor, state: &State, block: u64, cleared: u64) {
    monitor.time_moved(state, At { block, tx: 0 });
    monitor.sealed_through(block, cleared);
}

/// Counts how many messages wait for the sealed side, and warns once per episode that the queue is full: a
/// full queue stops the pending loop until the sealed side takes a block.
fn note_backlog(to: &mpsc::Sender<ToSealed>, block: u64, max: &mut u64, was_full: &mut bool) {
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

/// Logs the `failed` newest reducer errors of the pending state, from `tx` of `block`: the first of each block
/// at `warn`, the others at `debug` (`pending_errors` counts them all). `warned` is the last block warned of.
fn log_errors(
    reducer: &Reducer,
    failed: u64,
    block: u64,
    tx: alloy::primitives::B256,
    warned: &mut Option<u64>,
) {
    let rows = &reducer.error_rows;
    let newest = rows.len() - (failed as usize).min(rows.len());
    for row in rows.iter().skip(newest) {
        if warned.replace(block) == Some(block) {
            debug!(block, %tx, error = %row.error, "reducer error on the pending state");
        } else {
            warn!(block, %tx, error = %row.error, "reducer error on the pending state (the rest of the block's are counted)");
        }
    }
}

/// Ends the monitor on the pending `state`. Notes can remain only when the loop broke off between two
/// transactions of a step: they are of transactions applied to a state that stands, so their verdicts are
/// published as any. If the sealed side ended the run on a cause, pending may have seen nothing wrong, or
/// ahead of the sealed side's check: the state is not to be trusted from there, and nothing will settle it.
fn finish_monitor(
    mut monitor: Monitor,
    state: &State,
    progress: &Progress,
    rollback_incomplete: bool,
) -> MonitorReport {
    // Not after a rollback that did not complete: `state` is then not pending's (see `restore`) and what is
    // noted is dropped, not published from it.
    if !rollback_incomplete {
        monitor.flush(state);
    }
    if let Some((block, tx)) = progress.stopped() {
        monitor.stopped(At { block, tx });
    }
    monitor.finish()
}

/// Runs the pending side on a thread named "pending" with a current-thread runtime (`enable_all`), and
/// resolves when the thread ends. A panic there is an error here.
///
/// `stop` and `hurry` are the run's signals sent across (see [`forward`]); a sender dropped unsent is no
/// signal. The sealed fetch runs on `fetch_on`, never on this thread (see [`drive`]).
// Eight as `PendingSide::run`, whose arguments these are.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_thread<B: BlockSource + Send + 'static>(
    side: PendingSide,
    start: u64,
    shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    fetch_on: tokio::runtime::Handle,
    stop: oneshot::Receiver<()>,
    hurry: oneshot::Receiver<()>,
) -> impl Future<Output = eyre::Result<PendingEnd>> {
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

    use alloy::{
        primitives::{Address, B256, Log, U256},
        sol_types::SolEvent,
    };
    use risex_abi::RisexEvents::DepositedCollateral;
    use risex_order::Apply;
    use risex_source::TxLogs;
    use risex_state::state::{Contracts, State};

    use super::{At, PendingSide, Progress, finish_monitor, on_own_thread};
    use crate::{
        monitor::{Monitor, MonitorOptions},
        reducer::Reducer,
    };

    const ALICE: Address = Address::repeat_byte(0xaa);
    const TOKEN: Address = Address::repeat_byte(0x70);
    const CM: Address = Address::repeat_byte(3);

    /// Alice (user 9) deposits 5 tokens: the transaction a monitor notes and has not published.
    fn noted() -> (Reducer, Monitor) {
        let contract = Address::repeat_byte;
        let mut state = State::new(Contracts {
            perps_manager: contract(1),
            orders_manager: contract(2),
            collateral_manager: CM,
            fee_manager: contract(4),
            funding: contract(5),
            account_registry: contract(6),
            oracle: contract(7),
            stork: contract(8),
        });
        state.register(ALICE, 9);
        state.set_token_decimals(TOKEN, 6);
        let options = MonitorOptions {
            shards: 1,
            wake: true,
            queue: 64,
            shard_queue: 1_024,
            batch: 32,
            out: None,
            hold: None,
            shard_hold: None,
            feed: None,
        };
        let mut reducer = Reducer::new(state);
        let mut monitor = Monitor::start(&options, &mut reducer.state).unwrap();
        let event = DepositedCollateral {
            payer: ALICE,
            receiver: ALICE,
            token: TOKEN,
            amount: U256::from(5_000_000),
        };
        let tx = TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(1),
            from: Default::default(),
            first_log_index: 0,
            logs: vec![Log {
                address: CM,
                data: event.encode_log_data(),
            }],
        };
        reducer.apply(100, 1_000, &tx);
        let at = At { block: 100, tx: 0 };
        monitor.note_tx(&mut reducer.state, false, at, None);
        assert_eq!(monitor.pending_notes(), 1);
        (reducer, monitor)
    }

    /// A rollback the sealed side never answered leaves the loop with notes outstanding and a stand-in for
    /// pending's state: nothing noted is published from it (its accounts would be records of an empty state),
    /// and the doubt the sealed side's stop leaves is still told.
    #[test]
    fn nothing_noted_is_published_after_a_rollback_that_did_not_complete() {
        let progress = Progress::new(99);
        progress.stop_at(101, 0);
        let (reducer, monitor) = noted();
        let report = finish_monitor(monitor, &reducer.state, &progress, true);
        assert_eq!(report.flushes, 0, "{report:?}");
        assert_eq!(report.suspect_periods, 1, "{report:?}");
        // What a loop that was not interrupted does: the noted accounts are published.
        let (reducer, monitor) = noted();
        let report = finish_monitor(monitor, &reducer.state, &Progress::new(99), false);
        assert_eq!(report.flushes, 1, "{report:?}");
    }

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

    /// Blocks that are all there, without transactions.
    struct EmptyBlocks;

    impl risex_source::BlockSource for EmptyBlocks {
        async fn block(
            &mut self,
            number: u64,
        ) -> Result<risex_source::Block, risex_source::SourceError> {
            Ok(risex_source::Block {
                parent_hash: None,
                number,
                hash: B256::repeat_byte(number as u8),
                timestamp: 1_000 + number,
                txs: Vec::new(),
            })
        }
    }

    /// The sealed side takes nothing, as one stuck for ever: the channel to it fills, and a pending side that
    /// waits on it past a stop and a hurry would hold the run. The hurry ends it, and the block it could not
    /// hand over is reported unsealed.
    #[tokio::test(start_paused = true)]
    async fn a_hurry_ends_a_wait_on_a_sealed_side_that_takes_nothing() {
        let contract = Address::repeat_byte;
        let state = State::new(Contracts {
            perps_manager: contract(1),
            orders_manager: contract(2),
            collateral_manager: CM,
            fee_manager: contract(4),
            funding: contract(5),
            account_registry: contract(6),
            oracle: contract(7),
            stork: contract(8),
        });
        let (to, _held) = tokio::sync::mpsc::channel(1);
        let side = PendingSide {
            reducer: Reducer::new(state),
            monitor: None,
            to,
            progress: std::sync::Arc::new(Progress::new(99)),
            exact: None,
            status: None,
        };
        let (_shreds_to, shreds) = tokio::sync::mpsc::channel(1);
        let handle = tokio::runtime::Handle::current();
        let run = side.run(
            100,
            shreds,
            EmptyBlocks,
            std::time::Duration::from_millis(10),
            &handle,
            tokio::time::sleep(std::time::Duration::from_secs(1)),
            tokio::time::sleep(std::time::Duration::from_secs(2)),
        );
        let ended = tokio::time::timeout(std::time::Duration::from_secs(10), run).await;
        let end = ended
            .expect("the run is held by a sealed side that takes nothing")
            .unwrap();
        assert!(
            end.followed.unsealed.is_some(),
            "{:?}",
            end.followed.unsealed
        );
    }
}
