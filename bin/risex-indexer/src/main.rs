//! RISEx perps local-state indexer.

use std::{path::PathBuf, process::ExitCode, time::Instant};

use clap::{Args, Parser, Subcommand};
use eyre::{WrapErr, bail};
use risex_indexer::{
    config::Emitters,
    scan::{Report, scan_block},
};
use risex_source::{BlockSource, FileSource, RpcSource, SourceError, write_envelope};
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
    }
}
