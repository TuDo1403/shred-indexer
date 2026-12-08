//! The `log` commands: pack recorded blocks into an event log, and report what a log holds.

use std::{path::PathBuf, time::Instant};

use eyre::WrapErr;
use rise_log::{
    DEFAULT_LEVEL, DEFAULT_SEGMENT_BLOCKS, LoggedBlock, OpenSegment, Reader, encode, sealed_path,
};
use rise_source::{BlockSource, FileSource};
use risex_config::{DEFAULT_VERSIONS, Emitters, Versions};
use risex_index::ranges::{span, subtract};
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
    #[arg(long, default_value = DEFAULT_VERSIONS)]
    pub versions: PathBuf,
    /// Directory of recorded blocks (`<number>.json`).
    #[arg(long)]
    pub dir: PathBuf,
    /// First block packed; at most `--to`.
    #[arg(long)]
    pub from: u64,
    /// Last block packed; at least `--from`.
    #[arg(long)]
    pub to: u64,
    /// The log directory, created if missing. Blocks are appended to what it holds. Refused while a live run
    /// holds the directory (its `LOCK`).
    #[arg(long)]
    pub log: PathBuf,
    /// The zstd level of sealed segments, within the range zstd takes; 0 is zstd's default, and a negative level is
    /// written `--level=-N`.
    #[arg(long, default_value_t = DEFAULT_LEVEL, value_parser = level())]
    pub level: i32,
    /// Blocks per sealed segment.
    #[arg(long, default_value_t = DEFAULT_SEGMENT_BLOCKS, value_parser = clap::value_parser!(u64).range(1..))]
    pub segment_blocks: u64,
}

/// Any level zstd takes, whose range is read when the command is built.
fn level() -> clap::builder::RangedI64ValueParser<i32> {
    let range = rise_log::level_range();
    clap::value_parser!(i32).range(i64::from(*range.start())..=i64::from(*range.end()))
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
    if args.from > args.to {
        eyre::bail!("--from {} is after --to {}", args.from, args.to);
    }
    let emitters = Emitters::load(&args.config)?;
    let versions = Versions::load(&args.versions, &emitters)?;
    let meta = versions.newest().meta(emitters.chain_id());
    let mut source = FileSource::new(&args.dir);
    let _live = rise_log::lock(&args.log)?;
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
    /// The log directory: one that is no log is refused.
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
    /// The files of `segments/` that read as a range but are not named for it: not segments, so not counted.
    pub misnamed: Vec<PathBuf>,
    /// Whether an open segment is there.
    pub open_segment: bool,
    /// Bytes of the sealed segments listed and of the open file.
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

/// The blocks missing between the ranges of `coverage`, ascending, as `(first, last)`: its span less what it holds,
/// which is how the read layer's `gaps` lists a hole in the log too.
pub(crate) fn gaps(coverage: &[(u64, u64)]) -> Vec<(u64, u64)> {
    subtract(span(coverage).as_slice(), coverage)
}

/// Runs `log stat`.
pub fn stat(args: &StatArgs) -> eyre::Result<StatReport> {
    // A mistyped path is no log, not an empty one: `Reader::open` lists nothing for a directory it does not find.
    rise_log::require_log(&args.log)?;
    let reader = Reader::open(&args.log)?;
    let mut report = StatReport {
        coverage: reader.coverage(),
        misnamed: reader.misnamed().iter().map(|m| m.path.clone()).collect(),
        ..StatReport::default()
    };
    report.gaps = gaps(&report.coverage);
    // The sealed segments are the ones the reader lists, `segments` and `bytes` alike: another file in the
    // directory, whatever its name, is not counted.
    let sealed = reader.sealed();
    report.segments = sealed.len() as u64;
    for &(first, last) in &sealed {
        let path = sealed_path(&args.log, first, last);
        report.bytes += std::fs::metadata(&path)
            .wrap_err_with(|| format!("reading {}", path.display()))?
            .len();
    }
    // The same look as the sealed segments above: the disk's error, with the path. `Reader::open` has just opened this
    // file, so only an error that appears between the two looks gets here; a seal between them is not found, below.
    let open = args.log.join(rise_log::OPEN_FILE);
    match std::fs::metadata(&open) {
        Ok(meta) => {
            report.open_segment = true;
            report.bytes += meta.len();
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).wrap_err_with(|| format!("reading {}", open.display())),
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
