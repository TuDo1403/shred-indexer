//! The transactions noted since the last flush: the host's one count of them, and what a batch delays.

use std::time::Instant;

use rise_plugin::At;

use crate::latency::{Histogram, Summary};

/// What the host has noted and not yet handed to the plugins' extract.
#[derive(Debug)]
pub(super) struct Batch {
    /// Transactions noted before a flush is forced.
    size: usize,
    /// When each was noted and when its shred arrived.
    noted: Vec<(Instant, Option<Instant>)>,
    /// The last one noted: where the records of the batch are said to come from.
    last: At,
    /// The first one noted since the last flush that had a reducer error.
    failed: Option<At>,
    /// From a transaction being noted to its flush: what a batch delays a verdict by.
    delay: Histogram,
    /// From the arrival of a shred to the end of detecting its transaction.
    detected: Histogram,
    flushes: u64,
    most: u64,
}

impl Batch {
    pub(super) fn new(size: usize) -> Self {
        Self {
            size: size.max(1),
            noted: Vec::new(),
            last: At { block: 0, tx: 0 },
            failed: None,
            delay: Histogram::default(),
            detected: Histogram::default(),
            flushes: 0,
            most: 0,
        }
    }

    pub(super) const fn size(&self) -> usize {
        self.size
    }

    pub(super) const fn len(&self) -> usize {
        self.noted.len()
    }

    pub(super) const fn is_empty(&self) -> bool {
        self.noted.is_empty()
    }

    /// The block of the last transaction noted.
    pub(super) const fn block(&self) -> u64 {
        self.last.block
    }

    /// Notes a transaction; whether the batch is full.
    pub(super) fn note(
        &mut self,
        began: Instant,
        received: Option<Instant>,
        at: At,
        failed: bool,
    ) -> bool {
        if failed {
            self.failed.get_or_insert(at);
        }
        self.last = at;
        self.noted.push((began, received));
        self.noted.len() >= self.size
    }

    /// A flush begins: where it is, when the oldest shred of it arrived (the latency a flush reports is the
    /// longest of its batch), and the first doubt it carries.
    pub(super) fn begin_flush(&mut self) -> (At, Option<Instant>, Option<At>) {
        self.most = self.most.max(self.noted.len() as u64);
        self.flushes += 1;
        let received = self.noted.iter().find_map(|&(_, received)| received);
        (self.last, received, self.failed.take())
    }

    /// The flush is done at `now`: what each transaction waited for it.
    pub(super) fn end_flush(&mut self, now: Instant) {
        for (noted, received) in self.noted.drain(..) {
            self.delay.record(now.saturating_duration_since(noted));
            if let Some(received) = received {
                self.detected
                    .record(now.saturating_duration_since(received));
            }
        }
    }

    /// Forgets what was noted: a rollback publishes the restored state instead.
    pub(super) fn clear(&mut self) {
        self.noted.clear();
        self.failed = None;
    }

    /// The figures of the run: flushes, the most transactions one took, and the two delays.
    pub(super) fn figures(&self) -> (u64, u64, Summary, Summary) {
        (
            self.flushes,
            self.most,
            self.delay.summary(),
            self.detected.summary(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use rise_plugin::At;

    use super::Batch;

    fn at(tx: u32) -> At {
        At { block: 1, tx }
    }

    #[test]
    fn a_batch_is_full_at_its_size_and_a_flush_carries_the_first_doubt_once() {
        let mut batch = Batch::new(3);
        let now = Instant::now();
        assert!(!batch.note(now, None, at(0), false));
        assert!(!batch.note(now, Some(now), at(1), true));
        assert!(batch.note(now, None, at(2), true));
        let (last, received, failed) = batch.begin_flush();
        assert_eq!((last, received, failed), (at(2), Some(now), Some(at(1))));
        batch.end_flush(Instant::now());
        assert!(batch.is_empty());
        assert_eq!(batch.begin_flush().2, None);
        assert_eq!(batch.figures().0, 2);
        assert_eq!(batch.figures().1, 3);
    }

    #[test]
    fn a_size_of_zero_is_a_batch_of_one() {
        assert_eq!(Batch::new(0).size(), 1);
    }

    #[test]
    fn clear_forgets_the_notes_and_the_doubt() {
        let mut batch = Batch::new(8);
        batch.note(Instant::now(), None, at(0), true);
        batch.clear();
        assert!(batch.is_empty());
        assert_eq!(batch.begin_flush().2, None);
    }
}
