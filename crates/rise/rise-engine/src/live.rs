//! The counters of a pending-side observer that the status line reads while the run goes on.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use rise_plugin::Severity;

use crate::host::Verdicts;

/// What one plugin dropped or rebuilt. Each plugin has its own, which its slot and its workers' outboxes add to
/// with one relaxed add, so that a metric can say whose they are.
#[derive(Debug, Default)]
pub struct Drops {
    /// Messages dropped because the consumer's queue was full.
    pub queue_overflows: AtomicU64,
    /// Updates dropped because a worker's queue was full.
    pub shard_overflows: AtomicU64,
    /// Times a worker that had fallen behind was rebuilt.
    pub shard_resets: AtomicU64,
}

/// The counters that the status line reads while the run goes on: the workers and the consumers count into
/// these as well as into their own reports.
#[derive(Debug, Default)]
pub struct Live {
    /// Every plugin's [`Drops`], filed by name when the plugin starts: a series from the start, so that the first
    /// drop is an increase and an alert rule that adds the three counters finds all three.
    pub drops: Mutex<BTreeMap<&'static str, Arc<Drops>>>,
    /// Times the state became suspect.
    pub suspect_periods: AtomicU64,
    /// Whether a plugin has a feed, which the status line then reports.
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
    /// is the host's `dead`.
    pub dead: Mutex<BTreeMap<&'static str, u64>>,
    /// Where the workers file when each flush's delivery ended, for the end to end latency of a flush.
    pub verdicts: Verdicts,
}

impl std::fmt::Display for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let sum = |field: fn(&Drops) -> &AtomicU64| {
            self.drops.lock().map_or(0, |drops| {
                drops.values().map(|drops| load(field(drops))).sum::<u64>()
            })
        };
        write!(
            f,
            "queue_overflows={} shard_overflows={} shard_resets={} suspect_periods={}",
            sum(|d| &d.queue_overflows),
            sum(|d| &d.shard_overflows),
            sum(|d| &d.shard_resets),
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
