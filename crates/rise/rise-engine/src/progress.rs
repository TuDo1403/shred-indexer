//! What the sealed side tells the pending side beyond the channel.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::phase::PhaseCell;

/// A block and a transaction index that are set once, by the sealed side, and read by anyone without waiting:
/// the pending thread reads them at every seal, and the status listener at every scrape, and neither may hold
/// the other. The block is kept plus one, so zero means none; the index is written first and the block
/// after it with `Release`, so a reader that sees the block sees its index.
#[derive(Debug, Default)]
struct Cause {
    block_plus_one: AtomicU64,
    tx_index: AtomicU32,
}

impl Cause {
    fn get(&self) -> Option<(u64, u32)> {
        let block = self.block_plus_one.load(Ordering::Acquire).checked_sub(1)?;
        Some((block, self.tx_index.load(Ordering::Relaxed)))
    }

    fn set(&self, block: u64, tx_index: u32) {
        self.tx_index.store(tx_index, Ordering::Relaxed);
        self.block_plus_one.store(block + 1, Ordering::Release);
    }
}

/// What the sealed side tells the pending side beyond the channel: how far its checks have come. The
/// pending side runs ahead, so a seal it sees may be of a block the sealed side has not looked at yet.
#[derive(Debug)]
pub struct Progress {
    /// The last block whose causes passed: a reducer error, a log that does not decode, or a cause the
    /// dapp's `Glue::causes` named. Starts at the snapshot's block.
    cleared: AtomicU64,
    /// Where the sealed side ended the run on a cause, or could not record one.
    stopped: Cause,
    /// The first cause the run went on past (`OnError::Continue`): from there `cleared` stands still and
    /// nothing is saved, since the state is not one to start from.
    condemned: Cause,
    /// Where the run is: moved by the sides, read by the loop and the health verdict.
    phase: PhaseCell,
}

impl Progress {
    /// A progress that starts at the snapshot's block, with no cause.
    pub fn new(snapshot_block: u64) -> Self {
        Self {
            cleared: AtomicU64::new(snapshot_block),
            stopped: Cause::default(),
            condemned: Cause::default(),
            phase: PhaseCell::default(),
        }
    }

    /// Where the run is.
    pub const fn phase(&self) -> &PhaseCell {
        &self.phase
    }

    /// The last block whose causes passed.
    pub fn cleared(&self) -> u64 {
        self.cleared.load(Ordering::Acquire)
    }

    /// The block and transaction of the cause the sealed side ended the run on, if it did.
    pub fn stopped(&self) -> Option<(u64, u32)> {
        self.stopped.get()
    }

    /// The block and transaction of the first cause the run went on past, if there was one.
    pub fn condemned(&self) -> Option<(u64, u32)> {
        self.condemned.get()
    }

    /// Records the first cause the run went on past.
    pub(crate) fn condemn(&self, block: u64, tx_index: u32) {
        self.condemned.set(block, tx_index);
    }

    /// Records the cause the sealed side ended the run on.
    pub fn stop_at(&self, block: u64, tx_index: u32) {
        self.stopped.set(block, tx_index);
    }

    /// The checks passed `block`: the sealed side calls this for every block whose causes passed.
    pub fn clear(&self, block: u64) {
        self.cleared.store(block, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::Progress;

    /// The causes are read without a lock (the pending thread must never wait on a status reader): none until
    /// set, then exactly what was set, block zero included.
    #[test]
    fn a_cause_is_none_until_set_and_then_what_was_set() {
        let progress = Progress::new(99);
        assert_eq!((progress.stopped(), progress.condemned()), (None, None));
        progress.condemn(0, 7);
        progress.stop_at(27_000_000, u32::MAX);
        assert_eq!(progress.condemned(), Some((0, 7)));
        assert_eq!(progress.stopped(), Some((27_000_000, u32::MAX)));
        assert_eq!(progress.cleared(), 99);
    }
}
