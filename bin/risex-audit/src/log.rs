//! The `log` commands: pack recorded blocks into an event log, and report what a log holds.

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use eyre::WrapErr;
use rise_log::{DEFAULT_LEVEL, LoggedBlock, OpenSegment, Reader, encode};
use rise_source::{BlockSource, FileSource};
use risex_config::{Emitters, Versions};
use serde::Serialize;

/// The `log` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum LogCommand {
    /// Write recorded blocks into an event log, sealing segments as the live writer does.
    Pack(PackArgs),
    /// Print what a log holds: coverage, gaps, size on disk and what is stored. Reads every block, which
    /// verifies every sealed segment's checksum.
    Stat(StatArgs),
}

/// Arguments of `log pack`.
#[derive(Debug, clap::Args)]
pub struct PackArgs {
    /// Config file naming the chain and the tracked contracts.
    #[arg(long)]
    pub config: PathBuf,
    /// The contract versions file; the log's header comes from its newest entry.
    #[arg(long, default_value = "config/versions.toml")]
    pub versions: PathBuf,
    /// Directory of recorded blocks (`<number>.json`).
    #[arg(long)]
    pub dir: PathBuf,
    /// First block packed.
    #[arg(long)]
    pub from: u64,
    /// Last block packed.
    #[arg(long)]
    pub to: u64,
    /// The log directory, created if missing. Blocks are appended to what it holds.
    #[arg(long)]
    pub log: PathBuf,
    /// The zstd level of sealed segments.
    #[arg(long, default_value_t = DEFAULT_LEVEL)]
    pub level: i32,
    /// Blocks per sealed segment.
    #[arg(long, default_value_t = 1_000, value_parser = clap::value_parser!(u64).range(1..))]
    pub segment_blocks: u64,
}

/// What `log pack` wrote.
#[derive(Debug, Default, Serialize)]
pub struct PackReport {
    /// Blocks appended.
    pub blocks: u64,
    /// Transactions stored: those with a log of a tracked contract.
    pub txs: u64,
    /// Logs stored.
    pub logs: u64,
    /// The block records' bytes before compression.
    pub raw_bytes: u64,
    /// Segments sealed.
    pub segments_sealed: u64,
    /// Time spent sealing, summed, milliseconds.
    pub seal_millis: u64,
}

/// Runs `log pack`.
pub async fn pack(args: PackArgs) -> eyre::Result<PackReport> {
    let emitters = Emitters::load(&args.config)?;
    let versions = Versions::load(&args.versions, &emitters)?;
    let meta = versions.meta(versions.newest(), emitters.chain_id());
    let mut source = FileSource::new(&args.dir);
    let mut open = OpenSegment::open(&args.log, &meta)?;
    let mut report = PackReport::default();
    let mut scratch = Vec::new();
    for number in args.from..=args.to {
        let block = source
            .block(number)
            .await
            .wrap_err_with(|| format!("recorded block {number}"))?;
        let stored = LoggedBlock::from_block(&block, &meta.tracked);
        scratch.clear();
        encode(&stored, &meta.tracked, &mut scratch)?;
        report.raw_bytes += scratch.len() as u64;
        report.blocks += 1;
        report.txs += stored.txs.len() as u64;
        report.logs += stored.txs.iter().map(|t| t.logs.len() as u64).sum::<u64>();
        open.append(&stored)?;
        if open
            .range()
            .is_some_and(|(first, last)| last - first + 1 >= args.segment_blocks)
        {
            let began = Instant::now();
            open.seal(args.level)?;
            report.seal_millis += u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
            report.segments_sealed += 1;
            open = OpenSegment::open(&args.log, &meta)?;
        }
    }
    Ok(report)
}

/// Arguments of `log stat`.
#[derive(Debug, clap::Args)]
pub struct StatArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
}

/// What `log stat` found.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct StatReport {
    /// Inclusive ranges the log holds, ascending.
    pub coverage: Vec<(u64, u64)>,
    /// Ranges missing between the first and the last block held.
    pub gaps: Vec<(u64, u64)>,
    /// Sealed segments.
    pub segments: u64,
    /// Whether an open segment is there.
    pub open_segment: bool,
    /// Bytes of segment files on disk.
    pub bytes: u64,
    /// Blocks held.
    pub blocks: u64,
    /// `bytes` over `blocks`.
    pub bytes_per_block: u64,
    /// Transactions stored.
    pub txs: u64,
    /// Logs stored.
    pub logs: u64,
    /// Time to read and decode every block, milliseconds.
    pub read_millis: u64,
}

/// The size of every file in `dir` whose name ends in `.rxl`.
fn rxl_sizes(dir: &Path) -> eyre::Result<Vec<u64>> {
    let mut sizes = Vec::new();
    for entry in std::fs::read_dir(dir).wrap_err_with(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(".rxl") {
            sizes.push(entry.metadata()?.len());
        }
    }
    Ok(sizes)
}

/// The blocks missing between the ranges of `coverage`, ascending, as `(first, last)`.
pub(crate) fn gaps(coverage: &[(u64, u64)]) -> Vec<(u64, u64)> {
    coverage
        .windows(2)
        .map(|w| (w[0].1 + 1, w[1].0 - 1))
        .collect()
}

/// Runs `log stat`.
pub fn stat(args: &StatArgs) -> eyre::Result<StatReport> {
    let reader = Reader::open(&args.log)?;
    let mut report = StatReport {
        coverage: reader.coverage(),
        ..StatReport::default()
    };
    report.gaps = gaps(&report.coverage);
    let sealed = rxl_sizes(&args.log.join(rise_log::SEGMENTS_DIR))?;
    report.segments = sealed.len() as u64;
    report.bytes = sealed.iter().sum();
    if let Ok(open) = std::fs::metadata(args.log.join(rise_log::OPEN_FILE)) {
        report.open_segment = true;
        report.bytes += open.len();
    }
    let began = Instant::now();
    for &(first, last) in &report.coverage {
        for block in reader.blocks(first, last) {
            let block = block?;
            report.blocks += 1;
            report.txs += block.txs.len() as u64;
            report.logs += block.txs.iter().map(|t| t.logs.len() as u64).sum::<u64>();
        }
    }
    report.read_millis = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    report.bytes_per_block = report.bytes.checked_div(report.blocks).unwrap_or(0);
    Ok(report)
}
