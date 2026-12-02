//! RISEx perps local-state indexer.

/// Parsing blocks and frames allocates heavily; mimalloc is faster at it than the system allocator and
/// uses less memory. Set here and not in a library crate, so
/// a consumer of the libraries keeps its own.
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use alloy::providers::{Provider, RootProvider};
use clap::{Args, Parser, Subcommand};
use eyre::{WrapErr, bail};
use rise_engine::{
    host::BATCH,
    run::RunOptions,
    serve::{ListenerGuard, serve_on_thread},
    service::counted,
    status::{HealthLimits, Status},
};
use rise_plugin::Partition;
use rise_source::{
    RpcSource,
    shred::{StateChanges, StreamConfig, StreamStats, run_stream_with_stats},
};
use risex_config::{Emitters, Versions};
use risex_indexer::{
    glue::{ExactFiles, Report, RisexGlue},
    import::{ImportFiles, Next, import_at_tip, start_or_import},
    monitor::{MONITOR_QUEUE, MonitorOptions, SHARD_QUEUE},
    node::RpcNode,
    scan::{ScanArgs, scan},
    start::{Start, find_start},
};
use tokio::sync::{mpsc, watch};
use tracing::info;
use url::Url;

mod backfill_cmd;
mod index_cmd;
mod on_error;
mod replay_cmd;
mod serve_cmd;

use backfill_cmd::{BackfillArgs, backfill};
use index_cmd::{IndexArgs, index};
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
    /// Decode every log in a block range and report coverage. Exits 1 if a contract of ours (a tracked one that is
    /// not a `[tokens]` entry) emitted a log that does not decode, or if the source ran out before `--to` (what was
    /// scanned is still printed).
    Scan(ScanArgs),
    /// Follow the chain live: apply shreds to a pending state as they arrive and check every block against
    /// its sealed receipts. Prints a JSON report. Exits 1 if pending ever differed from a block sealed from
    /// shreds, or from the sealed state at the end; also if no block sealed from shreds, fewer than half of
    /// the blocks from the first one sealed from shreds on did, or the shred stream was lost (as `run`'s exit 1).
    Follow(FollowArgs),
    /// Run the reducer live from a snapshot: catch up from receipts, follow shreds, and write the sealed
    /// state as a snapshot every `--snapshot-every` blocks and at the end. Stops on Ctrl-C or SIGTERM;
    /// a second one ends the wait for unsealed blocks. Prints a JSON report. Exits 2, without writing the
    /// state, when the sealed state could no longer be trusted (see `--on-error`); 3 when blocks pending
    /// held had not sealed at the end (the state written is the last sealed one); 1 if errors were
    /// recorded, the run went on past a cause (`--on-error continue`), pending differed from the sealed
    /// state at the end, the run stopped before a block sealed from shreds, fewer than half of the blocks
    /// after catch-up sealed from shreds, the shred stream was lost, or a plugin's output did not reach
    /// its consumer.
    Run(RunArgs),
    /// Fill the event log from an archive node, newest gap first, as whole sealed segments. Never touches
    /// `open.rxl`. Prints a JSON report. Exits 1 if a segment could not be fetched.
    Backfill(BackfillArgs),
    /// Keep the index store under `<log>/index` up to date with the log's sealed segments: an account's
    /// transactions, transactions by hash, the address registry and what waits for an address not in it, the
    /// positions the reducer could not make exact and each account's and market's stored history. Never writes
    /// the log. Prints a JSON report. Exits 1 if it could not read the log or write the store. An unreadable
    /// anchor or a reducer error met while it indexes the inexact positions and the history is a warning, under
    /// `--once` too: the event tables are indexed, and `remaining_blocks` counts the blocks the `acct` table lacks.
    Index(IndexArgs),
    /// Serve the account history over HTTP, read-only: an account's transactions, a transaction by hash and an
    /// account's state at a sealed block or after a transaction, from the log directory, its index and its
    /// state engine. Listens on 127.0.0.1:8080 by default; stops on SIGTERM or Ctrl-C.
    Api(risex_indexer::api::ApiArgs),
    /// The service: resumes from the latest state by itself, imports the chain's state into an empty data
    /// directory, keeps (when asked) the index and the account history beside the run, and stays up, parked,
    /// after a stop on a cause. Configured from environment variables (`serve --help`).
    Serve(serve_cmd::ServeArgs),
    /// Run plugins over a past range of the recorded log, with no chain: the state before `--from` from the
    /// log's history, each block of the range through the plugins, their output under `--out`. Only reads
    /// the log directory. Prints a JSON report. Exits 1 if an output did not reach its consumer.
    Replay(replay_cmd::ReplayArgs),
}

#[derive(Clone, Debug, Args)]
pub(crate) struct RunArgs {
    /// Config file naming the chain the endpoints must serve.
    #[arg(long)]
    pub(crate) config: PathBuf,
    /// The indexer's own snapshot to start from. Without it, `--log` or `--import` must be given and the
    /// run starts from the newest state the event log can reach. With both, the newer of the two is taken.
    #[arg(long, required_unless_present_any = ["log", "import"])]
    pub(crate) snapshot: Option<PathBuf>,
    /// WebSocket endpoint serving the `shreds` subscription.
    #[arg(long)]
    pub(crate) ws: Url,
    /// JSON-RPC endpoint serving sealed blocks.
    #[arg(long)]
    pub(crate) rpc: Url,
    /// Stop after this many seconds. Without it, runs until Ctrl-C.
    #[arg(long)]
    pub(crate) seconds: Option<u64>,
    /// Where the sealed state is written as a snapshot at the end.
    #[arg(long)]
    pub(crate) out_snapshot: PathBuf,
    /// Directory for `errors.jsonl`, `inexact.jsonl`, `report.json` and the plugins' outputs (`intents.jsonl`,
    /// `alerts.jsonl`).
    #[arg(long)]
    pub(crate) out: PathBuf,
    /// What a reducer error on the sealed state, an undecodable log of a contract of ours (a tracked one that is not
    /// a `[tokens]` entry), an upgrade of a proxy of ours to an implementation the versions file does not list or an
    /// unconfirmed grid of a new market does: `stop` ends the run with exit code 2 and writes no snapshot, `continue`
    /// records it and goes on, writing no snapshot from the first cause on and never exiting 0 (`condemned` in the
    /// report).
    #[arg(long, value_enum, default_value_t)]
    pub(crate) on_error: OnErrorArg,
    /// Also write the sealed state to `--out-snapshot` every this many sealed blocks while running, so
    /// that a process that dies leaves a recent snapshot. 0 writes it at the end only.
    #[arg(long, default_value_t = rise_engine::options::DEFAULT_SNAPSHOT_EVERY)]
    pub(crate) snapshot_every: u64,
    /// With `--log`, also write the sealed state as a history snapshot into the log directory every this
    /// many sealed blocks (at every block whose number is a multiple of it). 0 writes none.
    #[arg(long, default_value_t = rise_history::DEFAULT_HISTORY_EVERY)]
    pub(crate) history_every: u64,
    /// Also keep the logs of the tracked contracts of every sealed block in an append-only event log in
    /// this directory (created if missing; an existing one must be of the same chain and contracts). The
    /// loop never waits for it: a block it cannot take leaves a gap, counted in the report.
    #[arg(long)]
    pub(crate) log: Option<PathBuf>,
    /// The contract versions file: the log's header comes from its newest entry, and an upgrade of a proxy of
    /// ours to an implementation it does not list stops the run.
    #[arg(long, default_value = "config/versions.toml")]
    pub(crate) versions: PathBuf,
    /// Blocks in each sealed segment of the log.
    #[arg(long, default_value_t = rise_log::DEFAULT_SEGMENT_BLOCKS, value_parser = clap::value_parser!(u64).range(1..))]
    pub(crate) log_segment_blocks: u64,
    /// Blocks the log writer's queue holds before the loop drops one instead of waiting. The queue is
    /// allocated whole at the start.
    #[arg(long, default_value_t = rise_log::DEFAULT_QUEUE_BLOCKS as u64)]
    #[arg(value_parser = clap::value_parser!(u64).range(1..=100_000))]
    pub(crate) log_queue: u64,
    /// Keep the set of liquidatable accounts current on the pending state and tell a consumer that logs
    /// what changes. The loop never waits for it.
    #[arg(long)]
    pub(crate) monitor: bool,
    /// Run a plugin by name (repeatable): `risk` is what `--monitor` is, and its settings stay the flags it has
    /// (naming it with `:key=value` says which they are); `funding` asks for each market's funding to be settled
    /// once its hour has passed; `stale` alerts while a Stork feed is older than `stale:max_age_s=N` seconds (60);
    /// `drift` alerts while a market's impact mid keeps more than `drift:raise_bps=N` (100) basis points from its
    /// index; `delist` asks for the positions left in a delisted market to be settled, `delist:batch=N` users (50)
    /// at a time; `limits` asks for the collateral manager's withdrawal limits to be synced once its TVL has moved
    /// more than `limits:move_bps=N` (500) basis points from the one they were derived from. What a plugin asks to
    /// be sent and the alerts it raises are written to `intents.jsonl` and `alerts.jsonl` under `--out`, each when
    /// its first line is.
    #[arg(long = "plugin", value_name = "NAME", value_parser = risex_indexer::plugins::parse_live)]
    pub(crate) plugin: Vec<String>,
    /// With `--monitor`, how many shards the accounts are split into.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=256))]
    pub(crate) shards: u64,
    /// `K/N`: follow only the route keys with `key % N == K` (an account's registry index, for risk); run one
    /// process for each K to scale out. A market's values and what is for every worker are followed whole. `0/1`
    /// follows every key.
    #[arg(long, default_value = "0/1")]
    pub(crate) partition: Partition,
    /// With `--monitor`, check every holder of a market when its mark moves, not only the accounts the move can
    /// have changed. Slower, with the same units: for comparing.
    #[arg(long)]
    pub(crate) monitor_no_wake: bool,
    /// With `--monitor`, how many messages the consumer's queue holds before the loop drops one.
    #[arg(long, default_value_t = MONITOR_QUEUE as u64, value_parser = clap::value_parser!(u64).range(1..=1_000_000))]
    pub(crate) monitor_queue: u64,
    /// With `--monitor`, where the consumer writes the changes, one JSON line each.
    #[arg(long)]
    pub(crate) monitor_out: Option<PathBuf>,
    /// How many transactions are noted before the plugins extract what they touched, once for all of them: risk's
    /// setting, and the batch of every plugin the run has. One extracts after every transaction. The loop also
    /// extracts when no more transactions are ready, before a seal and before the block's time moves. Taken
    /// only with risk (`--monitor` or `--plugin risk`): the keepers alone run at 32.
    #[arg(long, default_value_t = BATCH as u64, value_parser = clap::value_parser!(u64).range(1..=100_000))]
    pub(crate) monitor_batch: u64,
    /// With `--monitor` or `--plugin risk`, also write every update the monitor's publisher emits into a ring in
    /// this file, for readers in other processes (`feed-watch`). The file is created (or a new run begins in
    /// it) at the start; an error creating it ends the start, and nothing about it fails the run afterwards.
    /// Put it on a local file system both sides can map, not on a network one.
    #[arg(long)]
    pub(crate) feed: Option<PathBuf>,
    /// With `--feed`, the ring's size in bytes (rounded up to a power of two, and to at least four of the
    /// largest frames). A reader that falls this far behind is told it was lapped.
    #[arg(long, default_value_t = 64 << 20, requires = "feed")]
    #[arg(value_parser = clap::value_parser!(u64).range(1..=(1 << 40)))]
    pub(crate) feed_size: u64,
    /// With `--feed`, the sealed side writes every market's row and every active account's record, as of its
    /// own sealed state, beside the ring every this many sealed blocks (about this many seconds), for readers
    /// that start late or were lapped. A write still running when the next is due skips that one. 0 writes none.
    #[arg(long, default_value_t = 10, requires = "feed")]
    pub(crate) feed_full_every: u64,
    /// Storage layout file (`audit/layout/layout.json`). With `--roots`, a field the reducer marks inexact
    /// is set from the storage words of its shred (pending) or read from the node at its block (sealed).
    /// Without both, marks stay as the reducer leaves them.
    #[arg(long, requires = "roots")]
    pub(crate) layout: Option<PathBuf>,
    /// Storage roots file (`audit/roots.toml`), with `--layout`.
    #[arg(long, requires = "layout")]
    pub(crate) roots: Option<PathBuf>,
    /// When there is no snapshot and the log has no state, import the chain's state at the newest block of
    /// `--rpc` (about 70 s on an archive node, 4 minutes on the public endpoint), save it to `--out-snapshot` and
    /// start from it. Without this such a run fails. Ignored when a state is found. Needs `--layout` and
    /// `--roots`. `--rpc` must serve the storage of that block (an archive node does).
    #[arg(long, requires_all = ["layout", "roots"])]
    pub(crate) import: bool,
    /// With `--import`, a file of addresses, one per line, that may hold a relayer fee tier. Storage cannot
    /// list them, so without it the import has no relayer tiers.
    #[arg(long, requires = "import")]
    pub(crate) relayers: Option<PathBuf>,
    /// Serve `GET /metrics` (Prometheus text) and `GET /healthz` on this address, for as long as the run
    /// lasts. Off unless given; bind `127.0.0.1` unless something else must reach it. Without it the run is
    /// exactly what it was: nothing is copied for a reader. An address that cannot be bound ends the start.
    #[arg(long)]
    pub(crate) metrics: Option<std::net::SocketAddr>,
    /// With `--metrics`, seconds without a shred, while sealed blocks arrive, before `/healthz` says unhealthy; at
    /// least 1, since with 0 any second without a shred is a silence.
    #[arg(long, default_value_t = HealthLimits::default().shred_silence.as_secs())]
    #[arg(value_parser = clap::value_parser!(u64).range(1..))]
    pub(crate) health_shred_silence: u64,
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

/// How often the next sealed block is asked for while the node does not have it yet.
const SEALED_POLL: Duration = Duration::from_millis(200);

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
    limits: HealthLimits,
) -> eyre::Result<Option<(Arc<Status>, ListenerGuard)>> {
    let Some(addr) = addr else { return Ok(None) };
    let listener = std::net::TcpListener::bind(addr)
        .wrap_err_with(|| format!("binding the metrics address {addr}"))?;
    info!(%addr, "serving /metrics and /healthz");
    let status = Arc::new(Status::new(Arc::clone(stats), risex_state::CONTRACTS_TAG));
    let guard = serve_on_thread(listener, Arc::clone(&status), limits)
        .wrap_err("starting the metrics listener")?;
    Ok(Some((status, guard)))
}

/// The state a run starts from: the newer of its own snapshot and the log's, or with `--import` and neither,
/// the chain's own storage.
async fn starting_state(args: &RunArgs, ctx: &Ctx) -> eyre::Result<Start> {
    // Reads and replays on a blocking thread, before the shred stream starts: an hour of log is a second.
    let (own, dir) = (args.snapshot.clone(), ctx.paths.log.clone());
    let found = tokio::task::spawn_blocking(move || find_start(own.as_deref(), dir.as_deref()))
        .await
        .wrap_err("choosing the starting state")??;
    match start_or_import(found, args.import) {
        Next::Start(start) => Ok(*start),
        Next::Fail(message) => bail!(message),
        Next::Import => import(args, ctx).await,
    }
}

/// Imports the chain's state at the newest block of the run's node, from the files its arguments name (`--import`
/// requires `--roots` and `--layout`) and into the paths of its context. `run` imports through it, and so does `serve`,
/// from the arguments its settings make (`ServeArgs::run_args`).
pub(crate) async fn import(args: &RunArgs, ctx: &Ctx) -> eyre::Result<Start> {
    let files = ImportFiles {
        roots: args.roots.as_deref().expect("--import requires --roots"),
        layout: args.layout.as_deref().expect("--import requires --layout"),
        relayers: args.relayers.as_deref(),
        versions: &args.versions,
    };
    let kept = (ctx.paths.out_snapshot.as_path(), ctx.paths.log.as_deref());
    import_at_tip(&ctx.node.provider, &args.rpc, &ctx.emitters, files, kept).await
}

/// What a process keeps for all the runs it makes: the paths it writes under (locked by the caller), the
/// contracts it tracks and the node it asks.
#[derive(Clone)]
pub(crate) struct Ctx {
    paths: rise_engine::run::RunPaths,
    emitters: Emitters,
    node: RpcNode,
}

impl Ctx {
    /// The context of a process whose `provider` was found to serve the chain `emitters` is for (`provider_of`): its
    /// node asks the contracts of that config. `run` and `serve` both build it here.
    pub(crate) fn new(
        paths: rise_engine::run::RunPaths,
        provider: RootProvider,
        emitters: Emitters,
    ) -> eyre::Result<Self> {
        let node = RpcNode::new(provider, &emitters)?;
        Ok(Self {
            paths,
            emitters,
            node,
        })
    }
}

/// One live run from `start`: the event log's writer, the shred stream, the run, and the stream's end. `status`
/// is the run's figures for a listener, when there is one; `signals` count the reasons to stop.
pub(crate) async fn live_run(
    args: &RunArgs,
    ctx: &Ctx,
    start: Start,
    stats: Arc<StreamStats>,
    status: Option<Arc<Status>>,
    signals: watch::Receiver<u32>,
) -> eyre::Result<Report> {
    let versions = Versions::load(&args.versions, &ctx.emitters)?;
    let log = ctx
        .paths
        .log
        .clone()
        .map(|dir| {
            rise_log::spawn(rise_log::WriterConfig {
                dir,
                meta: versions.newest().meta(ctx.emitters.chain_id()),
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
        sealed_queue: rise_engine::options::DEFAULT_SEALED_QUEUE,
        pending_thread: true,
    };
    let risk = args.risk();
    let monitor = risk.then(|| MonitorOptions {
        shards: usize::try_from(args.shards).unwrap_or(1),
        wake: !args.monitor_no_wake,
        queue: usize::try_from(args.monitor_queue).unwrap_or(MONITOR_QUEUE),
        shard_queue: SHARD_QUEUE,
        batch: usize::try_from(args.monitor_batch).unwrap_or(BATCH),
        out: args.monitor_out.clone(),
        hold: None,
        shard_hold: None,
        feed: args.feed.clone().map(|path| (path, args.feed_size)),
    });
    let glue = Arc::new(
        RisexGlue::new(ctx.node.clone(), ctx.emitters.clone(), versions)
            .with_monitor(monitor)
            .with_plugins(args.plugin.clone())
            .with_partition(args.partition)
            .with_effects(Some(ctx.paths.out.clone()))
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

    /// Where the run reads and writes: the one place `--out-snapshot`, `--out` and `--log` are read for the run's
    /// files. `run` and `serve` both ask.
    pub(crate) fn paths(&self) -> rise_engine::run::RunPaths {
        rise_engine::run::RunPaths {
            out_snapshot: self.out_snapshot.clone(),
            out: self.out.clone(),
            log: self.log.clone(),
        }
    }

    /// What `/healthz` judges by: the defaults, with `--health-shred-silence`. `run` and `serve` both ask.
    pub(crate) fn health_limits(&self) -> HealthLimits {
        HealthLimits {
            shred_silence: Duration::from_secs(self.health_shred_silence),
            ..HealthLimits::default()
        }
    }
}

pub(crate) async fn run(args: RunArgs) -> eyre::Result<ExitCode> {
    if args.feed_without_risk() {
        bail!(
            "--feed is {name}'s ring: give --monitor or --plugin {name} as well",
            name = risex_indexer::plugins::RISK.name
        );
    }
    let paths = args.paths();
    // First, before the start: an import writes `--out-snapshot`, which another run may be writing. Also
    // before the event log's writer opens its segment.
    let _locks = paths.lock()?;
    let (provider, emitters) = provider_of(&args.config, &args.rpc).await?;
    let ctx = Ctx::new(paths, provider, emitters)?;
    let start = starting_state(&args, &ctx).await?;
    let stats = Arc::new(StreamStats::default());
    let status = start_metrics(args.metrics, &stats, args.health_limits())?;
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
    Ok(if report.ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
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

    /// With 0 any second without a shred is a silence, and `/healthz` says unhealthy after it: the parser refuses it.
    #[test]
    fn a_shred_silence_of_zero_is_refused() {
        let words = "shred-indexer run --config c --ws ws://x --rpc http://x --snapshot s --out-snapshot s --out o \
                     --health-shred-silence";
        let parse = |silence| Cli::try_parse_from(words.split_whitespace().chain([silence]));
        assert_eq!(
            parse("0").unwrap_err().kind(),
            clap::error::ErrorKind::ValueValidation
        );
        assert!(parse("1").is_ok());
    }

    /// A figure the help types is the constant that owns it, as `SILENCE`'s is for `risex-audit`: the four plugin
    /// defaults in `run --plugin` and in `serve`'s `PLUGINS__ENABLED`, the batch the keepers alone run at, and the
    /// address `api` listens on.
    #[test]
    fn the_help_types_the_figures_the_constants_own() {
        use clap::CommandFactory;
        let mut cli = Cli::command();
        // Words only: clap wraps the help wherever the width ends.
        let mut help = |name: &str| {
            let text = cli.find_subcommand_mut(name).unwrap().render_long_help();
            text.to_string()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let plugins = [
            format!(
                "`stale:max_age_s=N` seconds ({})",
                risex_stale::DEFAULT_MAX_AGE_S
            ),
            format!(
                "`drift:raise_bps=N` ({}) basis points",
                risex_drift::DEFAULT_RAISE_BPS
            ),
            format!("`delist:batch=N` users ({})", risex_delist::DEFAULT_BATCH),
            format!(
                "`limits:move_bps=N` ({}) basis points",
                risex_limits::DEFAULT_MOVE_BPS
            ),
        ];
        let (run, serve, api) = (help("run"), help("serve"), help("api"));
        for figure in &plugins {
            assert!(run.contains(figure), "run: {figure}\n{run}");
            assert!(serve.contains(figure), "serve: {figure}\n{serve}");
        }
        let keepers = format!("the keepers alone run at {BATCH}");
        assert!(run.contains(&keepers), "run: {keepers}\n{run}");
        let listen = Cli::command()
            .find_subcommand("api")
            .and_then(|api| api.get_arguments().find(|arg| arg.get_id() == "listen"))
            .and_then(|arg| arg.get_default_values().first().cloned())
            .unwrap();
        let listens = format!("Listens on {} by default", listen.to_str().unwrap());
        assert!(api.contains(&listens), "api: {listens}\n{api}");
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
