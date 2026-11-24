//! `shred-indexer serve`: the service as one command, configured from environment variables.
//!
//! Every setting is a variable with a default, named `SECTION__KEY` as the bridge's are, and also a flag of the
//! same name in kebab case that wins over it (clap's order). A variable that is set but does not parse ends the
//! start with an error naming it; nothing falls back to a default. Everything the run writes is under one
//! directory, in a fixed layout ([`DataDir`]). The settings map onto the arguments `run` would get from the
//! matching flags ([`ServeArgs::run_args`]), so the two commands run the same code.

use std::{net::SocketAddr, path::PathBuf};

use clap::{ArgAction, Args};
use eyre::bail;
use url::Url;

use crate::{OnError, RunArgs};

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

/// The data directory's layout: everything a run writes, under one path.
#[derive(Debug, Clone)]
pub(crate) struct DataDir(pub(crate) PathBuf);

impl DataDir {
    /// The event log: its segments, anchors, history snapshots, stops (`coverage.json`) and index.
    pub(crate) fn log(&self) -> PathBuf {
        self.0.join("log")
    }

    /// The indexer's own snapshot: read at the start, written every few minutes and at the end.
    pub(crate) fn snapshot(&self) -> PathBuf {
        self.0.join("state.snap")
    }

    /// The reports: `errors.jsonl`, `inexact.jsonl`, the monitor's verdicts, the last run's report.
    pub(crate) fn out(&self) -> PathBuf {
        self.0.join("out")
    }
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
    /// Everything the service writes: `log/`, `state.snap`, `out/`, `recovery.json`.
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
    #[arg(long, env = "MONITOR__ENABLED", value_name = "MONITOR__ENABLED", default_value_t = true, action = ArgAction::Set)]
    pub(crate) monitor_enabled: bool,
    /// How many shards the monitor splits the accounts into.
    #[arg(long, env = "MONITOR__SHARDS", value_name = "MONITOR__SHARDS", default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=256))]
    pub(crate) monitor_shards: u64,
    /// The monitor's feed ring, for readers in other processes (`run --feed`); put it on a memory volume.
    /// Unset: no feed.
    #[arg(long, env = "FEED__PATH", value_name = "FEED__PATH")]
    pub(crate) feed_path: Option<PathBuf>,
    /// The feed ring's size, in MiB.
    #[arg(long, env = "FEED__SIZE_MB", value_name = "FEED__SIZE_MB", default_value_t = 64, value_parser = clap::value_parser!(u64).range(1..=(1 << 20)))]
    pub(crate) feed_size_mb: u64,
    /// Keep the index store under `log/index` current on a thread of the process (`index`).
    #[arg(long, env = "INDEX__ENABLED", value_name = "INDEX__ENABLED", default_value_t = true, action = ArgAction::Set)]
    pub(crate) index_enabled: bool,
    /// Serve the account history here (`api`), for example `0.0.0.0:8080`. Unset: no history service.
    #[arg(long, env = "API__LISTEN", value_name = "API__LISTEN")]
    pub(crate) api_listen: Option<SocketAddr>,
    /// After a stop on a cause, import the chain's state again instead of staying parked.
    #[arg(long, env = "RECOVERY__REIMPORT", value_name = "RECOVERY__REIMPORT", default_value_t = false, action = ArgAction::Set)]
    pub(crate) recovery_reimport: bool,
    /// With `RECOVERY__REIMPORT`, the most imports in any 24 hours; past it the service parks.
    #[arg(long, env = "RECOVERY__REIMPORTS_PER_DAY", value_name = "RECOVERY__REIMPORTS_PER_DAY", default_value_t = 3, value_parser = clap::value_parser!(u32).range(0..=100))]
    pub(crate) recovery_reimports_per_day: u32,
}

impl ServeArgs {
    /// The data directory's layout.
    pub(crate) fn data(&self) -> DataDir {
        DataDir(self.data_dir.clone())
    }

    /// The arguments `run` would get from the flags matching these settings: the data directory's layout,
    /// `--import` (used only when the directory is empty) and today's defaults for the rest.
    pub(crate) fn run_args(&self) -> eyre::Result<RunArgs> {
        if self.feed_path.is_some() && !self.monitor_enabled {
            bail!("FEED__PATH is set and MONITOR__ENABLED is false: the feed is the monitor's");
        }
        if self.data_dir.as_os_str().is_empty() {
            bail!("DATA__DIR is empty");
        }
        let data = self.data();
        let monitor = self.monitor_enabled;
        Ok(RunArgs {
            config: self.app_env.config.into(),
            snapshot: Some(data.snapshot()),
            ws: self.rpc_ws_url.clone(),
            rpc: self.rpc_http_url.clone(),
            seconds: None,
            out_snapshot: data.snapshot(),
            out: data.out(),
            on_error: OnError::Stop,
            snapshot_every: 600,
            history_every: 3_600,
            log: Some(data.log()),
            versions: self.app_env.versions.into(),
            log_segment_blocks: 1_000,
            log_queue: 600,
            monitor,
            shards: self.monitor_shards,
            monitor_no_wake: false,
            monitor_queue: 1_024,
            monitor_out: monitor.then(|| data.out().join("verdicts.jsonl")),
            monitor_batch: 32,
            feed: self.feed_path.clone(),
            feed_size: self.feed_size_mb << 20,
            feed_full_every: 10,
            layout: Some(LAYOUT.into()),
            roots: Some(ROOTS.into()),
            import: true,
            relayers: None,
            metrics: Some(self.listen_metrics),
            health_shred_silence: 30,
        })
    }
}

/// The log filter: `RUST_LOG`, or `info` when it is unset. Set and invalid, it is an error naming it; the other
/// commands keep falling back to `info`.
pub(crate) fn log_filter() -> eyre::Result<tracing_subscriber::EnvFilter> {
    match std::env::var("RUST_LOG") {
        Ok(set) => tracing_subscriber::EnvFilter::try_new(&set)
            .map_err(|error| eyre::eyre!("RUST_LOG={set:?} is not a log filter: {error}")),
        Err(std::env::VarError::NotPresent) => Ok("info".into()),
        Err(std::env::VarError::NotUnicode(_)) => bail!("RUST_LOG is not UTF-8"),
    }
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
    fn every_setting_maps_onto_the_flag_run_would_get() {
        let serve_urls = &URLS[..2];
        let run_urls = &URLS[2..];
        let rows: [(&[&str], &[&str]); 6] = [
            (&[], &["--monitor"]),
            (&["--monitor-shards=4"], &["--monitor", "--shards=4"]),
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
    }

    /// The documented table: every variable, its flag and its default.
    #[test]
    fn every_variable_is_documented_with_its_default() {
        let table: [(&str, Option<&str>); 13] = [
            ("APP_ENV", Some("mainnet")),
            ("RPC__HTTP_URL", None),
            ("RPC__WS_URL", None),
            ("DATA__DIR", Some("/data")),
            ("LISTEN__METRICS", Some("0.0.0.0:9090")),
            ("MONITOR__ENABLED", Some("true")),
            ("MONITOR__SHARDS", Some("1")),
            ("FEED__PATH", None),
            ("FEED__SIZE_MB", Some("64")),
            ("INDEX__ENABLED", Some("true")),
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
