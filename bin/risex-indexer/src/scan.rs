//! Decode coverage over a range of blocks.
//!
//! Every log lands in exactly one of three buckets: decoded, undecodable although its emitter is one of
//! ours, or emitted by a contract we do not track. Only the second is a failure: it means a tracked
//! contract emits something the embedded ABI does not describe, which is how a contract upgrade shows up.

use std::{collections::BTreeMap, fmt, path::PathBuf, process::ExitCode, time::Instant};

use alloy::primitives::{Address, B256};
use clap::Args;
use eyre::{WrapErr, bail};
use rise_source::{Block, BlockSource, FileSource, RpcSource, SourceError, write_envelope};
use risex_abi::{decode, event_name};
use risex_config::Emitters;
use tracing::info;
use url::Url;

/// A log from a tracked contract that did not decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undecodable {
    /// Block of the log.
    pub block: u64,
    /// Transaction index within the block.
    pub tx_index: u32,
    /// Configured name of the emitting contract.
    pub emitter: String,
    /// The log's topic0, or `None` for a log without topics.
    pub topic0: Option<B256>,
    /// The decoder's complaint.
    pub reason: String,
}

/// Running totals of a scan.
#[derive(Debug, Default)]
pub struct Report {
    /// Decoded logs by (emitter name, event name).
    pub decoded: BTreeMap<(String, &'static str), u64>,
    /// Logs from tracked contracts that failed to decode.
    pub undecodable: Vec<Undecodable>,
    /// Logs from untracked contracts by (address, topic0).
    pub unconfigured: BTreeMap<(Address, Option<B256>), u64>,
}

impl Report {
    /// True when every log from a tracked contract decoded.
    pub const fn ok(&self) -> bool {
        self.undecodable.is_empty()
    }
}

/// Sorts every log of `block` into `report`.
pub fn scan_block(block: &Block, emitters: &Emitters, report: &mut Report) {
    for tx in &block.txs {
        for log in &tx.logs {
            let topic0 = log.topics().first().copied();
            let Some(emitter) = emitters.name(&log.address) else {
                *report
                    .unconfigured
                    .entry((log.address, topic0))
                    .or_default() += 1;
                continue;
            };
            match decode(log) {
                // `decode` succeeded, so the log has a topic0 and that topic0 has a name.
                Ok(_) => {
                    let name = topic0.as_ref().and_then(event_name).unwrap_or("?");
                    *report
                        .decoded
                        .entry((emitter.to_owned(), name))
                        .or_default() += 1;
                }
                // Only one of our contracts fails the scan for a log it emits that does not decode.
                Err(e) => {
                    if let Some(ours) = emitters.ours(&log.address) {
                        report.undecodable.push(Undecodable {
                            block: block.number,
                            tx_index: tx.tx_index,
                            emitter: ours.to_owned(),
                            topic0,
                            reason: e.to_string(),
                        });
                    }
                }
            }
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let decoded: u64 = self.decoded.values().sum();
        let unconfigured: u64 = self.unconfigured.values().sum();
        writeln!(f, "decoded {decoded}")?;
        for ((emitter, event), n) in &self.decoded {
            writeln!(f, "  {emitter:<20} {event:<34} {n}")?;
        }
        writeln!(f, "unconfigured emitters {unconfigured}")?;
        for ((address, topic0), n) in &self.unconfigured {
            // A name here means an untracked contract emits an event we know: it probably belongs in the config.
            let known = topic0.as_ref().and_then(event_name).unwrap_or("-");
            let topic0 = topic0.map_or_else(|| "none".to_owned(), |t| t.to_string());
            writeln!(f, "  {address} {topic0} {known:<28} {n}")?;
        }
        writeln!(f, "undecodable {}", self.undecodable.len())?;
        for u in &self.undecodable {
            let topic0 = u
                .topic0
                .map_or_else(|| "none".to_owned(), |t| t.to_string());
            writeln!(
                f,
                "  block {} tx {} {} {topic0}: {}",
                u.block, u.tx_index, u.emitter, u.reason
            )?;
        }
        Ok(())
    }
}

/// Arguments of the `scan` command.
#[derive(Debug, Args)]
pub struct ScanArgs {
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
    ) -> eyre::Result<Result<rise_source::Block, SourceError>> {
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

/// Runs the `scan` command: decodes every log of a range of blocks and reports the buckets. Exits 1 when a tracked
/// log did not decode, or when the source ran out before `--to`: the coverage is then printed, of a shorter range.
pub async fn scan(args: ScanArgs) -> eyre::Result<ExitCode> {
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
    let mut ran_out = false;
    for number in args.from..=args.to {
        match source.block(number).await? {
            Ok(block) => scan_block(&block, &emitters, &mut report),
            // The range runs past what the source has. Report what was scanned instead of failing empty-handed,
            // and exit 1: the coverage printed is not that of the range asked for.
            Err(SourceError::NotYetAvailable(_)) => {
                eprintln!("block {number} is not available; stopping after {scanned} blocks");
                ran_out = true;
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
    Ok(if report.ok() && !ran_out {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
