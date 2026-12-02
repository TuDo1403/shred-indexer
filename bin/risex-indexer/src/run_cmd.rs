//! `shred-indexer run`: catch up from the snapshot or the log, follow the shreds, write the state; its flags
//! (`RunArgs`) and its context (`Ctx`). `serve` makes the same `RunArgs` from its settings and calls the same `import`
//! and `live_run`.

use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use alloy::providers::RootProvider;
use clap::Args;
use eyre::{WrapErr, bail};
use rise_engine::{
    host::BATCH,
    run::RunOptions,
    serve::{ListenerGuard, serve_on_thread},
    status::{HealthLimits, Status},
};
use rise_plugin::Partition;
use rise_source::{
    RpcSource,
    shred::{StateChanges, StreamStats},
};
use risex_config::{Emitters, Versions};
use risex_indexer::{
    glue::{ExactFiles, Report, RisexGlue},
    import::{ImportFiles, Next, import_at_tip, start_or_import},
    monitor::{MONITOR_QUEUE, MonitorOptions, SHARD_QUEUE},
    node::RpcNode,
    start::{Start, locate},
};
use tokio::sync::watch;
use tracing::info;
use url::Url;

use crate::{SEALED_POLL, live_with, on_error::OnErrorArg, provider_of, signals};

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
    /// With no state this build can use (none, another reducer's, or another config's), import the chain's state at
    /// the newest block of `--rpc` (about 70 s on an archive node, 4 minutes on the public endpoint), save it to
    /// `--out-snapshot` and start from it. Without this such a run fails. Ignored with a usable state. Needs
    /// `--layout` and `--roots`. `--rpc` must serve the storage of that block (an archive node does).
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

/// Sealed blocks fetched at once while a run catches up from its snapshot.
const CATCH_UP_FETCHES: usize = 16;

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

/// The state a run starts from: the newer of its own snapshot and the log's, when it was imported under the run's
/// config, or with `--import` and no such state, the chain's own storage.
async fn starting_state(args: &RunArgs, ctx: &Ctx) -> eyre::Result<Start> {
    // Reads and replays on a blocking thread, before the shred stream starts: an hour of log is a second.
    let (own, dir, emitters) = (
        args.snapshot.clone(),
        ctx.paths.log.clone(),
        ctx.emitters.clone(),
    );
    let located =
        tokio::task::spawn_blocking(move || locate(own.as_deref(), dir.as_deref(), &emitters))
            .await
            .wrap_err("choosing the starting state")??;
    match start_or_import(located, args.import) {
        Next::Start(start) => Ok(*start),
        Next::Fail(error) => Err(error),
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
    pub(crate) emitters: Emitters,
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
    fn risk(&self) -> bool {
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

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]
    use alloy::primitives::{Address, B256};
    use clap::Parser;
    use risex_indexer::start::Unusable;
    use risex_state::state::State;

    use super::*;
    use crate::{Cli, Command};

    /// The shipped config and a state imported under it: its nine contracts and exactly its tokens.
    pub(crate) fn mainnet() -> (Emitters, State) {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let config = manifest.join("../../config/mainnet.toml");
        let emitters = Emitters::load(&config).unwrap();
        let mut state = State::new(emitters.contracts().unwrap());
        for (token, decimals) in emitters.token_decimals() {
            state.set_token_decimals(token, decimals);
        }
        (emitters, state)
    }

    /// A context over `emitters` whose node is never asked: nothing here reaches the network.
    pub(crate) fn offline(args: &RunArgs, emitters: Emitters) -> Ctx {
        let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.rpc.clone());
        Ctx::new(args.paths(), provider, emitters).unwrap()
    }

    /// `run`'s start reads the disk through `risex_indexer::start::locate`, which refuses a state that was not
    /// imported under the run's config; `find_start` would take it.
    #[tokio::test]
    async fn run_starts_only_from_a_state_imported_under_its_config() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("own.snap");
        let flag = |name: &str, path: &std::path::Path| format!("--{name}={}", path.display());
        let Command::Run(args) = Cli::try_parse_from([
            "x".to_owned(),
            "run".to_owned(),
            "--config=config/mainnet.toml".to_owned(),
            "--ws=ws://127.0.0.1:1".to_owned(),
            "--rpc=http://127.0.0.1:1".to_owned(),
            flag("snapshot", &snapshot),
            flag("out-snapshot", &dir.path().join("out.snap")),
            flag("out", &dir.path().join("out")),
        ])
        .unwrap()
        .command
        else {
            panic!("not `run`")
        };
        let write = |state: &State| {
            let chain = 4153;
            rise_store::write(
                &snapshot,
                &risex_state::reducer_version(),
                chain,
                100,
                B256::ZERO,
                0,
                state,
            )
            .unwrap();
        };
        let (emitters, mut state) = mainnet();
        let ctx = offline(&args, emitters);

        write(&state);
        assert_eq!(starting_state(&args, &ctx).await.unwrap().header.block, 100);

        let listed_since = Address::repeat_byte(0x71);
        state.set_token_decimals(listed_since, 18);
        write(&state);
        let error = starting_state(&args, &ctx).await.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<Unusable>(),
                Some(Unusable::Config { block: 100, .. })
            ),
            "{error:#}"
        );
        assert!(
            format!("{error:#}").contains(&listed_since.to_string()),
            "{error:#}"
        );
    }
}
