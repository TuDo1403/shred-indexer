//! The snapshot fill: the history snapshots each state range lacks, written by one replay of the log, plain or
//! with a check of every block.

use rise_plugin::Dapp;
use rise_source::Block;

use crate::{
    HistoryError, Stop, apply_block,
    engine::History,
    files::{record_stop, snapshot_blocks, write_checked, write_snapshot},
};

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

/// The check of a checked fill: called with the reducer after a block and the block. It gets the reducer, not
/// only its state, so that it can read what the reducer recorded of the block instead of decoding it again.
type Check<'a, D> = dyn FnMut(&D, &Block) -> CheckVerdict + 'a;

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

    /// Like [`Self::fill_snapshots`], and calls `check` with the reducer after each block applied from the log, the
    /// whole of every range and never a block skipped because a snapshot covers it. The check gets the reducer, not
    /// only its state, so that it can read what the reducer recorded of the block instead of decoding the block
    /// again. A reducer error, or `CheckVerdict::Stop(cause)` from `check`, records a stop at that block, writes
    /// nothing at or past it in that range and goes on to the next range; the stops are in the report.
    /// `CheckVerdict::Abort` ends the fill with [`HistoryError::Aborted`], which carries the stops recorded so far,
    /// and records nothing for that block; what the fill wrote before stays.
    ///
    /// A checked fill starts from the snapshot a checked fill wrote last (`snapshots/checked.json`) or from
    /// the anchor, never from a snapshot of unknown origin: it is the blocks between that have not been
    /// checked. It replays to the range's end, not to the last snapshot, so every block is checked.
    ///
    /// `every` of 0 replays and checks nothing, and returns an empty report: a caller that wants the check
    /// passes a period of at least 1.
    pub fn fill_snapshots_with(
        &self,
        every: u64,
        check: &mut Check<'_, D>,
    ) -> Result<FillReport, HistoryError> {
        self.fill(every, Some(check)).map(|(report, _)| report)
    }

    /// The one replay loop of both fills. The second value holds the reducer errors, for the one that
    /// returns the first of them.
    fn fill(
        &self,
        every: u64,
        mut check: Option<&mut Check<'_, D>>,
    ) -> Result<(FillReport, Vec<HistoryError>), HistoryError> {
        let mut report = FillReport::default();
        let mut errors = Vec::new();
        if every == 0 {
            return Ok((report, errors));
        }
        let have = snapshot_blocks(&self.dir);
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
                        .map_or(CheckVerdict::Ok, |check| check(&reducer, &block))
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
