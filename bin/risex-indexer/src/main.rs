//! RISEx perps local-state indexer.

/// Parsing blocks and frames allocates heavily; mimalloc is faster at it than the system allocator and
/// uses less memory (`docs/audit/2026-11-build-and-profile.md`). Set here and not in a library crate, so
/// a consumer of the libraries keeps its own.
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::{
    path::{Path, PathBuf},
    pin::Pin,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use alloy::providers::{Provider, RootProvider};
use clap::{Args, Parser, Subcommand};
use eyre::{WrapErr, bail};
use risex_config::{Emitters, Versions};
use risex_indexer::{
    books::OrderBook,
    monitor::MonitorOptions,
    run::{OnError, RunOptions},
    scan::{ScanArgs, scan},
    start::choose_start,
};
use risex_source::{
    BlockSource, RpcSource, SourceError,
    shred::{StreamConfig, StreamStats, run_stream_with_stats},
};
use tokio::sync::{mpsc, watch};
use tracing::info;
use url::Url;

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Decode every log in a block range and report coverage. Exits 1 if a tracked contract emitted a log
    /// that does not decode.
    Scan(ScanArgs),
    /// Follow the chain live: apply shreds to a pending state as they arrive and check every block against
    /// its sealed receipts. Prints a JSON report. Exits 1 if pending ever differed from a block sealed from
    /// shreds, or from the sealed state at the end.
    Follow(FollowArgs),
    /// Run the reducer live from a snapshot: catch up from receipts, follow shreds, and write the sealed
    /// state as a snapshot every `--snapshot-every` blocks and at the end. Stops on Ctrl-C or SIGTERM;
    /// a second one ends the wait for unsealed blocks. Prints a JSON report. Exits 2, without writing the
    /// state, when the sealed state could no longer be trusted (see `--on-error`); 3 when blocks pending
    /// held had not sealed at the end (the state written is the last sealed one); 1 if errors were
    /// recorded, pending differed from the sealed state at the end, the run stopped before a block
    /// sealed from shreds, or the shred stream was lost.
    Run(RunArgs),
    /// Fill the event log from an archive node, newest gap first, as whole sealed segments. Never touches
    /// `open.rxl`. Prints a JSON report. Exits 1 if a segment could not be fetched.
    Backfill(BackfillArgs),
    /// Keep the index store under `<log>/index` up to date with the log's sealed segments: an account's
    /// transactions, transactions by hash, the blocks of each event kind. Never writes the log. Prints a
    /// JSON report. Exits 1 if it could not read the log or write the store.
    Index(IndexArgs),
}

#[derive(Debug, Args)]
struct IndexArgs {
    /// The log directory.
    #[arg(long)]
    log: PathBuf,
    /// One pass over what the index lacks, then exit. Otherwise the log is listed again `--idle` seconds
    /// after a pass, until SIGTERM.
    #[arg(long)]
    once: bool,
    /// Seconds a standing builder waits between passes.
    #[arg(long, default_value_t = 60)]
    idle: u64,
    /// Also write the JSON report to this file.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct BackfillArgs {
    /// Config file naming the chain and the tracked contracts.
    #[arg(long)]
    config: PathBuf,
    /// The contract versions file: from which block which tracked list applies. A block it does not cover
    /// is not fetched.
    #[arg(long, default_value = "config/versions.toml")]
    versions: PathBuf,
    /// The log directory, created if missing.
    #[arg(long)]
    log: PathBuf,
    /// The archive node's JSON-RPC endpoint.
    #[arg(long)]
    rpc: Url,
    /// The lowest block fetched. Default: the first entry of the versions file.
    #[arg(long)]
    floor: Option<u64>,
    /// The highest block fetched. Default: the last block the log holds; an empty log needs it.
    #[arg(long)]
    ceiling: Option<u64>,
    /// Blocks fetched at once within a segment.
    #[arg(long, default_value_t = 32)]
    concurrency: usize,
    /// The most blocks in a segment.
    #[arg(long, default_value_t = 1_000, value_parser = clap::value_parser!(u64).range(1..))]
    segment_blocks: u64,
    /// One pass over what is missing, then exit. Otherwise the log is listed again `--idle` seconds after a
    /// pass that wrote nothing, until SIGTERM.
    #[arg(long)]
    once: bool,
    /// Seconds a standing backfill waits after a pass that wrote nothing.
    #[arg(long, default_value_t = 60)]
    idle: u64,
    /// Also write the JSON report to this file.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Instead of fetching, replay the log from its anchors, write a history snapshot every
    /// `--history-every` blocks and confirm the grid of every market a block opens against the node at that
    /// block. Exits 1 if a range stopped.
    #[arg(long)]
    replay: bool,
    /// Blocks between the history snapshots of `--replay`.
    #[arg(long, default_value_t = 3_600)]
    history_every: u64,
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Config file naming the chain the endpoints must serve.
    #[arg(long)]
    config: PathBuf,
    /// The indexer's own snapshot to start from. Without it, `--log` must be given and the run starts
    /// from the newest state the event log can reach. With both, the newer of the two is taken.
    #[arg(long, required_unless_present = "log")]
    snapshot: Option<PathBuf>,
    /// WebSocket endpoint serving the `shreds` subscription.
    #[arg(long)]
    ws: Url,
    /// JSON-RPC endpoint serving sealed blocks.
    #[arg(long)]
    rpc: Url,
    /// Stop after this many seconds. Without it, runs until Ctrl-C.
    #[arg(long)]
    seconds: Option<u64>,
    /// Where the sealed state is written as a snapshot at the end.
    #[arg(long)]
    out_snapshot: PathBuf,
    /// Directory for `errors.jsonl` and `inexact.jsonl`.
    #[arg(long)]
    out: PathBuf,
    /// What a reducer error on the sealed state, an undecodable log of a tracked contract or an
    /// unconfirmed grid of a new market does: `stop` ends the run with exit code 2 and writes no
    /// snapshot, `continue` records it and goes on.
    #[arg(long, value_enum, default_value_t)]
    on_error: OnError,
    /// Also write the sealed state to `--out-snapshot` every this many sealed blocks while running, so
    /// that a process that dies leaves a recent snapshot. 0 writes it at the end only.
    #[arg(long, default_value_t = 600)]
    snapshot_every: u64,
    /// With `--log`, also write the sealed state as a history snapshot into the log directory every this
    /// many sealed blocks (at every block whose number is a multiple of it). 0 writes none.
    #[arg(long, default_value_t = 3_600)]
    history_every: u64,
    /// Also keep the logs of the tracked contracts of every sealed block in an append-only event log in
    /// this directory (created if missing; an existing one must be of the same chain and contracts). The
    /// loop never waits for it: a block it cannot take leaves a gap, counted in the report.
    #[arg(long)]
    log: Option<PathBuf>,
    /// The contract versions file; the log's header comes from its newest entry.
    #[arg(long, default_value = "config/versions.toml")]
    versions: PathBuf,
    /// Blocks in each sealed segment of the log.
    #[arg(long, default_value_t = 1_000, value_parser = clap::value_parser!(u64).range(1..))]
    log_segment_blocks: u64,
    /// Blocks the log writer's queue holds before the loop drops one instead of waiting. The queue is
    /// allocated whole at the start.
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..=100_000))]
    log_queue: u64,
    /// Keep the set of liquidatable accounts current on the pending state and tell a consumer that logs
    /// what changes. The loop never waits for it.
    #[arg(long)]
    monitor: bool,
    /// With `--monitor`, how many shards the accounts are split into.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=256))]
    shards: u64,
    /// With `--monitor`, check every holder of a market when its mark moves, not only the accounts the move can
    /// have changed. Slower, with the same units: for comparing.
    #[arg(long)]
    monitor_no_wake: bool,
    /// With `--monitor`, how many messages the consumer's queue holds before the loop drops one.
    #[arg(long, default_value_t = 1_024, value_parser = clap::value_parser!(u64).range(1..=1_000_000))]
    monitor_queue: u64,
    /// With `--monitor`, where the consumer writes the changes, one JSON line each.
    #[arg(long)]
    monitor_out: Option<PathBuf>,
    /// With `--monitor`, how many transactions are noted before the accounts they touched are folded, once
    /// each. One folds after every transaction. The loop also folds when no more transactions are ready,
    /// before a seal, before a rollback and before the block's time moves.
    #[arg(long, default_value_t = 32, value_parser = clap::value_parser!(u64).range(1..=100_000))]
    monitor_batch: u64,
}

#[derive(Debug, Args)]
struct FollowArgs {
    /// Config file naming the chain the endpoints must serve.
    #[arg(long)]
    config: PathBuf,
    /// WebSocket endpoint serving the `shreds` subscription.
    #[arg(long)]
    ws: Url,
    /// JSON-RPC endpoint serving sealed blocks.
    #[arg(long)]
    rpc: Url,
    /// Stop after this many seconds. Without it, runs until Ctrl-C.
    #[arg(long)]
    seconds: Option<u64>,
    /// Also write the JSON report to this file.
    #[arg(long)]
    out: Option<PathBuf>,
}

/// Sealed blocks fetched at once while a run catches up from its snapshot.
const CATCH_UP_FETCHES: usize = 16;

/// How long the backfill waits for one block from the archive node before it counts as a failed try.
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(60);

/// How often the next sealed block is asked for while the node does not have it yet.
const SEALED_POLL: Duration = Duration::from_millis(200);

/// Messages the pending side may send ahead of the sealed side before it waits: sealed blocks, mostly.
const SEALED_QUEUE: usize = 1_024;

/// A provider for `rpc`, after checking that it serves the chain the config is for, and that config's
/// contracts.
async fn provider_of(
    config: &std::path::Path,
    rpc: &Url,
) -> eyre::Result<(RootProvider, Emitters)> {
    let emitters = Emitters::load(config)?;
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(rpc.clone());
    let chain_id = provider.get_chain_id().await.wrap_err("eth_chainId")?;
    if chain_id != emitters.chain_id() {
        bail!(
            "{rpc} serves chain {chain_id}, the config is for chain {}",
            emitters.chain_id()
        );
    }
    Ok((provider, emitters))
}

/// Counts the reasons to stop: the time limit `seconds` from now, and every Ctrl-C and SIGTERM. One
/// asks the run to stop; a second, to stop waiting for the blocks pending holds.
fn signals(seconds: Option<u64>) -> eyre::Result<watch::Receiver<u32>> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .wrap_err("installing the SIGTERM handler")?;
    let (count, counted) = watch::channel(0u32);
    tokio::spawn(async move {
        // With no limit the deadline is far enough away to never fire.
        let deadline = tokio::time::sleep(Duration::from_secs(seconds.unwrap_or(u64::MAX / 4)));
        tokio::pin!(deadline);
        let mut expired = false;
        loop {
            tokio::select! {
                () = &mut deadline, if !expired => expired = true,
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            count.send_modify(|n| *n += 1);
        }
    });
    Ok(counted)
}

/// Resolves once `signals` has counted `n` reasons to stop.
async fn counted(mut signals: watch::Receiver<u32>, n: u32) {
    // The counting task never ends; if it did, stopping is the safe answer.
    let _ = signals.wait_for(|count| *count >= n).await;
}

/// The future that stops the shred stream. Boxed: `impl Trait` is not allowed in the return type of an
/// `FnOnce` bound. Once per run.
type Close = Pin<Box<dyn Future<Output = ()>>>;

/// A started shred stream: its receiver and the future that stops it.
type Started = (mpsc::Receiver<risex_source::shred::StreamItem>, Close);

/// Builds the stop signals (see [`signals`]): the first future asks the run to stop, the second to stop
/// waiting. The first value is called once, on the runtime that reads the stream (the pending thread in a
/// run): it starts the shred stream and returns its receiver and a future that stops it and logs what it
/// dropped, to be awaited on that runtime; `stats` then holds the stream's final counters.
fn live(
    ws: Url,
    seconds: Option<u64>,
    stats: Arc<StreamStats>,
) -> eyre::Result<(
    impl FnOnce() -> Started + Send + 'static,
    impl Future<Output = ()>,
    impl Future<Output = ()>,
)> {
    let signals = signals(seconds)?;
    let shreds = move || {
        // Sized for a burst: a full channel delays the stream task and with it the receive times of shreds.
        let (items_tx, items) = mpsc::channel(4096);
        let (stop_tx, stop_rx) = watch::channel(false);
        // `run` and `follow` read a shred's transactions only.
        let config = StreamConfig {
            skip_state_changes: true,
            ..StreamConfig::new(ws)
        };
        let stream = tokio::spawn(run_stream_with_stats(
            config,
            items_tx,
            stop_rx,
            Arc::clone(&stats),
        ));
        let close = async move {
            // Stopping is best effort: if the stream task already exited, the send has no receiver and that
            // is fine.
            let _ = stop_tx.send(true);
            let _ = stream.await;
            info!(
                malformed = stats.malformed.load(Ordering::Relaxed),
                rpc_errors = stats.rpc_errors.load(Ordering::Relaxed),
                "shred stream frames that were not shreds"
            );
        };
        (items, Box::pin(close) as Close)
    };
    Ok((shreds, counted(signals.clone(), 1), counted(signals, 2)))
}

async fn run(args: RunArgs) -> eyre::Result<ExitCode> {
    let (provider, emitters) = provider_of(&args.config, &args.rpc).await?;
    let contracts = emitters.contracts()?;
    let books = OrderBook {
        provider,
        orders_manager: contracts.orders_manager,
        perps_manager: contracts.perps_manager,
    };
    // Reads and replays on a blocking thread, before the shred stream starts: an hour of log is a second.
    let start = {
        let (own, dir) = (args.snapshot, args.log.clone());
        tokio::task::spawn_blocking(move || choose_start(own.as_deref(), dir.as_deref()))
            .await
            .wrap_err("choosing the starting state")??
    };
    let paths = risex_indexer::run::RunPaths {
        out_snapshot: args.out_snapshot,
        out: args.out,
        log: args.log.clone(),
    };
    let log = args
        .log
        .map(|dir| {
            let versions = Versions::load(&args.versions, &emitters)?;
            risex_log::spawn(risex_log::WriterConfig {
                dir,
                meta: versions.meta(versions.newest(), emitters.chain_id()),
                segment_blocks: args.log_segment_blocks,
                queue: usize::try_from(args.log_queue)?,
                level: risex_log::DEFAULT_LEVEL,
            })
            .wrap_err("starting the event log")
        })
        .transpose()?;
    let options = RunOptions {
        chain_id: emitters.chain_id(),
        on_error: args.on_error,
        snapshot_every: args.snapshot_every,
        history_every: args.history_every,
        poll: SEALED_POLL,
        tracked: emitters,
        monitor: args.monitor.then(|| MonitorOptions {
            shards: usize::try_from(args.shards).unwrap_or(1),
            wake: !args.monitor_no_wake,
            queue: usize::try_from(args.monitor_queue).unwrap_or(1_024),
            shard_queue: SHARD_QUEUE,
            batch: usize::try_from(args.monitor_batch).unwrap_or(32),
            out: args.monitor_out.clone(),
            hold: None,
            shard_hold: None,
        }),
        sealed_queue: SEALED_QUEUE,
        pending_thread: true,
    };
    let stats = Arc::new(StreamStats::default());
    let (shreds, stop, hurry) = live(args.ws, args.seconds, Arc::clone(&stats))?;
    let source = risex_indexer::ahead::Ahead::new(RpcSource::new(args.rpc), CATCH_UP_FETCHES);
    let report = risex_indexer::run::run(
        &paths, &options, start, shreds, source, &books, stop, hurry, log,
    )
    .await;
    let mut report = report?;
    report.first_copies = stats.first_copies.load(Ordering::Relaxed);
    report.first_copies_differing = stats.first_copies_differing.load(Ordering::Relaxed);
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(ExitCode::from(report.exit_code()))
}

/// Prints `report` as JSON and, when `out` is given, writes the same JSON there.
fn emit_report(report: &impl serde::Serialize, out: Option<&Path>) -> eyre::Result<()> {
    let json = serde_json::to_string_pretty(report)?;
    println!("{json}");
    if let Some(path) = out {
        std::fs::write(path, &json).wrap_err_with(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// How many updates a shard thread's queue holds before the loop drops one and marks the shard behind.
const SHARD_QUEUE: usize = 65_536;

async fn backfill(args: BackfillArgs) -> eyre::Result<ExitCode> {
    // Checks that the endpoint serves the chain the config is for, once.
    let (provider, emitters) = provider_of(&args.config, &args.rpc).await?;
    if args.replay {
        let contracts = emitters.contracts()?;
        let perps_manager = contracts.perps_manager;
        let books = OrderBook {
            provider,
            orders_manager: contracts.orders_manager,
            perps_manager,
        };
        let report =
            risex_indexer::backfill::replay(&args.log, args.history_every, perps_manager, books)
                .await?;
        emit_report(&report, args.out.as_deref())?;
        return Ok(if report.stops.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    let config = risex_indexer::backfill::BackfillConfig {
        log: args.log,
        chain_id: emitters.chain_id(),
        versions: Versions::load(&args.versions, &emitters)?,
        floor: args.floor,
        ceiling: args.ceiling,
        concurrency: args.concurrency,
        segment_blocks: args.segment_blocks,
        level: risex_log::DEFAULT_LEVEL,
        once: args.once,
        idle: Duration::from_secs(args.idle),
        attempts: 5,
    };
    let source = RpcSource::new(args.rpc);
    let fetch = move |number| {
        let mut source = source.clone();
        // A request the node accepts and never answers would hold its segment for ever. The limit is
        // longer than the live loop's: a loaded archive node took up to 15 s for a page of logs.
        async move {
            tokio::time::timeout(ARCHIVE_TIMEOUT, source.block(number))
                .await
                .unwrap_or(Err(SourceError::Timeout {
                    block: number,
                    seconds: ARCHIVE_TIMEOUT.as_secs(),
                }))
        }
    };
    let stop = counted(signals(None)?, 1);
    let report = risex_indexer::backfill::run(&config, fetch, stop).await?;
    emit_report(&report, args.out.as_deref())?;
    Ok(if report.failed_segments == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

async fn follow(args: FollowArgs) -> eyre::Result<ExitCode> {
    let (provider, _) = provider_of(&args.config, &args.rpc).await?;
    // The block being built now is joined part-way, so it is applied from its receipts; shreds take over
    // from the block after it.
    let start = provider
        .get_block_number()
        .await
        .wrap_err("eth_blockNumber")?
        + 1;
    info!(start, "following");

    let stats = Arc::new(StreamStats::default());
    let (shreds, stop, _) = live(args.ws, args.seconds, Arc::clone(&stats))?;
    // `follow` reads the stream on this task: the closure is called here and the stream stopped after.
    let (items, close) = shreds();
    let report =
        risex_indexer::follow::run(start, items, RpcSource::new(args.rpc), SEALED_POLL, stop).await;
    close.await;
    let mut report = report?;
    report.first_copies = stats.first_copies.load(Ordering::Relaxed);
    report.first_copies_differing = stats.first_copies_differing.load(Ordering::Relaxed);
    emit_report(&report, args.out.as_deref())?;
    Ok(
        if report.digests_equal && report.seal_digest_mismatches == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        },
    )
}

async fn index(args: IndexArgs) -> eyre::Result<ExitCode> {
    // The build is blocking work: it runs on its own thread and looks at this flag between segments.
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let signals = signals(None)?;
    tokio::spawn(async move {
        counted(signals, 1).await;
        flag.store(true, Ordering::Relaxed);
    });
    let (log, once, idle) = (args.log, args.once, Duration::from_secs(args.idle));
    let report =
        tokio::task::spawn_blocking(move || risex_index::build::build(&log, once, idle, &stop))
            .await??;
    emit_report(&report, args.out.as_deref())?;
    Ok(ExitCode::SUCCESS)
}

#[tokio::main]
async fn main() -> eyre::Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Scan(args) => scan(args).await,
        Command::Follow(args) => follow(args).await,
        Command::Run(args) => run(args).await,
        Command::Backfill(args) => backfill(args).await,
        Command::Index(args) => index(args).await,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn sigterm_to_self() {
        let pid = std::process::id().to_string();
        let status = std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// The handler `signals` installs replaces the default action, so the signal does not end the test.
    #[tokio::test]
    async fn sigterm_stops_and_a_second_one_hurries() {
        let signals = signals(None).unwrap();
        let (stop, hurry) = (counted(signals.clone(), 1), counted(signals, 2));
        tokio::pin!(stop, hurry);
        let soon = Duration::from_millis(50);
        let patient = Duration::from_secs(5);
        assert!(tokio::time::timeout(soon, &mut stop).await.is_err());
        sigterm_to_self();
        tokio::time::timeout(patient, &mut stop).await.unwrap();
        assert!(tokio::time::timeout(soon, &mut hurry).await.is_err());
        sigterm_to_self();
        tokio::time::timeout(patient, &mut hurry).await.unwrap();
    }

    #[tokio::test]
    async fn the_time_limit_stops_and_does_not_hurry() {
        let signals = signals(Some(0)).unwrap();
        let (stop, hurry) = (counted(signals.clone(), 1), counted(signals, 2));
        tokio::time::timeout(Duration::from_secs(5), stop)
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), hurry)
                .await
                .is_err()
        );
    }
}
