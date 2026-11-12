//! RISEx perps local-state indexer.

use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use alloy::providers::{Provider, RootProvider};
use clap::{Args, Parser, Subcommand};
use eyre::{WrapErr, bail};
use risex_indexer::{
    books::OrderBook,
    config::Emitters,
    run::{OnError, RunOptions},
    scan::{Report, scan_block},
};
use risex_source::{
    BlockSource, FileSource, RpcSource, SourceError,
    shred::{StreamConfig, StreamStats, run_stream_with_stats},
    write_envelope,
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
    /// Follow the live shred stream, printing totals and optionally recording one audit row per shred.
    /// Exits 1 if no shred arrived, a frame did not parse, the node reported an error, or a tracked contract
    /// emitted a log that does not decode.
    Tail(TailArgs),
    /// Follow the chain live: apply shreds to a pending state as they arrive and check every block against
    /// its sealed receipts. Prints a JSON report. Exits 1 if pending ever differed from a block sealed from
    /// shreds, or from the sealed state at the end.
    Follow(FollowArgs),
    /// Run the reducer live from a snapshot: catch up from receipts, follow shreds, and write the sealed
    /// state as a snapshot at the end. Prints a JSON report. Exits 2, without writing the state, when the
    /// sealed state could no longer be trusted (see `--on-error`); 1 if errors were recorded, pending
    /// differed from the sealed state at the end, or the run stopped before a block sealed from shreds.
    Run(RunArgs),
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Config file naming the chain the endpoints must serve.
    #[arg(long)]
    config: PathBuf,
    /// The snapshot to start from.
    #[arg(long)]
    snapshot: PathBuf,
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

/// Starts the shred stream and builds the stop signal: `seconds` from now, or Ctrl-C. The returned
/// closure stops the stream and logs what it dropped.
fn live(
    ws: Url,
    seconds: Option<u64>,
) -> (
    mpsc::Receiver<risex_source::shred::StreamItem>,
    impl Future<Output = ()>,
    impl AsyncFnOnce(),
) {
    // Sized for a burst: a full channel delays the stream task and with it the receive times of shreds.
    let (items_tx, items) = mpsc::channel(4096);
    let (stop_tx, stop_rx) = watch::channel(false);
    let stats = Arc::new(StreamStats::default());
    let stream = tokio::spawn(run_stream_with_stats(
        StreamConfig::new(ws),
        items_tx,
        stop_rx,
        Arc::clone(&stats),
    ));
    let stop = async move {
        // With no limit the deadline is far enough away to never fire.
        let deadline = tokio::time::sleep(Duration::from_secs(seconds.unwrap_or(u64::MAX / 4)));
        tokio::select! {
            () = deadline => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    };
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
    (items, stop, close)
}

async fn run(args: RunArgs) -> eyre::Result<ExitCode> {
    let (provider, emitters) = provider_of(&args.config, &args.rpc).await?;
    let address = |name: &str| {
        emitters
            .address(name)
            .ok_or_else(|| eyre::eyre!("the config names no `{name}`"))
    };
    let books = OrderBook {
        provider,
        orders_manager: address("orders_manager")?,
        perps_manager: address("perps_manager")?,
    };
    let paths = risex_indexer::run::RunPaths {
        snapshot: args.snapshot,
        out_snapshot: args.out_snapshot,
        out: args.out,
    };
    let options = RunOptions {
        chain_id: emitters.chain_id(),
        on_error: args.on_error,
        tracked: emitters,
    };
    let (items, stop, close) = live(args.ws, args.seconds);
    let source = risex_indexer::run::Ahead::new(RpcSource::new(args.rpc), CATCH_UP_FETCHES);
    let report =
        risex_indexer::run::run(&paths, &options, items, source, &books, SEALED_POLL, stop).await;
    close().await;
    let report = report?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(ExitCode::from(report.exit_code()))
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

    let (items, stop, close) = live(args.ws, args.seconds);
    let report =
        risex_indexer::follow::run(start, items, RpcSource::new(args.rpc), SEALED_POLL, stop).await;
    close().await;
    let report = report?;
    let json = serde_json::to_string_pretty(&report)?;
    println!("{json}");
    if let Some(path) = &args.out {
        std::fs::write(path, &json).wrap_err_with(|| format!("writing {}", path.display()))?;
    }
    Ok(
        if report.digests_equal && report.seal_digest_mismatches == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        },
    )
}

#[derive(Debug, Args)]
struct TailArgs {
    /// Config file listing the tracked contracts.
    #[arg(long)]
    config: PathBuf,
    /// WebSocket endpoint serving the `shreds` subscription.
    #[arg(long)]
    ws: Url,
    /// Append one JSON line per shred that touched a tracked contract to this file.
    #[arg(long)]
    audit: Option<PathBuf>,
    /// Stop after this many seconds. Without it, runs until Ctrl-C.
    #[arg(long)]
    seconds: Option<u64>,
}

async fn tail(args: TailArgs) -> eyre::Result<ExitCode> {
    let emitters = Emitters::load(&args.config)?;
    let totals = risex_indexer::tail::run(&emitters, args.ws, args.audit, args.seconds).await?;
    Ok(if totals.healthy() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[derive(Debug, Args)]
struct ScanArgs {
    /// Config file listing the tracked contracts.
    #[arg(long)]
    config: PathBuf,
    /// Read recorded blocks from this directory.
    #[arg(long, conflicts_with = "rpc", required_unless_present = "rpc")]
    dir: Option<PathBuf>,
    /// Read blocks from this JSON-RPC endpoint.
    #[arg(long)]
    rpc: Option<Url>,
    /// First block, inclusive.
    #[arg(long)]
    from: u64,
    /// Last block, inclusive.
    #[arg(long)]
    to: u64,
    /// Also write each fetched block to this directory as `<number>.json`.
    #[arg(long, requires = "rpc")]
    record: Option<PathBuf>,
}

/// The two places a scan can read from. An enum, not a trait object: `BlockSource` returns an unnamed future.
enum Source {
    File(FileSource),
    Rpc {
        source: RpcSource,
        record: Option<PathBuf>,
    },
}

impl Source {
    async fn block(
        &mut self,
        number: u64,
    ) -> eyre::Result<Result<risex_source::Block, SourceError>> {
        match self {
            Self::File(source) => Ok(source.block(number).await),
            Self::Rpc {
                source,
                record: None,
            } => Ok(source.block(number).await),
            Self::Rpc {
                source,
                record: Some(dir),
            } => {
                let (block, receipts) = match source.block_and_receipts(number).await {
                    Ok(found) => found,
                    Err(e) => return Ok(Err(e)),
                };
                let path = dir.join(format!("{number}.json"));
                std::fs::write(
                    &path,
                    write_envelope(number, block.hash, block.timestamp, &receipts),
                )
                .wrap_err_with(|| format!("writing {}", path.display()))?;
                Ok(Ok(block))
            }
        }
    }
}

async fn scan(args: ScanArgs) -> eyre::Result<ExitCode> {
    if args.from > args.to {
        bail!("--from {} is after --to {}", args.from, args.to);
    }
    let emitters = Emitters::load(&args.config)?;
    let mut source = match (args.dir, args.rpc) {
        (Some(dir), _) => Source::File(FileSource::new(dir)),
        (None, Some(url)) => {
            if let Some(dir) = &args.record {
                std::fs::create_dir_all(dir)
                    .wrap_err_with(|| format!("creating {}", dir.display()))?;
            }
            Source::Rpc {
                source: RpcSource::new(url),
                record: args.record,
            }
        }
        (None, None) => bail!("one of --dir or --rpc is required"),
    };

    let mut report = Report::default();
    let started = Instant::now();
    let mut scanned = 0u64;
    for number in args.from..=args.to {
        match source.block(number).await? {
            Ok(block) => scan_block(&block, &emitters, &mut report),
            // The range runs past what the source has. Report what was scanned instead of failing empty-handed.
            Err(SourceError::NotYetAvailable(_)) => {
                eprintln!("block {number} is not available; stopping after {scanned} blocks");
                break;
            }
            Err(e) => return Err(e).wrap_err_with(|| format!("block {number}")),
        }
        scanned += 1;
        if scanned.is_multiple_of(100) {
            let rate = scanned as f64 / started.elapsed().as_secs_f64();
            info!(
                scanned,
                block = number,
                blocks_per_sec = format_args!("{rate:.1}"),
                "scanning"
            );
        }
    }

    println!("blocks {scanned} (chain {})", emitters.chain_id());
    print!("{report}");
    Ok(if report.ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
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
        Command::Tail(args) => tail(args).await,
        Command::Follow(args) => follow(args).await,
        Command::Run(args) => run(args).await,
    }
}
