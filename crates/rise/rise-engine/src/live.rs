//! The counters of a pending-side observer that the status line reads while the run goes on.

use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use rise_plugin::Severity;

use crate::host::Verdicts;

/// The monitor's counters that the status line reads while the run goes on: the shards and the consumer
/// count into these as well as into their own reports.
#[derive(Debug, Default)]
pub struct Live {
    /// Messages dropped because the consumer's queue was full.
    pub queue_overflows: AtomicU64,
    /// Updates dropped because a shard's queue was full.
    pub shard_overflows: AtomicU64,
    /// Times a shard that had fallen behind was rebuilt.
    pub shard_resets: AtomicU64,
    /// Times the state became suspect.
    pub suspect_periods: AtomicU64,
    /// Whether the monitor has a feed, which the status line then reports.
    pub feed: bool,
    /// Frames and words written to the feed, and updates it lost.
    pub feed_frames: AtomicU64,
    /// See [`Live::feed_frames`].
    pub feed_words: AtomicU64,
    /// See [`Live::feed_frames`].
    pub feed_lost: AtomicU64,
    /// The alerts that are on, by name and subject, with how loud each is: what the alert gauge shows. Written
    /// when one changes.
    pub alerts: Mutex<BTreeMap<(&'static str, u64), Severity>>,
    /// For each plugin that is not critical, how many of its workers have died: a series from the start, so that a
    /// death is an increase and not a counter that first appears at 1. A critical worker's death ends the run and
    /// is the monitor's `dead`.
    pub dead: Mutex<BTreeMap<&'static str, u64>>,
    /// Where the workers file when each flush's delivery ended, for the end to end verdict.
    pub verdicts: Verdicts,
}

impl std::fmt::Display for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        write!(
            f,
            "queue_overflows={} shard_overflows={} shard_resets={} suspect_periods={}",
            load(&self.queue_overflows),
            load(&self.shard_overflows),
            load(&self.shard_resets),
            load(&self.suspect_periods),
        )?;
        if self.feed {
            write!(
                f,
                " feed_frames={} feed_words={} feed_lost={}",
                load(&self.feed_frames),
                load(&self.feed_words),
                load(&self.feed_lost),
            )?;
        }
        Ok(())
    }
}
