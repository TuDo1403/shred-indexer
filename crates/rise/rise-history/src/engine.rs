//! `state_at`: load the newest state that is certain, replay the log to the point asked for.

use std::{
    collections::VecDeque,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use alloy::primitives::B256;
use rise_log::{LogError, Reader};
use rise_plugin::Dapp;
use rise_store::StoreError;
use tracing::warn;

use crate::{
    Coverage, HistoryError, StateRange, Stop, apply_block,
    files::{anchor_path, read_checked, snapshot_blocks, snapshot_path},
};

/// How many end-of-block states the engine keeps for the next query. A state can be tens of MB.
const CACHE: usize = 8;

/// A history snapshot written by another reducer build than this one.
struct Stale;

/// The header at the front of `source`, from its first [`rise_store::HEADER_PREFIX`] bytes alone; `None` if it has
/// none, or the read failed, which loses nothing: a caller that reads the rest of the file says why it cannot be read,
/// and the fill rewrites a snapshot whose header it cannot read ([`crate::History::snapshot_is_current`]).
pub(crate) fn header_of(source: impl Read) -> Option<rise_store::Header> {
    let mut prefix = Vec::new();
    source
        .take(rise_store::HEADER_PREFIX as u64)
        .read_to_end(&mut prefix)
        .ok()?;
    rise_store::peek_header(&prefix).ok()
}

/// What the header of the anchor of block `anchor` in the log directory `dir` says is wrong with it, if it says: that
/// it is of another block (damage, whoever wrote the file), or that another reducer wrote it. A file that is missing or
/// has no header says nothing: the read of the whole file says why not. At most [`rise_store::HEADER_PREFIX`] bytes are
/// read.
pub(crate) fn refused_by_header<D: Dapp>(dir: &Path, anchor: u64) -> Option<HistoryError> {
    let path = anchor_path(dir, anchor);
    let header = fs::File::open(&path).ok().and_then(header_of)?;
    if header.block != anchor {
        return Some(HistoryError::Anchor {
            path,
            why: format!("its header is of block {}", header.block),
            store: None,
        });
    }
    let expected = D::reducer_version();
    if rise_store::is_compatible(&header.reducer, &expected) {
        return None;
    }
    let refusal = StoreError::Reducer {
        found: header.reducer,
        expected,
    };
    Some(HistoryError::Anchor {
        path,
        why: String::new(),
        store: Some(refusal),
    })
}

/// The refusal of the anchor of block `anchor` in `dir` when its header says another reducer wrote it, which no read
/// changes: its range has no state for this build, and nothing is looked into to find out (not the range's history
/// snapshots, and not the anchor's whole file). `None` for any other state of the anchor, damage included. The one
/// decision, asked by every reader that must treat such a range alike: the start of a state and the fills (through
/// [`crate::History`]), the API's listing and the audit's (through [`crate::History::held_and_set_aside`]), the index
/// builder's seed and an audit of the index's address table.
pub fn other_reducers_refusal<D: Dapp>(dir: &Path, anchor: u64) -> Option<HistoryError> {
    refusal_or_damage(refused_by_header::<D>(dir, anchor)).ok()
}

/// What a header says of an anchor, told by who is refused: `Ok` with the refusal when another reducer wrote it, else
/// `Err` with what it says of damage, if anything, for a caller that goes on to read the anchor. The one place that
/// tells the two apart for headers.
pub(crate) fn refusal_or_damage(
    refusal: Option<HistoryError>,
) -> Result<HistoryError, Option<HistoryError>> {
    match refusal {
        Some(error) if error.other_reducer().is_some() => Ok(error),
        says => Err(says),
    }
}

/// A state as of the end of a block.
#[derive(Debug, Clone)]
pub(crate) struct End<S> {
    pub(crate) chain_id: u64,
    pub(crate) block: u64,
    hash: B256,
    timestamp: u64,
    pub(crate) state: S,
}

/// The state at a point, and how it was reached.
#[derive(Debug, Clone)]
pub struct StateAt<S> {
    /// The state.
    pub state: S,
    /// The chain it belongs to.
    pub chain_id: u64,
    /// The block it is in.
    pub block: u64,
    /// That block's hash.
    pub hash: B256,
    /// That block's timestamp, seconds.
    pub timestamp: u64,
    /// The transaction index asked for: the stored transactions up to it are applied, and the block's time is
    /// the block's. `None` when the whole block was asked for.
    pub tx_index: Option<u32>,
    /// The block of the state the replay started from: an anchor, a history snapshot or a cached state.
    pub from: u64,
    /// How many blocks it applied from there; a block applied in part counts as one.
    pub replayed: u64,
}

/// The state of the contracts at any block or transaction a log directory has state for.
#[derive(Debug)]
pub struct History<D: Dapp> {
    pub(crate) dir: PathBuf,
    /// The labels of the segments whose blocks the reducer `D` reduces.
    labels: &'static [&'static str],
    pub(crate) reader: Reader,
    coverage: Coverage,
    /// The most recent end-of-block states the engine replayed to, oldest first.
    /// Shared, so a query takes one under the lock and copies the state after it.
    cache: Mutex<VecDeque<Arc<End<D::State>>>>,
}

impl<D: Dapp> History<D> {
    /// Opens the log directory `dir`: its segments, anchors and stops as they are now. A log that grows
    /// afterwards is seen by opening again. Only segments labelled with one of `labels` carry state: they name
    /// the contracts versions `D` reduces.
    pub fn open(
        dir: &std::path::Path,
        labels: &'static [&'static str],
    ) -> Result<Self, HistoryError> {
        Self::with_reader(dir, Reader::open(dir)?, labels)
    }

    /// [`Self::open`] with the log listed already: a server that has listed `dir` for its own use passes a copy of
    /// its [`Reader`] (it is `Clone`, and a copy lists nothing), so the log is listed once. `reader` must be of
    /// `dir`.
    pub fn with_reader(
        dir: &std::path::Path,
        reader: Reader,
        labels: &'static [&'static str],
    ) -> Result<Self, HistoryError> {
        Ok(Self {
            dir: dir.to_path_buf(),
            labels,
            reader,
            coverage: Coverage::load(dir)?,
            cache: Mutex::new(VecDeque::new()),
        })
    }

    /// The stops recorded for the log directory as it was opened, ascending by block.
    pub fn stops(&self) -> &[Stop] {
        self.coverage.stops()
    }

    /// Hands the engine a state it did not derive: `state` as of the end of the block in `header`, such as the
    /// indexer's own snapshot. A later query inside a range whose point is after that block replays from
    /// it, which is shorter than from the anchor. The caller vouches that the state is the one the log gives;
    /// a state outside every range is never used, so there is nothing to check here.
    pub fn offer(&self, header: &rise_store::Header, state: &D::State) {
        let end = End {
            chain_id: header.chain_id,
            block: header.block,
            hash: header.block_hash,
            timestamp: header.timestamp,
            state: state.clone(),
        };
        if self.keep(end).is_err() {
            warn!("history cache lock is poisoned: the offered state was not kept");
        }
    }

    /// The ranges the log gives, given what it holds, whatever their anchors: one whose anchor another reducer wrote is
    /// among them, and a start or a query in it is refused. A lister of the ranges a build holds asks
    /// [`Self::held_and_set_aside`].
    ///
    /// Only segments labelled with a contracts version the reducer reduces carry state: a range ends at
    /// the block before a segment of another label, and an anchor inside one starts no range (unless the block
    /// after it is the reducer's).
    pub fn state_ranges(&self) -> Vec<StateRange> {
        let (ours, other) = (
            self.reader.coverage_of(self.labels),
            self.reader.coverage_except(self.labels),
        );
        let holds = |ranges: &[(u64, u64)], block: u64| {
            ranges.iter().any(|&(a, b)| a <= block && block <= b)
        };
        self.coverage
            .state_ranges(&ours)
            .into_iter()
            // An anchor inside another label whose next block is not the reducer's has nothing to replay.
            // One on the last block of another label is the start of a range into the next segment.
            .filter(|range| {
                !holds(&other, range.anchor) || holds(&ours, range.anchor.saturating_add(1))
            })
            .collect()
    }

    /// [`refused_by_header`] of this log directory's anchor.
    fn refused_by_header(&self, anchor: u64) -> Option<HistoryError> {
        refused_by_header::<D>(&self.dir, anchor)
    }

    /// [`other_reducers_refusal`] of this log directory's anchor.
    pub(crate) fn other_reducers_refusal(&self, anchor: u64) -> Option<HistoryError> {
        other_reducers_refusal::<D>(&self.dir, anchor)
    }

    /// `false` only when the header of the anchor of block `anchor` says another reducer wrote it, which makes its
    /// range one this build sets aside. An anchor that is damaged or missing is `true`, though nothing can be read from
    /// it: it is no refusal of this build's, and a query in its range says what is wrong. From the header alone, for a
    /// listing made at every refresh that cannot decode each anchor.
    pub(crate) fn reads_anchor(&self, anchor: u64) -> bool {
        self.other_reducers_refusal(anchor).is_none()
    }

    /// The state ranges split by what this build does with their anchors: the ranges it holds, and then the ranges it
    /// sets aside because another reducer wrote their anchors ([`other_reducers_refusal`], one header read each). Held
    /// means this build reads the anchor's reducer, not that the anchor can be read: a range whose anchor is damaged or
    /// missing is held too, so that a query in it says what is wrong. Every lister of the ranges asks this one split,
    /// so that none gives a set-aside range as one that is held. [`Self::state_ranges`] is the log's own ranges: a
    /// start or a query that must be refused in a set-aside range reads those.
    pub fn held_and_set_aside(&self) -> (Vec<StateRange>, Vec<StateRange>) {
        self.state_ranges()
            .into_iter()
            .partition(|range| self.reads_anchor(range.anchor))
    }

    /// The range that holds `block`, or why none does: no anchor before it, a stop, or a block the log lacks.
    fn range_of(&self, block: u64) -> Result<StateRange, HistoryError> {
        let ranges = self.state_ranges();
        let Some(&range) = ranges.iter().rev().find(|r| r.anchor <= block) else {
            let why = ranges.first().map_or_else(
                || "the log directory has no anchor".to_owned(),
                |first| format!("the first anchor is block {}", first.anchor),
            );
            return Err(HistoryError::NoState { block, why });
        };
        if block <= range.last {
            return Ok(range);
        }
        // The range ended before the block: the log holds it under another contracts label, or a stop ended
        // it, or the log lacks the next block.
        if let Some(label) = self
            .reader
            .label_at(block)
            .filter(|l| !self.labels.iter().any(|ours| ours == l))
        {
            return Err(HistoryError::NoState {
                block,
                why: format!(
                    "the log holds block {block} under contracts {label}, the reducer is for {}",
                    self.labels.join(" and ")
                ),
            });
        }
        match self
            .coverage
            .stops()
            .iter()
            .find(|s| s.block == range.last + 1)
        {
            Some(stop) => Err(HistoryError::NoState {
                block,
                why: format!(
                    "state ends at block {}: stopped at block {}: {}",
                    range.last, stop.block, stop.cause
                ),
            }),
            None => Err(LogError::Gap {
                block: range.last + 1,
            }
            .into()),
        }
    }

    /// The range that holds a query at `block` and `tx_index`, or why none does: no anchor before it, a stop, a block
    /// the log lacks, or a transaction of an anchor's block, which answers only whole. It reads nothing of the anchors,
    /// so a caller that answers "no state there" before it spends anything on a state asks it first; a range whose
    /// anchor another reducer wrote is a range here ([`Self::held_and_set_aside`] tells).
    pub fn range_for(&self, block: u64, tx_index: Option<u32>) -> Result<StateRange, HistoryError> {
        let range = self.range_of(block)?;
        Self::holds(range, block, tx_index)?;
        Ok(range)
    }

    /// Whether `range` answers a query at `block` and `tx_index`: it holds the block, and the query is not a
    /// transaction of the range's anchor, which answers only whole.
    fn holds(range: StateRange, block: u64, tx_index: Option<u32>) -> Result<(), HistoryError> {
        if block < range.anchor || block > range.last {
            return Err(HistoryError::NoState {
                block,
                why: format!(
                    "it is outside the range of anchor {} to block {}",
                    range.anchor, range.last
                ),
            });
        }
        if tx_index.is_some() && block == range.anchor {
            return Err(HistoryError::NoState {
                block,
                why: "it is an anchor: only the state at its end exists".to_owned(),
            });
        }
        Ok(())
    }

    /// The header of the history snapshot of `block`, from the first bytes of its compressed file: the file
    /// is neither read whole nor decompressed whole. `None` if there is no such file or it has no header.
    fn snapshot_header(&self, block: u64) -> Option<rise_store::Header> {
        fs::File::open(snapshot_path(&self.dir, block))
            .and_then(|file| zstd::Decoder::with_buffer(io::BufReader::with_capacity(8192, file)))
            .ok()
            .and_then(header_of)
    }

    /// Whether the snapshot of `block` names this build and this block in its header.
    pub(crate) fn snapshot_is_current(&self, block: u64) -> bool {
        self.snapshot_header(block)
            .is_some_and(|h| h.block == block && h.reducer == D::reducer_version())
    }

    /// Reads the history snapshot of `block`, or says why it is not used and returns `Ok(None)`: it is
    /// missing, or damaged, or its header is of another block. `Err(Stale)` when another reducer build wrote
    /// it, said from its header alone: the file is not read further, and nothing is logged (the caller counts).
    fn read_snapshot(&self, block: u64) -> Result<Option<End<D::State>>, Stale> {
        let path = snapshot_path(&self.dir, block);
        let skipped = |why: &dyn std::fmt::Display| {
            warn!(path = %path.display(), %why, "history snapshot skipped");
        };
        if let Some(header) = self.snapshot_header(block) {
            if header.reducer != D::reducer_version() {
                return Err(Stale);
            }
            // The file name says the block: a copy under another name is skipped before it is read.
            if header.block != block {
                skipped(&format!("its header is of block {}", header.block));
                return Ok(None);
            }
        }
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                skipped(&error);
                return Ok(None);
            }
        };
        let Ok(raw) = zstd::decode_all(&bytes[..]).map_err(|error| skipped(&error)) else {
            return Ok(None);
        };
        let Ok((header, state)) = rise_store::decode::<D::State>(&raw, &D::reducer_version())
            .map_err(|error| skipped(&error))
        else {
            return Ok(None);
        };
        Ok(Some(End {
            chain_id: header.chain_id,
            block,
            hash: header.block_hash,
            timestamp: header.timestamp,
            state,
        }))
    }

    /// The newest state at or before the end of `target` that is certain, inside `range`: a cached state, a
    /// history snapshot this build reads, or the anchor.
    pub(crate) fn start_for(
        &self,
        range: StateRange,
        target: u64,
    ) -> Result<End<D::State>, HistoryError> {
        let found = self
            .cache
            .lock()
            .map_err(|_| std::io::Error::other("the cache lock is poisoned"))?
            .iter()
            .rev()
            .find(|e| range.anchor <= e.block && e.block <= target)
            .map(Arc::clone);
        // The state is copied here, with the lock let go.
        let cached = found.map(Arc::unwrap_or_clone);
        // A state handed in or kept by an earlier query is this build's and still serves; nothing else in the range
        // does. The header is read once for the whole start: what it says of damage is `anchor_end`'s to return.
        let header_says = match refusal_or_damage(self.refused_by_header(range.anchor)) {
            Ok(refused) => return cached.ok_or(refused),
            Err(says) => says,
        };
        let floor = cached.as_ref().map_or(range.anchor, |e| e.block);
        let snapshots = snapshot_blocks(&self.dir);
        let mut stale = 0;
        for &block in snapshots.iter().rev() {
            if block <= floor {
                break;
            }
            if block <= target {
                match self.read_snapshot(block) {
                    Ok(Some(end)) => return Ok(end),
                    Ok(None) => {}
                    Err(Stale) => stale += 1,
                }
            }
        }
        if stale > 0 {
            warn!(
                stale,
                target, "history snapshots of another reducer build skipped"
            );
        }
        if let Some(end) = cached {
            return Ok(end);
        }
        self.anchor_end(range, header_says)
    }

    /// The state of `range`'s anchor, given what its header says is wrong with it ([`refused_by_header`], which the
    /// caller has read and may have used already: a replay from an anchor reads the header once).
    fn anchor_end(
        &self,
        range: StateRange,
        header_says: Option<HistoryError>,
    ) -> Result<End<D::State>, HistoryError> {
        let path = anchor_path(&self.dir, range.anchor);
        // Anchors come from the file names, so a copied file would start the range with another block's state: the
        // header says so before the state is read, whoever wrote the file.
        if let Some(refused) = header_says {
            return Err(refused);
        }
        let (header, state) = rise_store::read_compatible::<D::State>(&path, &D::reducer_version())
            .map_err(|error| HistoryError::Anchor {
                path: path.clone(),
                why: String::new(),
                store: Some(error),
            })?;
        Ok(End {
            chain_id: header.chain_id,
            block: header.block,
            hash: header.block_hash,
            timestamp: header.timestamp,
            state,
        })
    }

    /// Where a checked fill of `range` starts: the snapshot a checked fill wrote last, which the marker
    /// names, or else the anchor. A snapshot written by anything else says nothing about the blocks
    /// before it having been checked.
    pub(crate) fn checked_start(&self, range: StateRange) -> Result<End<D::State>, HistoryError> {
        // A marked snapshot that is not used starts from the anchor: `read_snapshot` says why it skips one it cannot
        // read or that is damaged, and `Stale` is another build's, which says nothing of the blocks before it.
        let marked = read_checked(&self.dir, &D::reducer_version())
            .get(&range.anchor)
            .copied()
            .filter(|&block| range.anchor < block && block <= range.last)
            .and_then(|block| self.read_snapshot(block).ok().flatten());
        marked.map_or_else(
            || self.anchor_end(range, self.refused_by_header(range.anchor)),
            Ok,
        )
    }

    /// The state at the end of `target`, replayed from the best start inside `range`, and the block it
    /// started from. With `upto`, the state after the stored transactions of `target` up to that index: the
    /// replay starts below `target`, goes on through it in the same pass over the log, and the state before
    /// `target` is the one it keeps for the next query.
    fn replay_to(
        &self,
        range: StateRange,
        target: u64,
        upto: Option<u32>,
    ) -> Result<(End<D::State>, u64), HistoryError> {
        let mut end = self.start_for(range, upto.map_or(target, |_| target - 1))?;
        let from = end.block;
        if target > from {
            // The state is moved into the reducer for the replay and back out of it before it is kept. Applied
            // in part, the last block's state is not the end of a block, and is not kept.
            let mut reducer = D::new(end.state);
            for logged in self.reader.blocks(from + 1, target) {
                let block = logged?.into_block();
                let part = upto.filter(|_| block.number == target);
                if part.is_some() && end.block > from {
                    self.keep(End {
                        chain_id: end.chain_id,
                        block: end.block,
                        hash: end.hash,
                        timestamp: end.timestamp,
                        state: reducer.state().clone(),
                    })?;
                }
                if let Some((tx_index, error)) = apply_block(&mut reducer, &block, part) {
                    return Err(HistoryError::Reducer {
                        block: block.number,
                        tx_index,
                        error,
                    });
                }
                end.block = block.number;
                end.hash = block.hash;
                end.timestamp = block.timestamp;
            }
            end.state = reducer.into_state();
            if upto.is_none() {
                self.keep(end.clone())?;
            }
        }
        Ok((end, from))
    }

    /// Puts `end` in the cache for the next query, dropping the oldest.
    fn keep(&self, end: End<D::State>) -> Result<(), HistoryError> {
        let end = Arc::new(end);
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| std::io::Error::other("the cache lock is poisoned"))?;
        if cache.len() == CACHE {
            cache.pop_front();
        }
        cache.push_back(end);
        Ok(())
    }

    /// The state after transaction `tx_index` of `block`, or after the whole block when it is `None`.
    ///
    /// With an index, the block's time is set once and the stored transactions up to and including that
    /// index are applied: an index past the block's last transaction is the whole block, and one that names
    /// a transaction the log does not store gives the state after the last stored one before it. The
    /// state before a block that is itself an anchor does not exist, so no part of an anchor block can be
    /// asked for.
    ///
    /// An error names why: no anchor at or before the block, a stop ended the state, the log lacks a block
    /// between the state it would start from and this one, or the reducer failed inside the range.
    pub fn state_at(
        &self,
        block: u64,
        tx_index: Option<u32>,
    ) -> Result<StateAt<D::State>, HistoryError> {
        let range = self.range_for(block, tx_index)?;
        self.state_at_in(range, block, tx_index)
    }

    /// [`Self::state_at`] in `range`, which [`Self::range_for`] gave for this `block` and `tx_index`. A caller that has
    /// asked for it already, to answer "no state there" before it spends a permit on a replay, hands it on, and the
    /// engine does not work it out again: that is `state_ranges`, two walks of the listing's segments (19,000 on the
    /// measured log). A range that does not answer the query is refused, not replayed past its end.
    ///
    /// # Errors
    /// As [`Self::state_at`], and `NoState` when `range` does not hold `block`, or the query is a transaction of its
    /// anchor.
    pub fn state_at_in(
        &self,
        range: StateRange,
        block: u64,
        tx_index: Option<u32>,
    ) -> Result<StateAt<D::State>, HistoryError> {
        Self::holds(range, block, tx_index)?;
        let (end, from) = self.replay_to(range, block, tx_index)?;
        Ok(StateAt {
            state: end.state,
            chain_id: end.chain_id,
            block: end.block,
            hash: end.hash,
            timestamp: end.timestamp,
            tx_index,
            from,
            replayed: block - from,
        })
    }

    /// The last block the log gives a state at: the end of the last state range, or `None` when no anchor starts one.
    /// It reads no state, so an anchor another reducer wrote does not matter to it. It is what [`Self::latest`] replays
    /// to, and the one value that a start (`rise_engine::start`) and an import's guard against a node behind the log
    /// (`refuse_behind_the_log` in the indexer) take as the log's end: they must agree with `latest`, so they ask here.
    pub fn last_state_block(&self) -> Option<u64> {
        self.state_ranges().last().map(|range| range.last)
    }

    /// The newest state history can reach: the state at [`Self::last_state_block`].
    pub fn latest(&self) -> Result<StateAt<D::State>, HistoryError> {
        let last = self
            .last_state_block()
            .ok_or_else(|| HistoryError::NoState {
                block: 0,
                why: "the log directory has no anchor".to_owned(),
            })?;
        self.state_at(last, None)
    }
}
