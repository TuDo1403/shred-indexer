//! `state_at`: load the newest state that is certain, replay the log to the point asked for.

use std::{
    collections::VecDeque,
    fs,
    io::{self, Read},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use alloy::primitives::B256;
use rise_log::{LogError, Reader};
use rise_plugin::Dapp;
use rise_source::Block;
use tracing::warn;

use crate::{
    Coverage, HistoryError, StateRange, Stop, apply_block,
    files::{anchors_dir, read_checked, record_stop, snapshots_dir, write_checked, write_snapshot},
};

/// How many end-of-block states the engine keeps for the next query. A state can be tens of MB.
const CACHE: usize = 8;

/// A history snapshot written by another reducer build than this one.
struct Stale;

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

/// What a check of a checked fill found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckVerdict {
    /// The block is as it should be.
    Ok,
    /// The block differs: the range stops there, and the cause is recorded.
    Stop(String),
    /// The check could not be made (the node did not answer): the fill ends with an error and records nothing,
    /// since the block is not known to differ.
    Abort(String),
}

/// The check of a checked fill: called with the state after a block and the block.
type Check<'a, S> = dyn FnMut(&S, &Block) -> CheckVerdict + 'a;

/// What a fill did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FillReport {
    /// Snapshots written.
    pub written: u64,
    /// Blocks applied from the log, one that stopped a range included.
    pub blocks_replayed: u64,
    /// Stops recorded by this fill, in the order they were met.
    pub stops: Vec<Stop>,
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

    /// [`Self::open`] with the log listed already: a server that has opened a [`Reader`] of `dir` for its own
    /// use does not list the log twice. `reader` must be of `dir`.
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

    /// The ranges that have state, given what the log holds.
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

    /// The header of the history snapshot of `block`, from the first bytes of its compressed file: the file
    /// is neither read whole nor decompressed whole. `None` if there is no such file or it has no header.
    fn snapshot_header(&self, block: u64) -> Option<rise_store::Header> {
        let path = snapshots_dir(&self.dir).join(format!("{block}.snap.zst"));
        let mut prefix = Vec::new();
        let read = fs::File::open(&path)
            .and_then(|file| zstd::Decoder::with_buffer(io::BufReader::with_capacity(8192, file)))
            .and_then(|decoder| {
                decoder
                    .take(rise_store::HEADER_PREFIX as u64)
                    .read_to_end(&mut prefix)
            });
        match read {
            Ok(_) => rise_store::peek_header(&prefix).ok(),
            Err(_) => None,
        }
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
        let path = snapshots_dir(&self.dir).join(format!("{block}.snap.zst"));
        let skipped = |why: &dyn std::fmt::Display| {
            warn!(path = %path.display(), %why, "history snapshot skipped");
        };
        if let Some(header) = self.snapshot_header(block)
            && header.reducer != D::reducer_version()
        {
            return Err(Stale);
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
        if header.block != block {
            skipped(&format!("its header is of block {}", header.block));
            return Ok(None);
        }
        Ok(Some(End {
            chain_id: header.chain_id,
            block,
            hash: header.block_hash,
            timestamp: header.timestamp,
            state,
        }))
    }

    /// The blocks that have a history snapshot file, ascending.
    pub(crate) fn snapshot_blocks(&self) -> Vec<u64> {
        let Ok(entries) = fs::read_dir(snapshots_dir(&self.dir)) else {
            return Vec::new();
        };
        let mut blocks: Vec<u64> = entries
            .filter_map(|entry| {
                entry
                    .ok()?
                    .file_name()
                    .to_str()?
                    .strip_suffix(".snap.zst")?
                    .parse()
                    .ok()
            })
            .collect();
        blocks.sort_unstable();
        blocks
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
        let floor = cached.as_ref().map_or(range.anchor, |e| e.block);
        let snapshots = self.snapshot_blocks();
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
        self.anchor_end(range)
    }

    /// The state of `range`'s anchor.
    fn anchor_end(&self, range: StateRange) -> Result<End<D::State>, HistoryError> {
        let path = anchors_dir(&self.dir).join(format!("{}.snap", range.anchor));
        let (header, state) = rise_store::read_compatible::<D::State>(&path, &D::reducer_version())
            .map_err(|error| HistoryError::Anchor {
                path: path.clone(),
                why: error.to_string(),
            })?;
        // Anchors come from the file names, so a copied file would start the range with another block's state.
        if header.block != range.anchor {
            return Err(HistoryError::Anchor {
                path,
                why: format!("its header is of block {}", header.block),
            });
        }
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
        let marked = read_checked(&self.dir, &D::reducer_version())
            .get(&range.anchor)
            .copied()
            .filter(|&block| range.anchor < block && block <= range.last)
            .and_then(|block| self.read_snapshot(block).ok().flatten());
        marked.map_or_else(|| self.anchor_end(range), Ok)
    }

    /// The state at the end of `target`, replayed from the best start inside `range`, and the block it
    /// started from. With `upto`, the state after the stored transactions of `target` up to that index: the
    /// replay starts below `target`, goes on through it in the same pass over the log, and the state before
    /// `target` is the one it keeps for the next query.
    fn reach(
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
        let range = self.range_of(block)?;
        if tx_index.is_some() && block == range.anchor {
            return Err(HistoryError::NoState {
                block,
                why: "it is an anchor: only the state at its end exists".to_owned(),
            });
        }
        let (end, from) = self.reach(range, block, tx_index)?;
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

    /// The newest state history can reach: the end of the last state range.
    pub fn latest(&self) -> Result<StateAt<D::State>, HistoryError> {
        let last = self
            .state_ranges()
            .last()
            .map(|range| range.last)
            .ok_or_else(|| HistoryError::NoState {
                block: 0,
                why: "the log directory has no anchor".to_owned(),
            })?;
        self.state_at(last, None)
    }
}

impl<D: Dapp> History<D> {
    /// Writes the history snapshots each state range lacks, one at every multiple of `every` blocks that is
    /// past the range's anchor, by one replay from the newest state that is certain. A snapshot that exists
    /// and that this build reads is kept; one that does not is written again. Returns how many it wrote.
    ///
    /// A reducer error inside a range ends the replay of that range there and records a stop at its block,
    /// since the range claimed state it does not have; the other ranges are still filled, and the first
    /// error is returned. The snapshots before it stay. 0 writes none.
    pub fn fill_snapshots(&self, every: u64) -> Result<u64, HistoryError> {
        let (report, errors) = self.fill(every, None)?;
        errors.into_iter().next().map_or(Ok(report.written), Err)
    }

    /// Like [`Self::fill_snapshots`], and calls `check` with the state after each block applied from the log,
    /// the whole of every range and never a block skipped because a snapshot covers it. A reducer error, or
    /// `CheckVerdict::Stop(cause)` from `check`, records a stop at that block, writes nothing at or past it in that
    /// range and goes on to the next range; the stops are in the report. `CheckVerdict::Abort` ends the fill with
    /// [`HistoryError::Aborted`], which carries the stops recorded so far, and records nothing for that block; what
    /// the fill wrote before stays.
    ///
    /// A checked fill starts from the snapshot a checked fill wrote last (`snapshots/checked.json`) or from
    /// the anchor, never from a snapshot of unknown origin: it is the blocks between that have not been
    /// checked. It replays to the range's end, not to the last snapshot, so every block is checked.
    pub fn fill_snapshots_with(
        &self,
        every: u64,
        check: &mut Check<'_, D::State>,
    ) -> Result<FillReport, HistoryError> {
        self.fill(every, Some(check)).map(|(report, _)| report)
    }

    /// The one replay loop of both fills. The second value holds the reducer errors, for the one that
    /// returns the first of them.
    fn fill(
        &self,
        every: u64,
        mut check: Option<&mut Check<'_, D::State>>,
    ) -> Result<(FillReport, Vec<HistoryError>), HistoryError> {
        let mut report = FillReport::default();
        let mut errors = Vec::new();
        if every == 0 {
            return Ok((report, errors));
        }
        let have = self.snapshot_blocks();
        for range in self.state_ranges() {
            let first = (range.anchor / every + 1) * every;
            let Ok(step) = usize::try_from(every) else {
                continue;
            };
            let multiples = (first..=range.last).step_by(step);
            let (end, last, missing) = if check.is_some() {
                // A checked fill writes its own snapshot at every multiple it passes: one of unknown origin
                // there says nothing about the blocks before it, and the marker follows what it wrote.
                let end = self.checked_start(range)?;
                let missing: Vec<u64> = multiples.filter(|&block| block > end.block).collect();
                (end, range.last, missing)
            } else {
                // A snapshot that is there and names this build and block is kept, on its header alone.
                let missing: Vec<u64> = multiples
                    .filter(|block| {
                        !(have.binary_search(block).is_ok() && self.snapshot_is_current(*block))
                    })
                    .collect();
                let (Some(&first), Some(&last)) = (missing.first(), missing.last()) else {
                    continue;
                };
                (self.start_for(range, first - 1)?, last, missing)
            };
            let mut next = missing.partition_point(|&block| block <= end.block);
            if end.block >= last {
                continue;
            }
            let mut reducer = D::new(end.state);
            for logged in self.reader.blocks(end.block + 1, last) {
                let block = logged?.into_block();
                report.blocks_replayed += 1;
                let stop = if let Some((tx_index, error)) = apply_block(&mut reducer, &block, None)
                {
                    errors.push(HistoryError::Reducer {
                        block: block.number,
                        tx_index,
                        error: error.clone(),
                    });
                    Some(error)
                } else {
                    match check
                        .as_mut()
                        .map_or(CheckVerdict::Ok, |check| check(reducer.state(), &block))
                    {
                        CheckVerdict::Ok => None,
                        CheckVerdict::Stop(cause) => Some(cause),
                        CheckVerdict::Abort(why) => {
                            return Err(HistoryError::Aborted {
                                block: block.number,
                                why,
                                stops: report.stops,
                            });
                        }
                    }
                };
                if let Some(cause) = stop {
                    record_stop(&self.dir, block.number, &cause)?;
                    report.stops.push(Stop {
                        block: block.number,
                        cause,
                    });
                    break;
                }
                if missing.get(next) == Some(&block.number) {
                    write_snapshot(
                        &self.dir,
                        &D::reducer_version(),
                        end.chain_id,
                        (block.number, block.hash, block.timestamp),
                        reducer.state(),
                    )?;
                    report.written += 1;
                    next += 1;
                    if check.is_some() {
                        write_checked(
                            &self.dir,
                            range.anchor,
                            &D::reducer_version(),
                            block.number,
                        )?;
                    }
                }
            }
        }
        Ok((report, errors))
    }
}
