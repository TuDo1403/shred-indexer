//! Where state exists: the anchors, the stops, and the log, put together.

use std::{
    fs,
    path::{Path, PathBuf},
};

use rise_log::Misnamed;
use serde::{Deserialize, Serialize};

use crate::{
    HistoryError,
    files::{anchor_block, anchor_name, anchors_dir, claimed_anchor, write_whole},
};

/// A point where state ended: the sealed state could not be carried through `block`, so state ends at
/// `block - 1`. A replay of the log would stop at the same block, and nothing replays through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    /// The block the state could not be carried through.
    pub block: u64,
    /// What went wrong there.
    pub cause: String,
}

/// An inclusive run of blocks that have state: `anchor` is the block the imported state is of, `last` the
/// last block a replay can reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateRange {
    /// The anchor's block.
    pub anchor: u64,
    /// The last block with state.
    pub last: u64,
}

/// What the file `coverage.json` holds.
#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    stops: Vec<Stop>,
}

/// The anchors kept in a log directory and the stops recorded for it.
#[derive(Debug, Clone, Default)]
pub struct Coverage {
    /// Blocks of the anchors, ascending. Read from `anchors/`: the files are the truth, so a coverage file
    /// cannot disagree with them.
    anchors: Vec<u64>,
    /// Ascending by block, one per block.
    stops: Vec<Stop>,
}

pub(crate) fn coverage_path(dir: &Path) -> PathBuf {
    dir.join("coverage.json")
}

/// Writes the stops where `coverage.json` is read from, whole or not at all.
pub(crate) fn write_stops(dir: &Path, stops: &[Stop]) -> Result<(), HistoryError> {
    let text = serde_json::to_vec_pretty(&File {
        stops: stops.to_vec(),
    })
    .map_err(|error| HistoryError::Coverage {
        path: coverage_path(dir),
        why: error.to_string(),
    })?;
    write_whole(&coverage_path(dir), &text)
}

impl Coverage {
    /// Reads the anchors of `dir` and its stops. No `coverage.json` is no stops; one that does not parse is
    /// an error, because a stop it held cannot be guessed and a state replayed through one is not exact. An
    /// anchor is only a file named as [`crate::anchor_path`] names it: `007.snap` is not block 7's, and is said
    /// of by [`rise_log::warn_misnamed`] (once per process).
    pub fn load(dir: &Path) -> Result<Self, HistoryError> {
        let (mut anchors, mut strays) = (Vec::new(), Vec::new());
        match fs::read_dir(anchors_dir(dir)) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else {
                        continue;
                    };
                    if let Some(block) = anchor_block(name) {
                        anchors.push(block);
                    } else if let Some(block) = claimed_anchor(name) {
                        strays.push((block, entry.path()));
                    }
                    // Temporary files and anything else foreign are not anchors, and not said.
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        anchors.sort_unstable();
        // A file named for a block another way than the writer does is no anchor and is not read. If the anchor of
        // that block is listed too, the stray is not needed; if not, the ranges that start at that block have no
        // start. Said by the process once, however often the anchors are loaded.
        let misnamed: Vec<_> = strays
            .into_iter()
            .map(|(block, path)| Misnamed {
                path,
                right: anchor_name(block),
                held: anchors.binary_search(&block).is_ok(),
            })
            .collect();
        rise_log::warn_misnamed("anchors", &misnamed);
        let path = coverage_path(dir);
        let mut stops = match fs::read(&path) {
            Ok(bytes) => {
                let file: File =
                    serde_json::from_slice(&bytes).map_err(|error| HistoryError::Coverage {
                        path: path.clone(),
                        why: error.to_string(),
                    })?;
                file.stops
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        // The earliest stop ends a range, so the order must not be the file's.
        stops.sort_by_key(|stop| stop.block);
        if let Some(pair) = stops.windows(2).find(|pair| pair[0].block == pair[1].block) {
            return Err(HistoryError::Coverage {
                path,
                why: format!("two stops for block {}", pair[0].block),
            });
        }
        Ok(Self { anchors, stops })
    }

    /// Blocks of the anchors, ascending.
    pub fn anchors(&self) -> &[u64] {
        &self.anchors
    }

    /// The stops, ascending by block.
    pub fn stops(&self) -> &[Stop] {
        &self.stops
    }

    /// Whether `block` is already a stop.
    pub(crate) fn has_stop(&self, block: u64) -> bool {
        self.stops.iter().any(|s| s.block == block)
    }

    /// The stops with `stop` added, in order.
    pub(crate) fn with_stop(&self, stop: Stop) -> Vec<Stop> {
        let mut stops = self.stops.clone();
        stops.push(stop);
        stops.sort_by_key(|s| s.block);
        stops
    }

    /// The inclusive ranges that have state, ascending by anchor, given the ranges the log holds (ascending,
    /// merged where they touch, as `rise_log::Reader::coverage` gives them).
    ///
    /// A range starts at an anchor and runs through the log's run of consecutive blocks that begins at or
    /// before the block after it, so a gap ends it. It is cut at the block before the first stop after the
    /// anchor, and at the block before the next anchor. An anchor the log does not follow is a range of one
    /// block.
    pub fn state_ranges(&self, log: &[(u64, u64)]) -> Vec<StateRange> {
        self.anchors
            .iter()
            .enumerate()
            .map(|(i, &anchor)| {
                let next = anchor.saturating_add(1);
                let mut last = log
                    .iter()
                    .find(|&&(first, end)| first <= next && next <= end)
                    .map_or(anchor, |&(_, end)| end);
                if let Some(stop) = self.stops.iter().find(|s| s.block > anchor) {
                    last = last.min(stop.block - 1);
                }
                if let Some(&following) = self.anchors.get(i + 1) {
                    last = last.min(following - 1);
                }
                StateRange { anchor, last }
            })
            .collect()
    }
}
