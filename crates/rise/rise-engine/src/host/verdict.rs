//! The end to end verdict of each flush that carried a shred, taken in a fixed ring so that a run of any length
//! keeps no sample for each flush. "Verdict" is the engine's word for a plugin's output for a block, and the
//! report's `shred_to_verdict` and `late_verdicts`, which `scripts/live-compare.sh` reads, carry it.
//!
//! The loop gives a flush a number and files its shred's arrival under it ([`Verdicts::begin`]); each worker
//! that checks something for the flush files the end of its delivery ([`Verdicts::end`]); the flush's verdict
//! is the latest end minus the arrival, and it is taken into a [`Histogram`] when the loop reuses the cell, or
//! at the end of the run.
//!
//! The ring is as deep as the deepest worker queue (two more): a worker's queue holds that many commits, so a
//! worker that is not more than that many numbered flushes behind ends a flush before the loop numbers one that
//! reuses its cell. Were the ring shallower, the slowest worker's end would find its cell refiled and the flush
//! would be measured at the end of a fast worker instead: the verdict would read low exactly when a worker is
//! slow. A worker falls that far behind by drops (and is rebuilt, with old commits still queued) or by one long
//! delivery while flushes that send it nothing pass; its end then finds the cell refiled and is counted
//! ([`Verdicts::late`]). The count is not complete: an end that loads the cell's flush just before the loop refiles
//! the cell writes into the new flush's cell unseen, and no later check can tell it from an end that came first,
//! short of a lock on the loop's path. The race cannot make the new flush's verdict read high: a late end is always
//! earlier than any real end of that flush (its time is taken before its load of the old number), so the race can only
//! give a flush that no worker ended an extra short verdict.

use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

use crate::latency::Histogram;

/// One flush: its number (0 is no flush), its shred's arrival and the latest end of a delivery, both in
/// nanoseconds since [`Verdicts`]' origin (an end of 0 is none yet).
#[derive(Debug, Default)]
struct Cell {
    flush: AtomicU64,
    received: AtomicU64,
    end: AtomicU64,
}

/// See the module documentation.
#[derive(Debug)]
pub struct Verdicts {
    origin: Instant,
    cells: Box<[Cell]>,
    /// Ends that found their flush's cell refiled.
    late: AtomicU64,
}

/// The smallest ring (three cells): what a `Live` has until the host sizes the ring.
impl Default for Verdicts {
    fn default() -> Self {
        Self::new(1)
    }
}

impl Verdicts {
    /// A ring for workers whose queues hold `queue` messages at most.
    pub fn new(queue: usize) -> Self {
        Self {
            origin: Instant::now(),
            cells: (0..queue + 2).map(|_| Cell::default()).collect(),
            late: AtomicU64::new(0),
        }
    }

    /// How many ends found their flush's cell refiled.
    pub fn late(&self) -> u64 {
        self.late.load(Relaxed)
    }

    fn nanos(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.origin).as_nanos() as u64
    }

    fn cell(&self, flush: u64) -> &Cell {
        &self.cells[flush as usize % self.cells.len()]
    }

    /// Flush number `flush` (from 1, counting up) had a shred that arrived at `received`. Takes into `into` the
    /// verdict of the flush this cell held before.
    pub(super) fn begin(&self, flush: u64, received: Instant, into: &mut Histogram) {
        let cell = self.cell(flush);
        take(cell, into);
        cell.end.store(0, Relaxed);
        cell.received.store(self.nanos(received), Relaxed);
        cell.flush.store(flush, Relaxed);
    }

    /// A worker's delivery for flush `flush` ended at `at`.
    pub(super) fn end(&self, flush: u64, at: Instant) {
        let cell = self.cell(flush);
        if cell.flush.load(Relaxed) == flush {
            cell.end.fetch_max(self.nanos(at), Relaxed);
        } else {
            self.late.fetch_add(1, Relaxed);
        }
    }

    /// Takes every verdict still held, once the workers have ended.
    pub(super) fn drain(&self, into: &mut Histogram) {
        for cell in &self.cells {
            take(cell, into);
        }
    }
}

/// Records a cell's flush if a worker ended a delivery for it, and empties the cell.
fn take(cell: &Cell, into: &mut Histogram) {
    if cell.flush.swap(0, Relaxed) == 0 {
        return;
    }
    let (received, end) = (cell.received.load(Relaxed), cell.end.load(Relaxed));
    if end > received {
        into.record(Duration::from_nanos(end - received));
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::Verdicts;
    use crate::latency::Histogram;

    #[test]
    fn a_flush_is_the_latest_end_and_a_reused_cell_is_taken_once() {
        let verdicts = Verdicts::new(2);
        let cells = verdicts.cells.len() as u64;
        let mut taken = Histogram::default();
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        verdicts.begin(1, t, &mut taken);
        verdicts.end(1, ms(30));
        verdicts.end(1, ms(10));
        // A flush no worker ended a delivery for has no verdict.
        verdicts.begin(2, ms(1), &mut taken);
        assert_eq!(taken.summary().count, 0);
        // The cell of flush 1 is reused: its verdict is taken, and a worker late for it adds nothing.
        verdicts.begin(1 + cells, ms(40), &mut taken);
        verdicts.end(1, ms(900));
        assert_eq!(verdicts.late(), 1);
        verdicts.end(1 + cells, ms(45));
        verdicts.drain(&mut taken);
        let summary = taken.summary();
        assert_eq!(summary.count, 2);
        assert!((29_000..=31_000).contains(&summary.max_us), "{summary:?}");
    }
}
