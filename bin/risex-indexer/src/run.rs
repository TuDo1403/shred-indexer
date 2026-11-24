//! Runs the reducer live: a snapshot is loaded into a pending and a sealed state, the blocks since the
//! snapshot are caught up from their receipts, and from the live tip on shreds feed the pending state.
//!
//! A state that can no longer be trusted is not followed further and not saved: by default the run stops
//! on the first reducer error of the sealed side, on a log of a tracked contract that does not decode (how
//! a contract upgrade shows), and on a market opened on a grid the order book does not store. Re-seeding
//! is a fresh bootstrap by whoever supervises the process. [`OnError::Continue`] records and goes on,
//! for a verification run that has to see everything that goes wrong.

use std::{future::Future, path::Path, sync::Arc};

use alloy::primitives::B256;
use eyre::{WrapErr, ensure};
use rise_engine::progress::Progress;
use rise_log::{LogHandle, LogStats};
use rise_source::{BlockSource, shred::StreamItem};
use rise_store::Header;
use risex_dapp::{Exact, Risex, write_jsonl};
use tokio::sync::{mpsc, oneshot};
use tracing::{error, info};

pub use crate::options::{
    BookConfigs, ExactFiles, OnError, RunOptions, RunPaths, RunReport, Stopped,
};
use crate::{
    drive::block_in_time,
    monitor::Monitor,
    pending::{PendingEnd, PendingSide, forward, on_thread},
    sealed::{SealedEnd, SealedSide},
    start::Start,
    status::Status,
};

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
    sealed: B,
    books: &impl BookConfigs,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    log: Option<LogHandle>,
) -> eyre::Result<RunReport> {
    run_with_status(
        paths, options, start, shreds, sealed, books, stop, hurry, log, None,
    )
    .await
}

/// [`run`], with the run's figures readable through `status` while it goes on. With `None` it is `run`.
// Ten as `run`, and the status.
#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "one run, start to report: both sides, joined"
)]
pub async fn run_with_status<B: BlockSource + Send + 'static>(
    paths: &RunPaths,
    options: &RunOptions,
    start: Start,
    shreds: mpsc::Receiver<StreamItem>,
    mut sealed: B,
    books: &impl BookConfigs,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    log: Option<LogHandle>,
    status: Option<Arc<Status>>,
) -> eyre::Result<RunReport> {
    let Start {
        header,
        state,
        from: _,
        replayed: _,
    } = start;
    let start = check_start(options, &header, &mut sealed).await?;
    let sealed_state = Risex::new(state);
    let mut pending_state = sealed_state.clone();
    let monitor = options
        .monitor
        .as_ref()
        .map(|monitor| Monitor::start(monitor, &mut pending_state.state))
        .transpose()?;
    let (to, from) = mpsc::channel(options.sealed_queue);
    let ring = feed_ring(options, monitor.as_ref());
    let progress = Arc::new(Progress::new(header.block));
    if let Some(status) = &status {
        status.attach(
            Arc::clone(&progress),
            monitor.as_ref().map(Monitor::live),
            risex_state::CONTRACTS_TAG,
        );
    }
    // What a shred's words cannot say, the state remembers: the gaps a mark made it forget.
    pending_state
        .state
        .report_forgotten(options.exact.is_some());
    // Only the pending side settles from a shred's words: the sealed side reads the node's storage.
    pending_state.exact = load_exact(options, pending_state.state.contracts())?;
    let pending = PendingSide {
        reducer: pending_state,
        monitor,
        to,
        progress: Arc::clone(&progress),
        status: status.clone(),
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
    )
    .with_status(status.clone())
    .with_feed_full(ring);
    let fetch_on = tokio::runtime::Handle::current();
    let both = async {
        if options.pending_thread {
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
        }
    };
    // The event log's counters are read where the handle is, on this task, every few seconds.
    let (pending, sealed_end) = tokio::select! {
        both = both => both,
        never = publish_log(status.as_deref(), log_ref) => match never {},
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

    fill_report(&mut report, pending, &sealed, end.0);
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

/// The ring's path and run, for the full set the sealed side writes beside it.
fn feed_ring<'a>(options: &'a RunOptions, monitor: Option<&Monitor>) -> Option<(&'a Path, u64)> {
    let (path, _) = options.monitor.as_ref()?.feed.as_ref()?;
    Some((path.as_path(), monitor?.feed_run()?))
}

/// Hands the event log's counters to `status` every five seconds, for as long as it is polled. Never resolves.
async fn publish_log(status: Option<&Status>, log: Option<&LogHandle>) -> std::convert::Infallible {
    let (Some(status), Some(log)) = (status, log) else {
        std::future::pending().await
    };
    loop {
        status.set_log(log.stats());
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

/// The sealed side's report with what the pending side ended with, and the end block.
fn fill_report(report: &mut RunReport, pending: PendingEnd, sealed: &Risex, end_block: u64) {
    report.end_block = end_block;
    report.take_followed(pending.followed);
    report.pending_errors = pending.pending_errors;
    if let Some(exact) = &pending.reducer.exact {
        report.exact_patched = exact.patched;
        report.exact_unpatched = exact.unpatched;
        report.exact_from_prior = exact.from_prior;
    }
    report.monitor = pending.monitor;
    report.sealed_backlog_max = pending.sealed_backlog_max;
    report.reducer_errors = sealed.errors;
    report.inexact.clone_from(&sealed.inexact_counts);
    report.states_equal = pending.reducer.state == sealed.state;
}

/// Writes the run's report, as the JSON printed on stdout or `{"error": ...}` when the run ended in an error, to
/// `<out>/report.json`. Best effort: the run's own result and exit code do not depend on it, so a failure is a
/// warning. A report of a run that ended in an error holds that error only: the sealed side's report is
/// not handed back with it.
pub fn write_report_file(out: &std::path::Path, json: &str) {
    let written =
        std::fs::create_dir_all(out).and_then(|()| std::fs::write(out.join("report.json"), json));
    if let Err(error) = written {
        tracing::warn!(%error, out = %out.display(), "the report could not be written");
    }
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
    sealed: &Risex,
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
        rise_store::write(
            &paths.out_snapshot,
            &risex_state::reducer_version(),
            options.chain_id,
            end.0,
            end.1,
            end.2,
            &sealed.state,
        )?;
    }
    Ok(())
}
