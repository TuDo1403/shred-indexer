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
use rise_engine::service::counted;
use rise_source::{
    RpcSource,
    shred::{StateChanges, StreamConfig, StreamStats, run_stream_with_stats},
};
use risex_config::Emitters;
use risex_indexer::scan::{ScanArgs, scan};
use tokio::sync::{mpsc, watch};
use tracing::info;
use url::Url;

mod backfill_cmd;
mod index_cmd;
mod on_error;
mod replay_cmd;
mod run_cmd;
mod serve_cmd;

use backfill_cmd::{BackfillArgs, backfill};
use index_cmd::{IndexArgs, index};
use run_cmd::{RunArgs, run};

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
    /// the log. Prints a JSON report. Exits 1 if it could not read the log or write the store (a standing builder
    /// does not exit for that: it says it, counts it and tries again at the next pass). A part of a pass that
    /// failed is a warning and the event tables are indexed all the same (`remaining_blocks` counts the blocks the
    /// `acct` table lacks): the inexact pass (a damaged anchor, or a reducer error met while it indexes the inexact
    /// positions and the history) and the newest anchor's registry (a damaged anchor, or anchors that cannot be
    /// listed). Under `--once` such a failure is also exit 1, after the report. A range whose anchor another reducer
    /// wrote is set aside, which is no failure.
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

/// How often the next sealed block is asked for while the node does not have it yet.
const SEALED_POLL: Duration = Duration::from_millis(200);

/// A provider for `rpc`, after checking that it serves the chain the config is for, with the config's emitters. A
/// start checks the state's contracts and tokens against them (`Emitters::fits`), not this.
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

/// Binds the metrics address `addr`, given by `setting` (`--metrics`, or `serve`'s `LISTEN__METRICS`: an error names
/// it), says where it is bound (`:0` says its port) and has `serve` serve it, on a thread of its own: the bind, the
/// line and the errors of every command that serves metrics. Bound before the work starts: an address in use is an
/// error now, not a missing series later.
fn serve_metrics<G>(
    setting: &str,
    addr: std::net::SocketAddr,
    says: &str,
    serve: impl FnOnce(std::net::TcpListener) -> std::io::Result<G>,
) -> eyre::Result<G> {
    let listener =
        std::net::TcpListener::bind(addr).wrap_err_with(|| format!("binding {setting} {addr}"))?;
    info!(addr = %listener.local_addr()?, "serving {says}");
    serve(listener).wrap_err("starting the metrics listener")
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
    use rise_engine::host::BATCH;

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

    /// `index --once` exits 1 on every failure the service counts (`operations.md`, section 8): the help names each,
    /// the anchors that cannot be listed among them.
    #[test]
    fn the_help_of_index_names_every_failure_once_exits_one_on() {
        use clap::CommandFactory;
        let mut cli = Cli::command();
        let text = cli.find_subcommand_mut("index").unwrap().render_long_help();
        // Words only: clap wraps the help wherever the width ends.
        let help = text
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for failure in [
            "a damaged anchor",
            "a reducer error",
            "anchors that cannot be listed",
        ] {
            assert!(help.contains(failure), "{failure}\n{help}");
        }
    }

    /// `run --import` does not import over a snapshot that cannot be read, and registers the import as an anchor: the
    /// help of the flag says both.
    #[test]
    fn the_help_of_run_import_says_what_it_excludes_and_registers() {
        use clap::CommandFactory;
        let mut cli = Cli::command();
        let text = cli.find_subcommand_mut("run").unwrap().render_long_help();
        let help = text
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for said in [
            "cannot be read, which fails the start",
            "register it as an anchor",
        ] {
            assert!(help.contains(said), "{said}\n{help}");
        }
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
