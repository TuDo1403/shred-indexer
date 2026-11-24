//! The writer as the host's frame sink: every frame the workers are handed is written to the ring once, before it
//! is routed.
//!
//! The sink is on the pending thread, which waits for nothing: a frame is copied into a mapped file and a
//! counter is published. It never blocks, never allocates and never reads what a reader did, and after the
//! file is created nothing it does can fail the run: a frame that cannot be written is counted and marked in
//! the ring.

use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use rise_plugin::{At, Codec, Frame as Handed, Tap, Written};

use crate::{
    frame::Frame,
    ring::{Pushed, Writer},
};

impl<R: Codec + Send + 'static> Tap<R> for Writer {
    /// Writes one frame. A commit carries where it is in the stream and the wall clock now, once per commit.
    fn frame(&mut self, frame: &Handed<R>) {
        let pushed = match frame {
            Handed::Record(record) => self.push_record(record),
            Handed::Suspect(at) => self.push(&Frame::<R>::Suspect(*at)),
            Handed::Settled => self.push(&Frame::<R>::Settled),
            Handed::Reset => self.push(&Frame::<R>::Reset),
            Handed::Commit(at) => {
                // A clock before the epoch is a broken clock: the reader's lag then reads as 0, not a failure.
                let wall_ns = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_nanos() as u64);
                self.push_commit(*at, wall_ns)
            }
            // The ring has no frame for the time yet: a reader gets it from the commits and the block index.
            Handed::Time { .. } => return,
        };
        self.frames += 1;
        self.lost += u64::from(pushed == Pushed::TooLarge);
    }

    /// A new block, above the last, is recorded in the ring's index with the doubt in force. One comparison for
    /// every other transaction.
    fn block_starts(&mut self, block: u64, doubt: Option<At>) {
        Self::block_starts(self, block, doubt);
    }

    fn written(&self) -> Written {
        Written {
            frames: self.frames,
            words: self.written_words(),
            lost: self.lost,
        }
    }

    fn file(&self) -> Option<(&Path, u64)> {
        Some((&self.path, self.run_id()))
    }
}
