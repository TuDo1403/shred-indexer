//! The monitor's side of the feed: the ring's writer and what it counted.
//!
//! The writer is on the pending thread, which waits for nothing: a frame is copied into a mapped file and a
//! counter is published. It never blocks, never allocates and never reads what a reader did, and after the
//! file is created nothing it does can fail the run: a frame that cannot be written is counted and marked in
//! the ring.

use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use rise_feed::{Pushed, Writer};
use rise_plugin::{At, Frame, Tap, Written};
use risex_views::Update;

use crate::extract::RiskItem;

/// The ring and the counts the status line and the report read.
#[derive(Debug)]
pub struct Feed {
    writer: Writer,
    path: PathBuf,
    frames: u64,
    lost: u64,
    /// The last block recorded in the ring's index.
    last_block: Option<u64>,
}

impl Feed {
    /// Creates the ring file at `path` for `size` bytes.
    pub fn create(path: &Path, size: u64) -> eyre::Result<Self> {
        let writer = Writer::create(path, size)
            .map_err(|error| eyre::eyre!("creating the feed at {}: {error}", path.display()))?;
        Ok(Self {
            writer,
            path: path.to_path_buf(),
            frames: 0,
            lost: 0,
            last_block: None,
        })
    }
}

impl Tap<RiskItem> for Feed {
    /// Writes one frame. A commit carries where it is in the stream and the wall clock now, once per commit.
    fn frame(&mut self, frame: &Frame<RiskItem>) {
        let pushed = match frame {
            Frame::Record(item) => self.writer.push_update(&item.0),
            Frame::Suspect(at) => self.writer.push_update(&Update::Suspect(*at)),
            Frame::Settled => self.writer.push_update(&Update::Settled),
            Frame::Reset => self.writer.push_update(&Update::Reset),
            Frame::Commit(at) => {
                // A clock before the epoch is a broken clock: the reader's lag then reads as 0, not a failure.
                let wall_ns = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_nanos() as u64);
                self.writer.push_commit(*at, wall_ns)
            }
            // The ring has no frame for the time: a reader gets it from the commits and the block index.
            Frame::Time { .. } => return,
        };
        self.frames += 1;
        self.lost += u64::from(pushed == Pushed::TooLarge);
    }

    /// A new block, above the last, is recorded in the ring's index with the doubt in force. One comparison for
    /// every other transaction.
    fn block_starts(&mut self, block: u64, doubt: Option<At>) {
        if self.last_block.is_none_or(|last| block > last) {
            self.last_block = Some(block);
            self.writer.block_starts(block, doubt);
        }
    }

    fn written(&self) -> Written {
        Written {
            frames: self.frames,
            words: self.writer.written_words(),
            lost: self.lost,
        }
    }

    fn file(&self) -> Option<(&Path, u64)> {
        Some((&self.path, self.writer.run_id()))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use rise_feed::{Mirror, ReadError};
    use rise_plugin::{At, Effects, Frame, Tap, Worker};
    use risex_state::position::MarginMode;
    use risex_views::{Leg, RiskRecord, Unknown, Update};

    use super::Feed;
    use crate::{extract::RiskItem, verdicts::RiskWorker};

    /// A record of more legs than a frame takes goes through the feed: the run goes on (the worker got it and
    /// the commit), the feed counts it lost, and a mirror stops at the marker instead of missing the account.
    #[test]
    fn a_record_of_300_legs_is_lost_to_the_feed_and_not_to_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("updates.ring");
        let mut feed = Feed::create(&path, 1 << 20).unwrap();
        let mut mirror = Mirror::open(&path, true).unwrap();
        let mut worker = RiskWorker::new(0, false);
        let mut fx = Effects::default();
        let record = RiskRecord {
            user: 9,
            address: Default::default(),
            active: true,
            stored: None,
            legs: vec![
                Leg {
                    market: 1,
                    margin_mode: MarginMode::Cross,
                    input: Err(Unknown::NoBook),
                };
                300
            ],
        };
        let at = At { block: 1, tx: 1 };
        for frame in [
            Frame::Record(RiskItem(Update::Record(record))),
            Frame::Commit(at),
        ] {
            feed.frame(&frame);
            worker.on(frame, &mut fx);
        }
        let written = feed.written();
        assert_eq!((written.frames, written.lost), (2, 1));
        assert!(
            worker.shard().record(9).is_some(),
            "the run routed it all the same"
        );
        assert!(matches!(mirror.step(), Err(ReadError::Lost)));
        assert!(
            matches!(mirror.step(), Err(ReadError::Lost)),
            "and stays stopped"
        );
    }
}
