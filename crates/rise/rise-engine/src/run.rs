//! Runs the reducer live: a snapshot is loaded into a pending and a sealed state, the blocks since the
//! snapshot are caught up from their receipts, and from the live tip on shreds feed the pending state.
//!
//! A state that can no longer be trusted is not followed further and not saved: by default the run stops
//! on the first reducer error of the sealed side, on a log of one of the dapp's own contracts that does not decode (how
//! a contract upgrade shows), and on whatever else the dapp's `Glue::causes` names. Re-seeding
//! is a fresh bootstrap by whoever supervises the process. [`OnError::Continue`] records and goes on,
//! for a verification run that has to see everything that goes wrong.

use std::{future::Future, sync::Arc};

use crate::start::{Start, StartFrom};
use crate::{glue::Glue, host::Host, phase::Event, progress::Progress};
use alloy::primitives::B256;
use eyre::{WrapErr, ensure};
use rise_log::{LogHandle, LogStats};
use rise_plugin::Dapp;
use rise_source::{BlockSource, shred::StreamItem};
use rise_store::Header;
use tokio::sync::{mpsc, oneshot};
use tracing::{error, info};

pub use crate::options::{OnError, ReportOf, RunOptions, RunPaths, RunReport};
use crate::{
    drive::block_in_time,
    pending::{PendingEnd, PendingSide, forward, on_thread},
    sealed::{SealedEnd, SealedSide},
    status::Status,
};

/// The checks before the start: the start state (`header`, which came from `from`) is of the endpoint's chain, the
/// sealed queue can hold a block, and the endpoint's hash of the state's block is the state's. Returns the first block
/// to follow. It says where the state came from: a state the log gave is no snapshot file to look at.
async fn check_start(
    options: &RunOptions,
    (header, from): (&Header, StartFrom),
    sealed: &mut impl BlockSource,
) -> eyre::Result<u64> {
    ensure!(
        header.chain_id == options.chain_id,
        "{from} is of chain {}, the endpoint serves chain {}",
        header.chain_id,
        options.chain_id
    );
    ensure!(
        options.sealed_queue > 0,
        "the sealed queue must hold a block"
    );
    let at_snapshot = block_in_time(sealed, header.block)
        .await
        .wrap_err_with(|| format!("fetching block {} of {from}", header.block))?;
    ensure!(
        at_snapshot.hash == header.block_hash,
        "{from} is of block {} with hash {}, the endpoint has {} there",
        header.block,
        header.block_hash,
        at_snapshot.hash
    );
    let start = header.block + 1;
    info!(%from, block = header.block, start, "running from the start state");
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
pub async fn run<D: Dapp, G: Glue<D>, B: BlockSource + Send + 'static>(
    paths: &RunPaths,
    options: &RunOptions,
    start: Start<D::State>,
    shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    glue: Arc<G>,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    log: Option<LogHandle>,
) -> eyre::Result<ReportOf<D, G>> {
    run_with_status(
        paths, options, start, shreds, sealed, glue, stop, hurry, log, None,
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
pub async fn run_with_status<D: Dapp, G: Glue<D>, B: BlockSource + Send + 'static>(
    paths: &RunPaths,
    options: &RunOptions,
    start: Start<D::State>,
    shreds: mpsc::Receiver<StreamItem>,
    mut sealed: B,
    glue: Arc<G>,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    log: Option<LogHandle>,
    status: Option<Arc<Status>>,
) -> eyre::Result<ReportOf<D, G>> {
    let Start {
        header,
        state,
        from,
        replayed: _,
    } = start;
    // First, so that the status says the run is starting while the start state is checked against the endpoint.
    let progress = Arc::new(Progress::new(header.block));
    if let Some(status) = &status {
        status.attach(Arc::clone(&progress));
    }
    let start = check_start(options, (&header, from), &mut sealed).await?;
    progress.phase().apply(Event::Started);
    let sealed_state = D::new(state);
    let mut pending_state = sealed_state.clone();
    let plugins = glue.begin(&mut pending_state, &sealed_state)?;
    let host = plugins
        .map(|mut plugins| {
            plugins.options.block = header.block;
            Host::start(plugins.hosted, &plugins.options, &mut pending_state)
        })
        .transpose()?;
    let (to, from) = mpsc::channel(options.sealed_queue);
    let feeds = host.as_ref().map(Host::full_feeds).unwrap_or_default();
    if let (Some(status), Some(host)) = (&status, &host) {
        status.attach_live(host.live());
    }
    if let Some(status) = &status {
        status.attach_gauges(glue.gauges());
    }
    let pending = PendingSide {
        reducer: pending_state,
        host,
        glue: Arc::clone(&glue),
        to,
        progress: Arc::clone(&progress),
        status: status.clone(),
    };
    let log_ref = log.as_ref();
    let side = SealedSide::new(
        sealed_state,
        Arc::clone(&glue),
        paths,
        options,
        log_ref,
        header,
        Arc::clone(&progress),
    )
    .with_status(status.clone())
    .with_feed_full(feeds);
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

    fill_report::<D, G>(&mut report, pending, &sealed, &glue, end.0);
    // Read once, at the end: `ok`, the exit code and the snapshot rule all read this field, whatever cause (a
    // dapp's too) the run went past.
    report.condemned = progress.condemned();
    // After a stop cause no snapshot is written, and blocks unsealed are no news: the cause is the news.
    if let (Some((first, last)), None) = (report.unsealed, &report.stopped_on) {
        error!(
            first,
            last,
            sealed = end.0,
            "the drain ended with blocks unsealed: the snapshot is of the last sealed block"
        );
    }

    let phase = progress.phase().apply(Event::Finished(report.exit()));
    info!(
        ?phase,
        blocks = report.blocks,
        end_block = end.0,
        "the run ended"
    );

    write_outputs::<D, G>(paths, options, &report, &sealed, &glue, end)?;
    Ok(report)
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
fn fill_report<D: Dapp, G: Glue<D>>(
    report: &mut ReportOf<D, G>,
    pending: PendingEnd<D>,
    sealed: &D,
    glue: &G,
    end_block: u64,
) {
    report.end_block = end_block;
    report.take_followed(pending.followed);
    report.pending_errors = pending.pending_errors;
    report.dapp = glue.report(&pending.reducer, sealed);
    report.host = pending.host;
    report.sealed_backlog_max = pending.sealed_backlog_max;
    report.states_equal = pending.reducer.state() == sealed.state();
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

/// What the sealed side ended with, or the error a panic in it is: the pending side and the log writer are
/// then ended and finished like on any error, and the panic does not unwind through the run.
async fn guarded<D: Dapp, G: Glue<D>>(
    sealed: impl Future<Output = SealedEnd<D, G>>,
) -> eyre::Result<SealedEnd<D, G>> {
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

/// Writes the dapp's rows, and the sealed state as the run's snapshot unless the run ended on a cause or went
/// on past one. `end` is the block, hash and timestamp the state is as of.
fn write_outputs<D: Dapp, G: Glue<D>>(
    paths: &RunPaths,
    options: &RunOptions,
    report: &ReportOf<D, G>,
    sealed: &D,
    glue: &G,
    end: (u64, B256, u64),
) -> eyre::Result<()> {
    std::fs::create_dir_all(&paths.out)
        .wrap_err_with(|| format!("creating {}", paths.out.display()))?;
    glue.rows(sealed, &paths.out)?;
    // A state that ended the run is not one to start from: the last good snapshot stays. The chain is the
    // snapshot's, checked at the start.
    if report.stopped_on.is_none() && report.condemned.is_none() {
        rise_store::write(
            &paths.out_snapshot,
            &D::reducer_version(),
            options.chain_id,
            end.0,
            end.1,
            end.2,
            sealed.state(),
        )?;
    }
    Ok(())
}
