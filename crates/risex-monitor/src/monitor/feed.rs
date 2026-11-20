//! The monitor's side of the feed: the ring's writer and what it counted.
//!
//! The writer is on the pending thread, which waits for nothing: [`Feed::write`] copies a frame into a mapped
//! file and publishes a counter. It never blocks, never allocates and never reads what a reader did, and after
//! the file is created nothing it does can fail the run: a frame that cannot be written is counted and
//! marked in the ring.

use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use risex_feed::{Pushed, Writer};
use risex_views::{At, Update};

/// The ring and the counts the status line and the report read.
#[derive(Debug)]
pub(super) struct Feed {
    writer: Writer,
    pub(super) frames: u64,
    pub(super) lost: u64,
    /// The last block recorded in the ring's index.
    last_block: Option<u64>,
}

impl Feed {
    /// Creates the ring file at `path` for `size` bytes.
    pub(super) fn create(path: &Path, size: u64) -> eyre::Result<Self> {
        let writer = Writer::create(path, size)
            .map_err(|error| eyre::eyre!("creating the feed at {}: {error}", path.display()))?;
        Ok(Self {
            writer,
            frames: 0,
            lost: 0,
            last_block: None,
        })
    }

    /// Writes one emission of the publisher. A commit carries where it is in the stream and the wall clock
    /// now, once per commit.
    pub(super) fn write(&mut self, update: &Update, at: At) {
        let pushed = if matches!(update, Update::Commit) {
            // A clock before the epoch is a broken clock: the reader's lag then reads as 0, not a failure.
            let wall_ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos() as u64);
            self.writer.push_commit(at, wall_ns)
        } else {
            self.writer.push_update(update)
        };
        self.frames += 1;
        self.lost += u64::from(pushed == Pushed::TooLarge);
    }

    /// The pending state is about to apply a transaction of `block`: a new block, above the last, is recorded in
    /// the ring's index with the doubt in force. One comparison for every other transaction.
    pub(super) fn block_starts(&mut self, block: u64, doubt: Option<At>) {
        if self.last_block.is_none_or(|last| block > last) {
            self.last_block = Some(block);
            self.writer.block_starts(block, doubt);
        }
    }

    /// The ring's run id: what a full set written for it carries.
    pub(super) const fn run(&self) -> u64 {
        self.writer.run_id()
    }

    /// The words written so far.
    pub(super) const fn words(&self) -> u64 {
        self.writer.written_words()
    }
}
