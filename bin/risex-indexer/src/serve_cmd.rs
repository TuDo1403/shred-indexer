//! `shred-indexer serve`: the service as one command, configured from environment variables.
//!
//! Every setting is a variable, with a default but for the two RPC endpoints (`RPC__HTTP_URL`, `RPC__WS_URL`),
//! named `SECTION__KEY` as the bridge's are, and also a flag of the same name in kebab case that wins over it
//! (clap's order). A variable that is set but does not parse ends the start with an error naming it; nothing falls
//! back to a default. Everything the run writes is under one directory, in a fixed layout ([`DataDir`]). The
//! settings map onto the arguments `run` would get from the matching flags ([`ServeArgs::run_args`]), so the two
//! commands run the same code.

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use clap::{ArgAction, Args};
use eyre::{WrapErr, bail};
use rise_engine::{
    host::BATCH,
    recovery::Policy,
    serve::serve_service_on_thread,
    service::{DataDir, Engine, Service},
    status::{HealthLimits, Status},
};
use rise_plugin::Partition;
use rise_source::shred::StreamStats;
use risex_dapp::{Risex, history::LABELS};
use risex_index::INDEX_DIR;
use risex_indexer::{
    api::ApiConfig,
    companions::{spawn_builder, spawn_history},
    glue::Report,
    import::{ImportFiles, import_at_tip},
    monitor::MONITOR_QUEUE,
    start::{IMPORT, Start},
};
use risex_state::CONTRACTS_TAG;
use tokio::sync::watch;
use tracing::info;
use url::Url;

use crate::{Ctx, RunArgs, on_error::OnErrorArg};

/// An environment this build can run in: the name `APP_ENV` takes and the files it selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Environment {
    /// The value of `APP_ENV`.
    pub(crate) name: &'static str,
    /// The config file: the chain id and the tracked contracts.
    pub(crate) config: &'static str,
    /// The contract versions file.
    pub(crate) versions: &'static str,
}

/// Only mainnet has contract addresses in this repository.
const ENVIRONMENTS: &[Environment] = &[Environment {
    name: "mainnet",
    config: "config/mainnet.toml",
    versions: "config/versions.toml",
}];

/// The storage roots and layout an import and the exact marks read; the image carries them under its working
/// directory.
const ROOTS: &str = "audit/roots.toml";
const LAYOUT: &str = "audit/layout/layout.json";

/// `APP_ENV`'s parser: one of [`ENVIRONMENTS`], or an error that says what a new one needs.
fn environment(name: &str) -> Result<Environment, String> {
    ENVIRONMENTS
        .iter()
        .find(|known| known.name == name)
        .copied()
        .ok_or_else(|| {
            let known: Vec<&str> = ENVIRONMENTS.iter().map(|known| known.name).collect();
            format!(
                "known: {}. An environment needs config/{name}.toml (its chain id and tracked contracts), \
                 entries for its contracts in a versions file, a storage roots file and layout for them, \
                 its own endpoints and its own volume (deploy/env/example.env)",
                known.join(", ")
            )
        })
}

/// `shred-indexer serve`.
#[derive(Debug, Args)]
pub(crate) struct ServeArgs {
    /// The environment: selects the config file and the versions file. Only `mainnet` exists.
    #[arg(long, env = "APP_ENV", value_name = "APP_ENV", default_value = "mainnet", value_parser = environment)]
    pub(crate) app_env: Environment,
    /// JSON-RPC endpoint serving sealed blocks; on an empty data directory the chain's state is imported from
    /// it, so it must serve storage at its newest block (an archive node does).
    #[arg(long, env = "RPC__HTTP_URL", value_name = "RPC__HTTP_URL")]
    pub(crate) rpc_http_url: Url,
    /// WebSocket endpoint serving the `shreds` subscription.
    #[arg(long, env = "RPC__WS_URL", value_name = "RPC__WS_URL")]
    pub(crate) rpc_ws_url: Url,
    /// Everything the service writes: `log/`, `state.snap` and its `state.snap.lock`, `out/`, `recovery.json`.
    #[arg(
        long,
        env = "DATA__DIR",
        value_name = "DATA__DIR",
        default_value = "/data"
    )]
    pub(crate) data_dir: PathBuf,
    /// Where `/metrics`, `/healthz` and `/livez` are served.
    #[arg(
        long,
        env = "LISTEN__METRICS",
        value_name = "LISTEN__METRICS",
        default_value = "0.0.0.0:9090"
    )]
    pub(crate) listen_metrics: SocketAddr,
    /// Keep the set of liquidatable accounts current (`run --monitor`).
    #[arg(long, env = "MONITOR__ENABLED", value_name = "MONITOR__ENABLED")]
    #[arg(default_value_t = true, action = ArgAction::Set)]
    pub(crate) monitor_enabled: bool,
    /// How many shards the monitor splits the accounts into.
    #[arg(long, env = "MONITOR__SHARDS", value_name = "MONITOR__SHARDS")]
    #[arg(default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=256))]
    pub(crate) monitor_shards: u64,
    /// The share of the route keys this process follows, `K/N`: the keys with `key % N == K` (an account's registry
    /// index, for the monitor), `N` at least 1 and `K` below it (`run --partition`). Run one process for each `K` of
    /// `N` to scale out; a change of `N` between restarts needs nothing else. A market's values and what is for every
    /// worker are followed whole. `0/1`: every key.
    #[arg(
        long,
        env = "PARTITION",
        value_name = "PARTITION",
        default_value = "0/1"
    )]
    pub(crate) partition: Partition,
    /// Plugins to run, by name, separated by commas; a plugin's options follow its name after a `:` and hold commas
    /// of their own (`drift:raise_bps=100,clear_bps=50,blocks=5,stale`) (`run --plugin`): `risk` is what
    /// `MONITOR__ENABLED` turns on, `funding` asks for each market's funding to be settled once its hour has passed
    /// (dry-run: `intents.jsonl`), `stale` alerts (`alerts.jsonl`) while a Stork feed is older than
    /// `stale:max_age_s=N` seconds (60), and `drift` alerts while a market's impact mid keeps more than
    /// `drift:raise_bps=N` (100) basis points from its index; `delist` asks for the positions left in a delisted
    /// market to be settled (dry-run: `intents.jsonl`), `delist:batch=N` users (50) at a time; `limits` asks for the
    /// collateral manager's withdrawal limits to be synced once its TVL has moved more than `limits:move_bps=N` (500)
    /// basis points from the one they were derived from (dry-run: `intents.jsonl`).
    /// Unset: none beyond that.
    #[arg(long, env = "PLUGINS__ENABLED", value_name = "PLUGINS__ENABLED", value_parser = given)]
    pub(crate) plugins_enabled: Vec<Given>,
    /// The monitor's feed ring, for readers in other processes (`run --feed`); put it on a memory volume.
    /// Unset: no feed.
    #[arg(long, env = "FEED__PATH", value_name = "FEED__PATH")]
    pub(crate) feed_path: Option<PathBuf>,
    /// The feed ring's size, in MiB.
    #[arg(long, env = "FEED__SIZE_MB", value_name = "FEED__SIZE_MB")]
    #[arg(default_value_t = 64, value_parser = clap::value_parser!(u64).range(1..=(1 << 20)))]
    pub(crate) feed_size_mb: u64,
    /// Keep the index store under `log/index` current on a thread of this process. Off by default: it was not
    /// shown to leave the live loop alone, so the builder runs as a
    /// second container (`shred-indexer index --log <DATA__DIR>/log`) unless this is turned on.
    #[arg(long, env = "INDEX__ENABLED", value_name = "INDEX__ENABLED")]
    #[arg(default_value_t = false, action = ArgAction::Set)]
    pub(crate) index_enabled: bool,
    /// Serve the account history here (`api`), for example `0.0.0.0:8080`. Unset: no history service.
    #[arg(long, env = "API__LISTEN", value_name = "API__LISTEN")]
    pub(crate) api_listen: Option<SocketAddr>,
    /// After a stop on a cause, import the chain's state again instead of staying parked.
    #[arg(long, env = "RECOVERY__REIMPORT", value_name = "RECOVERY__REIMPORT")]
    #[arg(default_value_t = false, action = ArgAction::Set)]
    pub(crate) recovery_reimport: bool,
    /// With `RECOVERY__REIMPORT`, the most imports in any 24 hours; past it the service parks.
    #[arg(
        long,
        env = "RECOVERY__REIMPORTS_PER_DAY",
        value_name = "RECOVERY__REIMPORTS_PER_DAY"
    )]
    #[arg(default_value_t = 3, value_parser = clap::value_parser!(u32).range(0..=100))]
    pub(crate) recovery_reimports_per_day: u32,
    /// For verification only, not a setting (no variable): `continue` records a cause and goes on past it with the
    /// state condemned, instead of stopping, as `run --on-error` does. `serve` then never parks on a cause.
    #[arg(long, value_enum, default_value_t, hide = true)]
    pub(crate) on_error: OnErrorArg,
}

/// The plugins one `PLUGINS__ENABLED` (or one `--plugins-enabled`) names: a list whose options hold commas.
#[derive(Debug, Clone)]
pub(crate) struct Given(Vec<String>);

fn given(list: &str) -> Result<Given, String> {
    risex_indexer::plugins::parse_list(list).map(Given)
}

impl ServeArgs {
    /// The data directory's layout.
    pub(crate) fn data(&self) -> DataDir {
        DataDir(self.data_dir.clone())
    }

    /// The arguments `run` would get from the flags matching these settings: the data directory's layout,
    /// `--import` (used only when the directory is empty) and today's defaults for the rest.
    pub(crate) fn run_args(&self) -> eyre::Result<RunArgs> {
        let plugins: Vec<String> = self
            .plugins_enabled
            .iter()
            .flat_map(|given| given.0.clone())
            .collect();
        let risk = risex_indexer::plugins::risk_on(self.monitor_enabled, &plugins);
        if self.data_dir.as_os_str().is_empty() {
            bail!("DATA__DIR is empty");
        }
        let data = self.data();
        let run = RunArgs {
            config: self.app_env.config.into(),
            snapshot: Some(data.snapshot()),
            ws: self.rpc_ws_url.clone(),
            rpc: self.rpc_http_url.clone(),
            seconds: None,
            out_snapshot: data.snapshot(),
            out: data.out(),
            on_error: self.on_error,
            snapshot_every: rise_engine::options::DEFAULT_SNAPSHOT_EVERY,
            history_every: rise_history::DEFAULT_HISTORY_EVERY,
            log: Some(data.log()),
            versions: self.app_env.versions.into(),
            log_segment_blocks: rise_log::DEFAULT_SEGMENT_BLOCKS,
            log_queue: rise_log::DEFAULT_QUEUE_BLOCKS as u64,
            monitor: self.monitor_enabled,
            plugin: plugins,
            shards: self.monitor_shards,
            partition: self.partition,
            monitor_no_wake: false,
            monitor_queue: MONITOR_QUEUE as u64,
            monitor_out: risk.then(|| data.out().join("verdicts.jsonl")),
            monitor_batch: BATCH as u64,
            feed: self.feed_path.clone(),
            feed_size: self.feed_size_mb << 20,
            feed_full_every: 10,
            layout: Some(LAYOUT.into()),
            roots: Some(ROOTS.into()),
            import: true,
            relayers: None,
            metrics: Some(self.listen_metrics),
            health_shred_silence: HealthLimits::default().shred_silence.as_secs(),
        };
        if run.feed_without_risk() {
            bail!(
                "FEED__PATH is set and {name} is off (MONITOR__ENABLED is false and PLUGINS__ENABLED has no {name}): \
                 the feed is the monitor's",
                name = risex_indexer::plugins::RISK.name
            );
        }
        Ok(run)
    }
}

/// Name prefixes whose variables are `serve`'s (the sections, and `PARTITION`, which has no section): a name that
/// starts with one and that `serve` does not know is a misspelling.
const PREFIXES: [&str; 9] = [
    "RPC__",
    "DATA__",
    "LISTEN__",
    "MONITOR__",
    "PLUGINS__",
    "FEED__",
    "INDEX__",
    "API__",
    "PARTITION",
];

/// Refuses an environment variable that starts with one of [`PREFIXES`] (or `RECOVERY__`) and that no setting has: a
/// misspelt name would otherwise be a default, silently (a `PARTITIONS=1/4` would run the whole as `0/1`).
fn refuse_unknown_variables() -> eyre::Result<()> {
    use clap::CommandFactory;
    let cli = crate::Cli::command();
    let known: Vec<String> = cli
        .find_subcommand("serve")
        .into_iter()
        .flat_map(|serve| serve.get_arguments())
        .filter_map(|arg| {
            arg.get_env()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect();
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        let ours = PREFIXES.iter().any(|prefix| name.starts_with(prefix))
            || name.starts_with("RECOVERY__");
        if ours && !known.iter().any(|k| *k == name) {
            bail!(
                "{name} is set and is not a setting of serve (known: {})",
                known.join(", ")
            );
        }
    }
    Ok(())
}

/// The log filter: `RUST_LOG`, or `info` when it is unset. Set and invalid, it is an error naming it; the other
/// commands keep falling back to `info`.
pub(crate) fn log_filter() -> eyre::Result<tracing_subscriber::EnvFilter> {
    match std::env::var("RUST_LOG") {
        Ok(set) if set.is_empty() => bail!("RUST_LOG is set and empty"),
        Ok(set) => tracing_subscriber::EnvFilter::try_new(&set)
            .map_err(|error| eyre::eyre!("RUST_LOG={set:?} is not a log filter: {error}")),
        Err(std::env::VarError::NotPresent) => Ok("info".into()),
        Err(std::env::VarError::NotUnicode(_)) => bail!("RUST_LOG is not UTF-8"),
    }
}

/// The engine of the real process: the import reads the chain's storage from `RPC__HTTP_URL`, the run follows
/// it and the shred stream; both put their figures where the listener reads them.
struct Real {
    args: RunArgs,
    ctx: Ctx,
    service: Arc<Service>,
}

impl Engine for Real {
    type Dapp = Risex;
    type Report = Report;

    fn history_labels(&self) -> &'static [&'static str] {
        LABELS
    }

    fn import_hint(&self) -> &'static str {
        IMPORT
    }

    fn derived_dir(&self) -> &str {
        INDEX_DIR
    }

    async fn import(&mut self) -> eyre::Result<Start> {
        let provider = self.ctx.node.provider.clone();
        let emitters = self.ctx.emitters.clone();
        let rpc = self.args.rpc.clone();
        let snapshot = self.ctx.paths.out_snapshot.clone();
        let log = self.ctx.paths.log.clone().unwrap_or_default();
        let versions = self.args.versions.clone();
        // On a task of its own: the import's reads wait synchronously, so the service cannot stop it between
        // two of them. A process told to stop leaves the task behind and ends (see `main`), with nothing
        // written: the snapshot is written whole or not at all, at the end.
        tokio::spawn(async move {
            let files = ImportFiles {
                roots: ROOTS.as_ref(),
                layout: LAYOUT.as_ref(),
                relayers: None,
                versions: &versions,
            };
            let kept = (snapshot.as_path(), Some(log.as_path()));
            import_at_tip(&provider, &rpc, &emitters, files, kept).await
        })
        .await
        .wrap_err("the import task ended")?
    }

    async fn run(&mut self, start: Start, signals: watch::Receiver<u32>) -> eyre::Result<Report> {
        let stats = Arc::new(StreamStats::default());
        let status = Arc::new(Status::new(Arc::clone(&stats), CONTRACTS_TAG));
        self.service.attach(Arc::clone(&status));
        crate::live_run(&self.args, &self.ctx, start, stats, Some(status), signals).await
    }
}

/// How long the index builder's pass and the history service are given to end after the run has.
const BUILDER_STOP: Duration = Duration::from_secs(10);
const HISTORY_STOP: Duration = Duration::from_secs(5);

/// The service: the listener first (so `/livez` answers through an import), then the lock, the node, the
/// companions and the loop. Returns the exit code; ends the same way in every phase when told to stop, and
/// stops the run, then the builder, then the history service, in that order.
pub(crate) async fn serve(args: ServeArgs) -> eyre::Result<u8> {
    refuse_unknown_variables()?;
    info!(
        app_env = args.app_env.name,
        data = %args.data_dir.display(),
        listen = %args.listen_metrics,
        monitor = args.monitor_enabled,
        shards = args.monitor_shards,
        partition = %args.partition,
        feed = ?args.feed_path,
        index = args.index_enabled,
        api = ?args.api_listen,
        reimport = args.recovery_reimport,
        reimports_per_day = args.recovery_reimports_per_day,
        "settings in effect"
    );
    let run_args = args.run_args()?;
    let data = args.data();
    std::fs::create_dir_all(&data.0)
        .wrap_err_with(|| format!("creating DATA__DIR {}", data.0.display()))?;
    let listener = std::net::TcpListener::bind(args.listen_metrics)
        .wrap_err_with(|| format!("binding LISTEN__METRICS {}", args.listen_metrics))?;
    let service = Arc::new(Service::new(CONTRACTS_TAG));
    let guard = serve_service_on_thread(listener, Arc::clone(&service), run_args.health_limits())
        .wrap_err("starting the listener")?;
    info!(addr = %args.listen_metrics, "serving /livez, /healthz and /metrics");
    // Bound now too, so that the history port answers `503 starting` through an import.
    let api = match args.api_listen {
        Some(addr) => Some(
            tokio::net::TcpListener::bind(addr)
                .await
                .wrap_err_with(|| format!("binding API__LISTEN {addr}"))?,
        ),
        None => None,
    };
    let signals = crate::signals(None)?;
    let paths = run_args.paths();
    // Held for the life of the process, through every run and import it makes.
    let _locks = paths.lock()?;
    // The node may hang: a signal ends the wait, as it ends every other phase.
    let (provider, emitters) = tokio::select! {
        found = crate::provider_of(&run_args.config, &run_args.rpc) => found?,
        () = rise_engine::service::counted(signals.clone(), 1) => return Ok(0),
    };
    let contracts = emitters.contracts()?;
    let node = crate::RpcNode {
        provider,
        orders_manager: contracts.orders_manager,
        perps_manager: contracts.perps_manager,
    };
    let builder = args
        .index_enabled
        .then(|| spawn_builder(data.log(), risex_index::build::IDLE, Arc::clone(&service)))
        .transpose()
        .wrap_err("starting the index builder")?;
    let history = api.map(|listener| {
        spawn_history(
            listener,
            data.log(),
            risex_api::Limits::default(),
            ApiConfig::default(),
        )
    });
    let mut engine = Real {
        args: run_args,
        ctx: Ctx {
            paths,
            emitters,
            node,
        },
        service: Arc::clone(&service),
    };
    let policy = Policy {
        reimport: args.recovery_reimport,
        per_day: args.recovery_reimports_per_day,
    };
    let code = rise_engine::service::serve(&mut engine, &data, policy, &service, signals).await;
    if let Some(builder) = builder {
        builder.stop_within(BUILDER_STOP);
    }
    if let Some(history) = history {
        history.stop(HISTORY_STOP).await;
    }
    drop(guard);
    code
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use clap::{CommandFactory, Parser};

    use crate::{Cli, Command};

    /// `serve`'s and `run`'s arguments from these command lines: serve's are flags here, not variables, since
    /// both go through the same argument and a test that set the environment would race the others.
    fn both(serve: &[&str], run: &[&str]) -> (String, String) {
        let parsed = |args: &[&str]| Cli::try_parse_from(args).unwrap().command;
        let Command::Serve(serve) = parsed(&[&["x", "serve"], serve].concat()) else {
            panic!()
        };
        let Command::Run(run) = parsed(&[&["x", "run"], run].concat()) else {
            panic!()
        };
        (
            format!("{:?}", serve.run_args().unwrap()),
            format!("{run:?}"),
        )
    }

    const URLS: [&str; 4] = [
        "--rpc-http-url=http://node:8545",
        "--rpc-ws-url=ws://node:8546",
        "--rpc=http://node:8545",
        "--ws=ws://node:8546",
    ];

    /// What every `run` below shares: the layout of `/data`, the environment's files, `--import`.
    const LAYOUT: [&str; 11] = [
        "--config=config/mainnet.toml",
        "--versions=config/versions.toml",
        "--snapshot=/data/state.snap",
        "--out-snapshot=/data/state.snap",
        "--out=/data/out",
        "--log=/data/log",
        "--layout=audit/layout/layout.json",
        "--roots=audit/roots.toml",
        "--import",
        "--metrics=0.0.0.0:9090",
        "--monitor-out=/data/out/verdicts.jsonl",
    ];

    /// Each setting gives `run` exactly what the matching flag gives it, and the rest is `run`'s defaults.
    #[test]
    #[expect(clippy::too_many_lines, reason = "one row for each setting")]
    fn every_setting_maps_onto_the_flag_run_would_get() {
        let serve_urls = &URLS[..2];
        let run_urls = &URLS[2..];
        let rows: [(&[&str], &[&str]); 14] = [
            // Not a setting (no variable): `continue` is for verifying a build against a chain whose state it cannot
            // yet carry. A cause is then recorded and gone past, and the state is condemned.
            (
                &["--on-error=continue"],
                &["--monitor", "--on-error", "continue"],
            ),
            (&[], &["--monitor"]),
            (&["--monitor-shards=4"], &["--monitor", "--shards=4"]),
            (&["--partition=1/2"], &["--monitor", "--partition=1/2"]),
            // PLUGINS__ENABLED is `--plugin`, once for each name in the comma-separated list.
            (&["--plugins-enabled=risk"], &["--monitor", "--plugin=risk"]),
            (
                &["--plugins-enabled=risk,risk"],
                &["--monitor", "--plugin=risk", "--plugin=risk"],
            ),
            (
                &["--plugins-enabled=risk,funding"],
                &["--monitor", "--plugin=risk", "--plugin=funding"],
            ),
            // Commas inside a plugin's options are the plugin's: a token that is `key=value` continues the one before
            // it.
            (
                &["--plugins-enabled=stale:max_age_s=5"],
                &["--monitor", "--plugin=stale:max_age_s=5"],
            ),
            (
                &["--plugins-enabled=stale:max_age_s=5,risk,funding"],
                &[
                    "--monitor",
                    "--plugin=stale:max_age_s=5",
                    "--plugin=risk",
                    "--plugin=funding",
                ],
            ),
            (
                &["--plugins-enabled=drift:raise_bps=100,clear_bps=50,blocks=5,stale"],
                &[
                    "--monitor",
                    "--plugin=drift:raise_bps=100,clear_bps=50,blocks=5",
                    "--plugin=stale",
                ],
            ),
            (
                &["--feed-path=/feed/updates.ring", "--feed-size-mb=128"],
                &[
                    "--monitor",
                    "--feed=/feed/updates.ring",
                    "--feed-size=134217728",
                ],
            ),
            (
                &["--listen-metrics=127.0.0.1:9184"],
                &["--monitor", "--metrics=127.0.0.1:9184"],
            ),
            (&["--data-dir=/srv"], &["--monitor"]),
            // Settings that `run` does not have change nothing of its arguments.
            (
                &[
                    "--index-enabled=false",
                    "--api-listen=0.0.0.0:8080",
                    "--recovery-reimport=true",
                    "--recovery-reimports-per-day=1",
                ],
                &["--monitor"],
            ),
        ];
        for (serve, run) in rows {
            let serve = [serve_urls, serve].concat();
            let mut run = [run_urls, &LAYOUT, run].concat();
            if serve.iter().any(|a| a.starts_with("--listen-metrics")) {
                run.retain(|a| *a != "--metrics=0.0.0.0:9090");
            }
            if serve.iter().any(|a| a.starts_with("--data-dir")) {
                let moved: Vec<String> = run.iter().map(|a| a.replace("/data/", "/srv/")).collect();
                let moved: Vec<&str> = moved.iter().map(String::as_str).collect();
                let (s, r) = both(&serve, &moved);
                assert_eq!(s, r, "{serve:?}");
                continue;
            }
            let (s, r) = both(&serve, &run);
            assert_eq!(s, r, "{serve:?}");
        }
        // Without the monitor there is no monitor output either.
        let serve = [serve_urls, &["--monitor-enabled=false"]].concat();
        let run: Vec<&str> = [run_urls, &LAYOUT]
            .concat()
            .into_iter()
            .filter(|a| !a.starts_with("--monitor-out"))
            .collect();
        let (s, r) = both(&serve, &run);
        assert_eq!(s, r);
        // Risk by name alone is the monitor, output included.
        let serve = [
            serve_urls,
            &["--monitor-enabled=false", "--plugins-enabled=risk"],
        ]
        .concat();
        let run = [run_urls, &LAYOUT, &["--plugin=risk"]].concat();
        let (s, r) = both(&serve, &run);
        assert_eq!(s, r);
        // And its feed too: the same flag whether risk is on by `--monitor` or by name.
        let serve = [
            serve_urls,
            &[
                "--monitor-enabled=false",
                "--plugins-enabled=risk",
                "--feed-path=/feed/updates.ring",
            ],
        ]
        .concat();
        let run = [
            run_urls,
            &LAYOUT,
            &["--plugin=risk", "--feed=/feed/updates.ring"],
        ]
        .concat();
        let (s, r) = both(&serve, &run);
        assert_eq!(s, r);
    }

    /// The files `serve` runs on are the data directory's: its run paths come from the arguments it builds for `run`,
    /// and equal the layout it names for the service around the run.
    #[test]
    fn the_run_paths_are_the_data_directorys() {
        let Command::Serve(serve) =
            Cli::try_parse_from(["x", "serve"].into_iter().chain(URLS[..2].iter().copied()))
                .unwrap()
                .command
        else {
            panic!("not a serve")
        };
        let (data, paths) = (serve.data(), serve.run_args().unwrap().paths());
        assert_eq!(paths.out_snapshot, data.snapshot());
        assert_eq!(paths.out, data.out());
        assert_eq!(paths.log, Some(data.log()));
    }

    /// The feed is risk's, whichever way risk is on, and nothing else's: `run` and `serve` ask the same question.
    #[test]
    fn a_feed_needs_risk_by_the_flag_or_by_name() {
        let run = |extra: &[&str]| {
            let args = [
                &[
                    "x",
                    "run",
                    "--config=c",
                    "--ws=ws://n",
                    "--rpc=http://n",
                    "--snapshot=s",
                    "--out-snapshot=s",
                    "--out=o",
                    "--feed=f",
                ],
                extra,
            ]
            .concat();
            let Command::Run(run) = Cli::try_parse_from(args).unwrap().command else {
                panic!()
            };
            run.feed_without_risk()
        };
        assert!(run(&[]));
        assert!(!run(&["--monitor"]));
        assert!(!run(&["--plugin=risk"]));
    }

    /// `K/N` with N at least 1 and K below it: anything else is refused where the flag is read, naming the flag and
    /// the value, for `run` and `serve` alike.
    #[test]
    fn a_partition_that_is_not_k_of_n_is_refused_naming_the_flag_and_the_value() {
        let run = [
            "x",
            "run",
            "--config=c",
            "--ws=ws://n",
            "--rpc=http://n",
            "--snapshot=s",
            "--out-snapshot=s",
            "--out=o",
        ];
        let serve = [
            "x",
            "serve",
            "--rpc-http-url=http://n",
            "--rpc-ws-url=ws://n",
        ];
        for command in [&run[..], &serve[..]] {
            for bad in ["2/2", "1/0", "-1/2", "1", "a/b", ""] {
                let flag = format!("--partition={bad}");
                let error = Cli::try_parse_from([command, &[flag.as_str()]].concat())
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains("--partition") && error.contains(&format!("{bad:?}")),
                    "{error}"
                );
            }
        }
    }

    /// A plugin the binary does not have, and options given to one that takes none, are refused where the flag
    /// is read, with what is known.
    #[test]
    fn a_plugin_that_is_unknown_or_given_options_is_refused_with_what_is_known() {
        let run = |plugin: &str| {
            let args = [
                "x",
                "run",
                "--config=c",
                "--ws=ws://n",
                "--rpc=http://n",
                "--snapshot=s",
                "--out-snapshot=s",
                "--out=o",
                "--plugin",
                plugin,
            ];
            Cli::try_parse_from(args).unwrap_err().to_string()
        };
        assert!(run("nothing").contains("the plugins are risk, funding, limits, stale, drift"));
        assert!(run("risk:shards=2").contains("--shards"));
    }

    /// The documented table: every variable, its flag and its default.
    #[test]
    fn every_variable_is_documented_with_its_default() {
        let table: [(&str, Option<&str>); 15] = [
            ("APP_ENV", Some("mainnet")),
            ("RPC__HTTP_URL", None),
            ("RPC__WS_URL", None),
            ("DATA__DIR", Some("/data")),
            ("LISTEN__METRICS", Some("0.0.0.0:9090")),
            ("MONITOR__ENABLED", Some("true")),
            ("MONITOR__SHARDS", Some("1")),
            ("PARTITION", Some("0/1")),
            ("PLUGINS__ENABLED", None),
            ("FEED__PATH", None),
            ("FEED__SIZE_MB", Some("64")),
            ("INDEX__ENABLED", Some("false")),
            ("API__LISTEN", None),
            ("RECOVERY__REIMPORT", Some("false")),
            ("RECOVERY__REIMPORTS_PER_DAY", Some("3")),
        ];
        let cli = Cli::command();
        let serve = cli.find_subcommand("serve").unwrap();
        let args: Vec<_> = serve
            .get_arguments()
            .filter(|a| a.get_env().is_some())
            .collect();
        assert_eq!(args.len(), table.len());
        for (name, default) in table {
            let arg = args
                .iter()
                .find(|a| a.get_env().unwrap() == name)
                .unwrap_or_else(|| panic!("{name}"));
            let flag = name.to_lowercase().replace("__", "-").replace('_', "-");
            assert_eq!(arg.get_long(), Some(flag.as_str()), "{name}");
            let got: Vec<_> = arg
                .get_default_values()
                .iter()
                .map(|v| v.to_str().unwrap())
                .collect();
            assert_eq!(got, default.into_iter().collect::<Vec<_>>(), "{name}");
        }
    }
}
