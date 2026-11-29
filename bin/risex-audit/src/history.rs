//! The `history` commands: keep an anchor, write the history snapshots a log directory lacks, ask for the
//! state at a block or after a transaction, and report what the directory covers.

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use alloy::primitives::B256;
use eyre::WrapErr;
use rise_history::{Coverage, Stop, snapshot_blocks, snapshot_path};
use rise_log::Reader;
use rise_store::{FileLock, LockError};
use risex_dapp::Risex;
use serde::Serialize;

/// The `history` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum HistoryCommand {
    /// Keep a snapshot imported from the chain (`bootstrap`) as the anchor of its block.
    Anchor(AnchorArgs),
    /// Write the history snapshots each state range lacks, by one replay from the range's anchor.
    Snapshots(SnapshotsArgs),
    /// Write the state at a block, or after a transaction of it, as a snapshot that `diff-snapshots` reads.
    StateAt(StateAtArgs),
    /// Print the anchors, the stops, the state ranges, what the log holds and its gaps, and the history
    /// snapshots.
    Status(StatusArgs),
}

/// Arguments of `history anchor`.
#[derive(Debug, clap::Args)]
pub struct AnchorArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// The snapshot to keep, as `bootstrap` wrote it.
    #[arg(long)]
    pub snapshot: PathBuf,
}

/// What `history anchor` kept.
#[derive(Debug, Serialize)]
pub struct AnchorReport {
    /// The block the anchor is of.
    pub block: u64,
}

/// The live run's lock on the log directory. `anchor` and `snapshots` write the history files the live run
/// writes too, so they are refused while it is held rather than being a second writer of one directory.
fn live_lock(log: &Path) -> eyre::Result<FileLock> {
    FileLock::acquire(&log.join("LOCK")).map_err(|error| {
        let held = matches!(error, LockError::Held(_));
        let report = eyre::Report::new(error);
        if held {
            report.wrap_err("another process holds the log directory: stop it, or wait for it, before writing history files")
        } else {
            report
        }
    })
}

/// Runs `history anchor`.
pub fn anchor(args: &AnchorArgs) -> eyre::Result<AnchorReport> {
    let _live = live_lock(&args.log)?;
    Ok(AnchorReport {
        block: rise_history::add_anchor::<Risex>(&args.log, &args.snapshot)?,
    })
}

/// Arguments of `history snapshots`.
#[derive(Debug, clap::Args)]
pub struct SnapshotsArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// A snapshot at every block whose number is a multiple of this.
    #[arg(long, default_value_t = 3_600, value_parser = clap::value_parser!(u64).range(1..))]
    pub every: u64,
}

/// What `history snapshots` wrote.
#[derive(Debug, Serialize)]
pub struct SnapshotsReport {
    /// Snapshots written; those already there are kept.
    pub written: u64,
    /// How long the replay took, milliseconds.
    pub millis: u64,
}

/// Runs `history snapshots`.
pub fn snapshots(args: &SnapshotsArgs) -> eyre::Result<SnapshotsReport> {
    let _live = live_lock(&args.log)?;
    let began = Instant::now();
    let history = risex_dapp::history::open(&args.log)?;
    rise_log::warn_misnamed(history.misnamed());
    let written = history.fill_snapshots(args.every)?;
    Ok(SnapshotsReport {
        written,
        millis: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

/// Arguments of `history state-at`.
#[derive(Debug, clap::Args)]
pub struct StateAtArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// The block.
    #[arg(long)]
    pub block: u64,
    /// The state after this transaction of the block; without it, after the whole block.
    #[arg(long)]
    pub tx: Option<u32>,
    /// Where the state is written, in the format `diff-snapshots` reads.
    #[arg(long)]
    pub out_snapshot: PathBuf,
}

/// Where a `state-at` answer came from.
#[derive(Debug, Serialize)]
pub struct StateAtReport {
    /// The block.
    pub block: u64,
    /// Its hash.
    pub hash: B256,
    /// The transaction index asked for, if any.
    pub tx_index: Option<u32>,
    /// The block the replay started from.
    pub from: u64,
    /// Blocks applied from there.
    pub replayed: u64,
    /// Time to find and replay the state, milliseconds, not counting the write.
    pub millis: u64,
}

/// Runs `history state-at`.
pub fn state_at(args: &StateAtArgs) -> eyre::Result<StateAtReport> {
    let history = risex_dapp::history::open(&args.log)?;
    rise_log::warn_misnamed(history.misnamed());
    let began = Instant::now();
    let at = history.state_at(args.block, args.tx)?;
    let millis = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    rise_store::write(
        &args.out_snapshot,
        &risex_state::reducer_version(),
        at.chain_id,
        at.block,
        at.hash,
        at.timestamp,
        &at.state,
    )
    .wrap_err_with(|| format!("writing {}", args.out_snapshot.display()))?;
    Ok(StateAtReport {
        block: at.block,
        hash: at.hash,
        tx_index: at.tx_index,
        from: at.from,
        replayed: at.replayed,
        millis,
    })
}

/// Arguments of `history status`.
#[derive(Debug, clap::Args)]
pub struct StatusArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
}

/// A range of blocks that have state.
#[derive(Debug, Serialize)]
pub struct RangeRow {
    /// The anchor's block.
    pub anchor: u64,
    /// The last block with state.
    pub last: u64,
}

/// What `history status` found.
#[derive(Debug, Serialize)]
pub struct StatusReport {
    /// Blocks of the anchors.
    pub anchors: Vec<u64>,
    /// Where state stopped.
    pub stops: Vec<Stop>,
    /// The ranges that have state.
    pub state_ranges: Vec<RangeRow>,
    /// Inclusive ranges the log holds.
    pub log_coverage: Vec<(u64, u64)>,
    /// Ranges missing between the first and the last block the log holds.
    pub log_gaps: Vec<(u64, u64)>,
    /// History snapshot files.
    pub snapshots: u64,
    /// Their size on disk.
    pub snapshot_bytes: u64,
}

/// Runs `history status`.
pub fn status(args: &StatusArgs) -> eyre::Result<StatusReport> {
    let reader = Reader::open(&args.log)?;
    rise_log::warn_misnamed(reader.misnamed());
    let log_coverage = reader.coverage();
    let coverage = Coverage::load(&args.log)?;
    let blocks = snapshot_blocks(&args.log);
    let snapshot_bytes = blocks
        .iter()
        .map(|block| Ok(std::fs::metadata(snapshot_path(&args.log, *block))?.len()))
        .sum::<eyre::Result<u64>>()?;
    Ok(StatusReport {
        anchors: coverage.anchors().to_vec(),
        stops: coverage.stops().to_vec(),
        state_ranges: coverage
            .state_ranges(&log_coverage)
            .into_iter()
            .map(|r| RangeRow {
                anchor: r.anchor,
                last: r.last,
            })
            .collect(),
        log_gaps: crate::log::gaps(&log_coverage),
        log_coverage,
        snapshots: blocks.len() as u64,
        snapshot_bytes,
    })
}
