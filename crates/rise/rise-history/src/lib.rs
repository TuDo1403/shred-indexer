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
pub use engine::{History, StateAt, other_reducers_refusal};
pub use files::{
    add_anchor, anchor_blocks, anchor_path, anchors_dir, record_stop, snapshot_blocks,
    snapshot_path, snapshots_dir, write_snapshot,
};
pub use fill::{CheckVerdict, FillReport};

/// Blocks between the history snapshots of a log directory unless the caller says otherwise.
pub const DEFAULT_HISTORY_EVERY: u64 = 3_600;

/// What the builders over the state ranges (the index builder, the fills) and the audits of what they built say of a
/// range whose anchor another reducer wrote, which they set aside: one text, for an operator to look for. It names no
/// anchor: each says it beside the anchors' blocks (a field of a log line, or the list in an error).
pub const SET_ASIDE: &str = "the range of this anchor is set aside: another reducer wrote it, so nothing is built in \
                             the range until its state is imported again at the same block";

/// The stops of an aborted fill, as the end of the error's text.
fn recorded(stops: &[Stop]) -> String {
    if stops.is_empty() {
        return String::new();
    }
    let list: Vec<_> = stops
        .iter()
        .map(|stop| format!("block {}: {}", stop.block, stop.cause))
        .collect();
    format!("; stops this fill recorded: {}", list.join("; "))
}

/// What an anchor's error says: the store's refusal when it made one, else the reason the log gave.
fn explained(why: &str, store: Option<&StoreError>) -> String {
    store.map_or_else(|| why.to_owned(), ToString::to_string)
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
        /// The stops this fill recorded, in the order they were met.
        stops: Vec<Stop>,
    },
    /// A checked fill went on past a range whose anchor cannot be read, and recorded stops: the anchor's error, with
    /// every stop the fill recorded, which are on disk and which no report then carries.
    #[error("{first}{}", recorded(stops))]
    Incomplete {
        /// The first error of a range's start.
        first: Box<Self>,
        /// The stops this fill recorded, in the order they were met.
        stops: Vec<Stop>,
    },
    /// An anchor that cannot be used or kept.
    #[error("{}: {}", path.display(), explained(why, store.as_ref()))]
    Anchor {
        /// The anchor, or the file offered as one.
        path: PathBuf,
        /// What is wrong with it, when the store did not say: the header names another block, or the block has a
        /// different anchor. Empty when `store` has it.
        why: String,
        /// The store's refusal, from the file read whole or from its header alone: what tells another reducer's
        /// anchor from a damaged one ([`HistoryError::other_reducer`]).
        store: Option<StoreError>,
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

impl HistoryError {
    /// The store's refusal of a snapshot that another reducer wrote, when this error is that: an anchor this
    /// build does not read, because the state it holds may mean something else. It is no damage, and a walker of the
    /// state ranges can only set its range aside. A checksum, a file cut short, a header of another block and a disk
    /// error are damage, and are `None`.
    #[must_use]
    pub const fn other_reducer(&self) -> Option<&StoreError> {
        match self {
            Self::Store(error)
            | Self::Anchor {
                store: Some(error), ..
            } if matches!(error, StoreError::Reducer { .. }) => Some(error),
            _ => None,
        }
    }
}
