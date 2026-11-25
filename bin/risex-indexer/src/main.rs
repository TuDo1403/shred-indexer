//! RISEx perps local-state indexer.

/// Parsing blocks and frames allocates heavily; mimalloc is faster at it than the system allocator and
/// uses less memory (`docs/audit/2026-11-build-and-profile.md`). Set here and not in a library crate, so
/// a consumer of the libraries keeps its own.
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::{
    path::{Path, PathBuf},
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
use rise_engine::{
    run::RunOptions,
    serve::{ListenerGuard, serve_on_thread},
    service::counted,
    status::{Limits, Status},
};
use rise_source::{
    BlockSource, RpcSource, SourceError,
    shred::{StateChanges, StreamConfig, StreamStats, run_stream_with_stats},
};
use risex_config::{Emitters, Versions};
use risex_indexer::{
    books::OrderBook,
    glue::{ExactFiles, Report, RisexGlue},
    import::{ImportFiles, Next, import_at_tip, start_or_import},
    monitor::MonitorOptions,
    scan::{ScanArgs, scan},
    start::{Start, find_start},
};
use tokio::sync::{mpsc, watch};
use tracing::info;
use url::Url;

mod on_error;
mod replay_cmd;
mod serve_cmd;

use on_error::OnErrorArg;

#[derive(Debug, Parser)]
#[command(name = "shred-indexer", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

// Parsed once at startup, so the size gap between the argument structs costs nothing worth boxing for.
#[allow(clippy::large_enum_variant)]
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
    /// Serve the account history over HTTP, read-only: an account's transactions, a transaction by hash and an
    /// account's state at a sealed block or after a transaction, from the log directory, its index and its
    /// state engine. Listens on 127.0.0.1:8080 by default; stops on SIGTERM or Ctrl-C.
    Api(risex_indexer::api::ApiArgs),
    /// The service: resumes from the latest state by itself, imports the chain's state into an empty data
    /// directory, keeps the index and (when asked) the account history beside the run, and stays up, parked,
    /// after a stop on a cause. Configured from environment variables (`serve --help`).
    Serve(serve_cmd::ServeArgs),
    /// Run plugins over a past range of the recorded log, with no chain: the state before `--from` from the
    /// log's history, each block of the range through the plugins, their output under `--out`. Only reads
    /// the log directory. Prints a JSON report. Exits 1 if an output did not reach its consumer.
    Replay(replay_cmd::ReplayArgs),
}

#[derive(Debug, Args)]
pub(crate) struct IndexArgs {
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
    /// The indexer's own snapshot to start from. Without it, `--log` or `--import` must be given and the
    /// run starts from the newest state the event log can reach. With both, the newer of the two is taken.
    #[arg(long, required_unless_present_any = ["log", "import"])]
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
    on_error: OnErrorArg,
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
    /// The contract versions file: the log's header comes from its newest entry, and an upgrade of a tracked
    /// proxy to an implementation it does not list stops the run.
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
    /// Run a plugin by name (repeatable). `risk` is what `--monitor` is, and keeps its own flags (`--shards`,
    /// `--monitor-batch`, `--monitor-queue`, `--monitor-out`, `--monitor-no-wake`, `--feed`); a plugin's options
    /// are not given here. What a plugin asks to be sent and the alerts it raises are written to `intents.jsonl` and
    /// `alerts.jsonl` under `--out`, each when its first line is.
    #[arg(long = "plugin", value_name = "NAME", value_parser = risex_indexer::plugins::parse)]
    plugin: Vec<String>,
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
    /// With `--monitor` or `--plugin risk`, also write every update the monitor's publisher emits into a ring in
    /// this file, for readers in other processes (`feed-watch`). The file is created (or a new run begins in
    /// it) at the start; an error creating it ends the start, and nothing about it fails the run afterwards.
    /// Put it on a local file system both sides can map, not on a network one.
    #[arg(long)]
    feed: Option<PathBuf>,
    /// With `--feed`, the ring's size in bytes (rounded up to a power of two, and to at least four of the
    /// largest frames). A reader that falls this far behind is told it was lapped.
    #[arg(long, default_value_t = 64 << 20, requires = "feed", value_parser = clap::value_parser!(u64).range(1..=(1 << 40)))]
    feed_size: u64,
    /// With `--feed`, the sealed side writes every market's row and every active account's record, as of its
    /// own sealed state, beside the ring every this many sealed blocks (about this many seconds), for readers
    /// that start late or were lapped. A write still running when the next is due skips that one. 0 writes none.
    #[arg(long, default_value_t = 10, requires = "feed")]
    feed_full_every: u64,
    /// Storage layout file (`audit/layout/layout.json`). With `--roots`, a field the reducer marks inexact
    /// is set from the storage words of its shred (pending) or read from the node at its block (sealed).
    /// Without both, marks stay as the reducer leaves them.
    #[arg(long, requires = "roots")]
    layout: Option<PathBuf>,
    /// Storage roots file (`audit/roots.toml`), with `--layout`.
    #[arg(long, requires = "layout")]
    roots: Option<PathBuf>,
    /// When there is no snapshot and the log has no state, import the chain's state at the newest block of
    /// `--rpc` (about 70 s on an archive node, 4 minutes on the public endpoint), save it to `--out-snapshot` and start from it. Without
    /// this such a run fails. Ignored when a state is found. Needs `--layout` and `--roots`. `--rpc` must
    /// serve the storage of that block (an archive node does).
    #[arg(long, requires_all = ["layout", "roots"])]
    import: bool,
    /// With `--import`, a file of addresses, one per line, that may hold a relayer fee tier. Storage cannot
    /// list them, so without it the import has no relayer tiers.
    #[arg(long, requires = "import")]
    relayers: Option<PathBuf>,
    /// Serve `GET /metrics` (Prometheus text) and `GET /healthz` on this address, for as long as the run
    /// lasts. Off unless given; bind `127.0.0.1` unless something else must reach it. Without it the run is
    /// exactly what it was: nothing is copied for a reader. An address that cannot be bound ends the start.
    #[arg(long)]
    metrics: Option<std::net::SocketAddr>,
    /// With `--metrics`, seconds without a shred, while sealed blocks arrive, before `/healthz` says unhealthy.
    #[arg(long, default_value_t = 30)]
    health_shred_silence: u64,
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

/// Starts the shred stream and builds the stop signals (see [`signals`]): the first future asks the run
/// to stop, the second to stop waiting. The returned closure stops the stream and logs what it dropped;
/// `stats` then holds the stream's final counters.
fn live(
    ws: Url,
    seconds: Option<u64>,
    stats: Arc<StreamStats>,
    state_changes: StateChanges,
) -> eyre::Result<(
    mpsc::Receiver<rise_source::shred::StreamItem>,
    impl Future<Output = ()>,
    impl Future<Output = ()>,
    impl AsyncFnOnce(),
)> {
    live_with(ws, signals(seconds)?, stats, state_changes)
}

/// [`live`] over signals that are already counted: a process that runs more than once (`serve`) counts them
/// once.
fn live_with(
    ws: Url,
    signals: watch::Receiver<u32>,
    stats: Arc<StreamStats>,
    state_changes: StateChanges,
) -> eyre::Result<(
    mpsc::Receiver<rise_source::shred::StreamItem>,
    impl Future<Output = ()>,
    impl Future<Output = ()>,
    impl AsyncFnOnce(),
)> {
    // Sized for a burst: a full channel delays the stream task and with it the receive times of shreds.
    let (items_tx, items) = mpsc::channel(4096);
    let (stop_tx, stop_rx) = watch::channel(false);
    // `follow` reads a shred's transactions only; `run` keeps the storage words as text when it can use them.
    let config = StreamConfig {
        state_changes,
        ..StreamConfig::new(ws)
    };
    let stream = tokio::spawn(run_stream_with_stats(
        config,
        items_tx,
        stop_rx,
        Arc::clone(&stats),
    ));
    let close = async move || {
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
    Ok((
        items,
        counted(signals.clone(), 1),
        counted(signals, 2),
        close,
    ))
}

/// Binds the metrics address and serves it on a thread of its own, when there is one. Bound before the run
/// starts: an address in use is an error now, not a warning later. The guard ends the listener when dropped.
fn start_metrics(
    addr: Option<std::net::SocketAddr>,
    stats: &Arc<StreamStats>,
    shred_silence: u64,
) -> eyre::Result<Option<(Arc<Status>, ListenerGuard)>> {
    let Some(addr) = addr else { return Ok(None) };
    let listener = std::net::TcpListener::bind(addr)
        .wrap_err_with(|| format!("binding the metrics address {addr}"))?;
    info!(%addr, "serving /metrics and /healthz");
    let status = Arc::new(Status::new(Arc::clone(stats), risex_state::CONTRACTS_TAG));
    let limits = Limits {
        shred_silence: Duration::from_secs(shred_silence),
        ..Limits::default()
    };
    let guard = serve_on_thread(listener, Arc::clone(&status), limits)
        .wrap_err("starting the metrics listener")?;
    Ok(Some((status, guard)))
}

/// The state a run starts from: the newer of its own snapshot and the log's, or with `--import` and neither,
/// the chain's own storage.
async fn starting_state(
    args: &RunArgs,
    provider: &RootProvider,
    emitters: &Emitters,
) -> eyre::Result<Start> {
    // Reads and replays on a blocking thread, before the shred stream starts: an hour of log is a second.
    let (own, dir) = (args.snapshot.clone(), args.log.clone());
    let found = tokio::task::spawn_blocking(move || find_start(own.as_deref(), dir.as_deref()))
        .await
        .wrap_err("choosing the starting state")??;
    match start_or_import(found, args.import) {
        Next::Start(start) => Ok(*start),
        Next::Fail(message) => bail!(message),
        Next::Import => {
            let (roots, layout) = (args.roots.as_deref(), args.layout.as_deref());
            let files = ImportFiles {
                roots: roots.expect("--import requires --roots"),
                layout: layout.expect("--import requires --layout"),
                relayers: args.relayers.as_deref(),
                versions: &args.versions,
            };
            let kept = (args.out_snapshot.as_path(), args.log.as_deref());
            import_at_tip(provider, &args.rpc, emitters, &args.config, files, kept).await
        }
    }
}

/// What a process keeps for all the runs it makes: the paths it writes under (locked by the caller), the
/// contracts it tracks and the node it asks.
struct Ctx {
    paths: rise_engine::run::RunPaths,
    emitters: Emitters,
    books: OrderBook,
}

/// One live run from `start`: the event log's writer, the shred stream, the run, and the stream's end. `status`
/// is the run's figures for a listener, when there is one; `signals` count the reasons to stop.
async fn live_run(
    args: &RunArgs,
    ctx: &Ctx,
    start: Start,
    stats: Arc<StreamStats>,
    status: Option<Arc<Status>>,
    signals: watch::Receiver<u32>,
) -> eyre::Result<Report> {
    let versions = Versions::load(&args.versions, &ctx.emitters)?;
    let log = args
        .log
        .clone()
        .map(|dir| {
            rise_log::spawn(rise_log::WriterConfig {
                dir,
                meta: versions.meta(versions.newest(), ctx.emitters.chain_id()),
                segment_blocks: args.log_segment_blocks,
                queue: usize::try_from(args.log_queue)?,
                level: rise_log::DEFAULT_LEVEL,
            })
            .wrap_err("starting the event log")
        })
        .transpose()?;
    let exact = match (&args.layout, &args.roots) {
        (Some(layout), Some(roots)) => Some(ExactFiles {
            roots: roots.clone(),
            layout: layout.clone(),
        }),
        _ => {
            info!("no --layout and --roots: marks the reducer raises stay marked");
            None
        }
    };
    let options = RunOptions {
        chain_id: ctx.emitters.chain_id(),
        on_error: args.on_error.into(),
        snapshot_every: args.snapshot_every,
        history_every: args.history_every,
        feed_full_every: args.feed_full_every,
        poll: SEALED_POLL,
        sealed_queue: SEALED_QUEUE,
        pending_thread: true,
    };
    let risk = args.risk();
    let monitor = risk.then(|| MonitorOptions {
        shards: usize::try_from(args.shards).unwrap_or(1),
        wake: !args.monitor_no_wake,
        queue: usize::try_from(args.monitor_queue).unwrap_or(1_024),
        shard_queue: SHARD_QUEUE,
        batch: usize::try_from(args.monitor_batch).unwrap_or(32),
        out: args.monitor_out.clone(),
        hold: None,
        shard_hold: None,
        feed: args.feed.clone().map(|path| (path, args.feed_size)),
    });
    let glue = Arc::new(
        RisexGlue::new(ctx.books.clone(), ctx.emitters.clone(), versions)
            .with_monitor(monitor)
            .with_effects(Some(args.out.clone()))
            .with_exact(exact),
    );
    let state_changes = if glue.settles_marks() {
        StateChanges::Raw
    } else {
        StateChanges::Skip
    };
    let (items, stop, hurry, close) =
        live_with(args.ws.clone(), signals, Arc::clone(&stats), state_changes)?;
    let source = rise_engine::ahead::Ahead::new(RpcSource::new(args.rpc.clone()), CATCH_UP_FETCHES);
    let report = rise_engine::run::run_with_status(
        &ctx.paths, &options, start, items, source, glue, stop, hurry, log, status,
    )
    .await;
    close().await;
    let mut report = report?;
    report.first_copies = stats.first_copies.load(Ordering::Relaxed);
    report.first_copies_differing = stats.first_copies_differing.load(Ordering::Relaxed);
    Ok(report)
}

impl RunArgs {
    /// Whether the risk plugin is on, by `--monitor` or by name.
    pub(crate) fn risk(&self) -> bool {
        risex_indexer::plugins::risk_on(self.monitor, &self.plugin)
    }

    /// A feed is risk's ring: given with risk off, nothing would write it. `run` and `serve` both ask.
    pub(crate) fn feed_without_risk(&self) -> bool {
        self.feed.is_some() && !self.risk()
    }
}

async fn run(args: RunArgs) -> eyre::Result<ExitCode> {
    if args.feed_without_risk() {
        bail!("--feed is risk's ring: give --monitor or --plugin risk as well");
    }
    let paths = rise_engine::run::RunPaths {
        out_snapshot: args.out_snapshot.clone(),
        out: args.out.clone(),
        log: args.log.clone(),
    };
    // First, before the start: an import writes `--out-snapshot`, which another run may be writing. Also
    // before the event log's writer opens its segment.
    let _locks = paths.lock()?;
    let (provider, emitters) = provider_of(&args.config, &args.rpc).await?;
    let contracts = emitters.contracts()?;
    let books = OrderBook {
        provider,
        orders_manager: contracts.orders_manager,
        perps_manager: contracts.perps_manager,
    };
    let start = starting_state(&args, &books.provider, &emitters).await?;
    let ctx = Ctx {
        paths,
        emitters,
        books,
    };
    let stats = Arc::new(StreamStats::default());
    let status = start_metrics(args.metrics, &stats, args.health_shred_silence)?;
    let (readers, listener) = status.unzip();
    let report = live_run(&args, &ctx, start, stats, readers, signals(args.seconds)?).await;
    // The listener answered through the drain and ends with the run.
    drop(listener);
    // An ended run leaves its report in `--out` whatever way it ended.
    let report = match report {
        Ok(report) => report,
        Err(error) => {
            let json = serde_json::json!({ "error": format!("{error:#}") });
            rise_engine::run::write_report_file(&ctx.paths.out, &json.to_string());
            return Err(error);
        }
    };
    let json = serde_json::to_string_pretty(&report)?;
    println!("{json}");
    rise_engine::run::write_report_file(&ctx.paths.out, &json);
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
    // One backfill at a time per log directory; the live writer's own lock is another file, so a backfill runs
    // beside it as before.
    let _lock = rise_store::FileLock::acquire(&args.log.join("backfill.lock"))?;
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
        level: rise_log::DEFAULT_LEVEL,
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
    let (items, stop, _, close) = live(
        args.ws,
        args.seconds,
        Arc::clone(&stats),
        StateChanges::Skip,
    )?;
    let report =
        rise_engine::follow::run(start, items, RpcSource::new(args.rpc), SEALED_POLL, stop).await;
    close().await;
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

pub(crate) async fn index(args: IndexArgs) -> eyre::Result<ExitCode> {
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
    let cli = Cli::parse();
    // `serve` is configured from the environment, so a `RUST_LOG` that does not parse is its error, not `info`.
    let filter = if matches!(cli.command, Command::Serve(_)) {
        serve_cmd::log_filter()?
    } else {
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    match cli.command {
        Command::Serve(args) => {
            // The process ends here, whatever is still running: a pass of the index builder or an import
            // that has not ended must not hold a stopped pod past its grace period.
            let code = serve_cmd::serve(args).await.unwrap_or_else(|error| {
                eprintln!("Error: {error:?}");
                1
            });
            std::process::exit(i32::from(code))
        }
        Command::Scan(args) => scan(args).await,
        Command::Follow(args) => follow(args).await,
        Command::Run(args) => run(args).await,
        Command::Backfill(args) => backfill(args).await,
        Command::Index(args) => index(args).await,
        Command::Api(args) => risex_indexer::api::run(args).await,
        Command::Replay(args) => replay_cmd::replay(&args),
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
