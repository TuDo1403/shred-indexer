//! The end to end verdict of each flush that carried a shred, taken in a fixed ring so that a run of any length
//! keeps no sample for each flush.
//!
//! The loop gives a flush a number and files its shred's arrival under it ([`Verdicts::begin`]); each worker
//! that checks something for the flush files the end of its delivery ([`Verdicts::end`]); the flush's verdict
//! is the latest end minus the arrival, and it is taken into a [`Histogram`] when the loop reuses the cell, or
//! at the end of the run. A worker more than `CELLS` flushes behind finds its cell refiled and adds nothing: its
//! flush is not measured, which only a worker that far behind (and so about to be rebuilt) would cause.

use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

use crate::latency::Histogram;

const CELLS: usize = 1024;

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
}

impl Default for Verdicts {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            cells: (0..CELLS).map(|_| Cell::default()).collect(),
        }
    }
}

impl Verdicts {
    fn nanos(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.origin).as_nanos() as u64
    }

    fn cell(&self, flush: u64) -> &Cell {
        &self.cells[flush as usize % CELLS]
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

    use super::{CELLS, Verdicts};
    use crate::latency::Histogram;

    #[test]
    fn a_flush_is_the_latest_end_and_a_reused_cell_is_taken_once() {
        let verdicts = Verdicts::default();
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
        verdicts.begin(1 + CELLS as u64, ms(40), &mut taken);
        verdicts.end(1, ms(900));
        verdicts.end(1 + CELLS as u64, ms(45));
        verdicts.drain(&mut taken);
        let summary = taken.summary();
        assert_eq!(summary.count, 2);
        assert!((29_000..=31_000).contains(&summary.max_us), "{summary:?}");
    }
}
