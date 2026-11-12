//! The `stats` command: how large a snapshot's order books are. The numbers decide whether the book's
//! prefix scans and its settlement walk need an index.

use std::path::PathBuf;

use eyre::WrapErr;
use risex_state::state::State;
use serde::Serialize;

/// Sizes of one state. Percentiles are over all levels of all books (nearest rank).
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct StateStats {
    /// Order-book mirrors held.
    pub books: u16,
    /// Levels, over all books.
    pub levels: u64,
    /// Levels of the book that has most.
    pub levels_max_per_book: u64,
    /// Resting orders, over all books.
    pub orders: u64,
    /// Entries (tombstones included) of the longest level.
    pub level_entries_max: u64,
    /// 99th percentile of a level's entries.
    pub level_entries_p99: u64,
    /// Tombstones in front of the first live entry of the level that has most.
    pub leading_tombstones_max: u64,
    /// 99th percentile of a level's leading tombstones.
    pub leading_tombstones_p99: u64,
    /// Fill segments not yet settled, over all books.
    pub pending_segments: u64,
    /// Positions held: one per (market, user) the views fold over.
    pub legs: u64,
}

/// The value at the 99th percentile of `values` (nearest rank); 0 when there is none.
fn p99(values: &mut [u64]) -> u64 {
    values.sort_unstable();
    let rank = (values.len() * 99).div_ceil(100);
    rank.checked_sub(1).map_or(0, |index| values[index])
}

/// Measures `state`.
pub fn state_stats(state: &State) -> StateStats {
    let mut stats = StateStats {
        legs: state.positions().count() as u64,
        ..StateStats::default()
    };
    let (mut entries, mut leading) = (Vec::new(), Vec::new());
    for (_, book) in state.books() {
        stats.books += 1;
        stats.orders += book.orders().count() as u64;
        let mut levels = 0;
        for (_, level) in book.levels() {
            levels += 1;
            stats.pending_segments += level.segments.len() as u64;
            entries.push(level.entries.len() as u64);
            leading.push(level.entries.iter().take_while(|id| **id == 0).count() as u64);
        }
        stats.levels += levels;
        stats.levels_max_per_book = stats.levels_max_per_book.max(levels);
    }
    stats.level_entries_p99 = p99(&mut entries);
    stats.leading_tombstones_p99 = p99(&mut leading);
    // `p99` sorted both.
    stats.level_entries_max = entries.last().copied().unwrap_or(0);
    stats.leading_tombstones_max = leading.last().copied().unwrap_or(0);
    stats
}

/// Arguments of the `stats` command.
#[derive(Debug, clap::Args)]
pub struct StatsArgs {
    /// The snapshot to measure.
    #[arg(long)]
    pub snapshot: PathBuf,
}

/// Runs the `stats` command: prints the snapshot's block and its statistics as JSON.
pub fn run(args: &StatsArgs) -> eyre::Result<()> {
    let (header, state) = risex_store::read(&args.snapshot)
        .wrap_err_with(|| format!("reading {}", args.snapshot.display()))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "block": header.block,
            "stats": state_stats(&state),
        }))?
    );
    Ok(())
}
