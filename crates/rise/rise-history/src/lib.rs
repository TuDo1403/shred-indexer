//! The state of the contracts at any sealed block, or after any transaction in one, from the event log.
//!
//! Three things sit beside the log (`rise-log`) in its directory:
//!
//! - `anchors/<block>.snap`: a state imported from the chain, as of the end of `<block>`. The one thing the
//!   log cannot give, because events are changes and need a starting value. Kept for good; nothing here
//!   deletes or rewrites one.
//! - `snapshots/<block>.snap.zst`: a state derived by replaying the log, compressed. Valid for the reducer
//!   build that wrote it and rebuilt when that changes.
//! - `coverage.json`: where state stopped (a reducer error, or a check the caller ran that failed).
//!
//! A *state range* runs from an anchor through the last block the log holds without a gap, cut at the first
//! stop after the anchor and at the block before the next anchor. State exists inside a range and nowhere
//! else; a state this crate returns is exact or it is an error naming the block.

use std::path::PathBuf;

use rise_log::LogError;
use rise_store::StoreError;

mod apply;
mod coverage;
mod engine;
mod files;
mod fill;

pub use apply::{apply_block, apply_block_with};
pub use coverage::{Coverage, StateRange, Stop};
pub use engine::{History, StateAt};
pub use files::{
    add_anchor, anchor_path, anchors_dir, record_stop, snapshot_blocks, snapshot_path,
    snapshots_dir, write_snapshot,
};
pub use fill::{CheckVerdict, FillReport};

/// Blocks between the history snapshots of a log directory unless told otherwise: what the live run, `backfill
/// --replay` and `history snapshots` all write.
pub const DEFAULT_SNAPSHOT_EVERY: u64 = 3_600;

/// The stops of an aborted fill, as the end of the error's text.
fn recorded(stops: &[Stop]) -> String {
    if stops.is_empty() {
        return String::new();
    }
    let list: Vec<_> = stops
        .iter()
        .map(|stop| format!("block {}: {}", stop.block, stop.cause))
        .collect();
    format!("; stops this fill recorded before it: {}", list.join("; "))
}

/// Why a state could not be given, a file could not be kept, or the history could not be read.
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    /// No state range holds this block, or the range's state ended before it.
    #[error("no state at block {block}: {why}")]
    NoState {
        /// The block asked for.
        block: u64,
        /// What is missing.
        why: String,
    },
    /// The event log could not be read, or lacks a block between the state and the point asked for.
    #[error(transparent)]
    Log(#[from] LogError),
    /// A snapshot could not be written or read.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The disk failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// The reducer failed inside a state range, which claimed state it does not have.
    #[error("the reducer failed at block {block}, transaction {tx_index}: {error}")]
    Reducer {
        /// The block.
        block: u64,
        /// The transaction's index in it.
        tx_index: u32,
        /// The reducer's error.
        error: String,
    },
    /// A checked fill's check could not be made at a block, so the fill ended and recorded no stop for it. The
    /// stops the fill recorded in earlier ranges are on disk, and here: this is the only report of them.
    #[error("the check could not be made at block {block}: {why}{}", recorded(.stops))]
    Aborted {
        /// The block.
        block: u64,
        /// Why the check could not be made.
        why: String,
        /// The stops this fill recorded before it, in the order they were met.
        stops: Vec<Stop>,
    },
    /// An anchor that cannot be used or kept.
    #[error("{}: {why}", path.display())]
    Anchor {
        /// The anchor, or the file offered as one.
        path: PathBuf,
        /// What is wrong with it.
        why: String,
    },
    /// `coverage.json` does not parse. Its stops cannot be guessed, so it is not replaced silently.
    #[error("{}: {why}", path.display())]
    Coverage {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        why: String,
    },
}
