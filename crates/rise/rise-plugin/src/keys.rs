//! Which route keys a worker owns: the routing math, in one place for the host and the plugins.

/// The route keys one worker owns. Records are spread over `partitions` partitions by `key % partitions`,
/// and each partition over `workers` workers by `(key / partitions) % workers`. A `Route::All` record has no
/// key and is for every worker, so `Keys` never filters it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    worker: u64,
    workers: u64,
    partition: u64,
    partitions: u64,
}

impl Keys {
    /// Worker `worker` of `workers`, within partition `partition` of `partitions`.
    ///
    /// # Panics
    /// If a count is zero or an index is not below its count: a wiring mistake, not a runtime condition.
    #[must_use]
    pub const fn new(worker: u64, workers: u64, partition: u64, partitions: u64) -> Self {
        assert!(
            worker < workers && partition < partitions,
            "index out of range"
        );
        Self {
            worker,
            workers,
            partition,
            partitions,
        }
    }

    /// Every key: the scope of one worker in one partition, which is what a full publish for everybody uses.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            worker: 0,
            workers: 1,
            partition: 0,
            partitions: 1,
        }
    }

    /// The worker, within its partition, that owns `key`. The host routes a `Route::To(key)` record to the
    /// partition `key % partitions` and then to this worker.
    #[must_use]
    pub const fn worker_of(key: u64, workers: u64, partitions: u64) -> u64 {
        (key / partitions) % workers
    }

    /// Whether this worker owns `key`.
    #[must_use]
    pub const fn owns(&self, key: u64) -> bool {
        key % self.partitions == self.partition
            && Self::worker_of(key, self.workers, self.partitions) == self.worker
    }
}

#[cfg(test)]
mod tests {
    use super::Keys;

    #[test]
    fn owns_splits_keys_by_partition_then_worker() {
        // 2 partitions of 2 workers: partition 0 holds the even keys, split 0,4,8 | 2,6; partition 1 the odd.
        let owned = |w, p| {
            (0..12)
                .filter(|&k| Keys::new(w, 2, p, 2).owns(k))
                .collect::<Vec<_>>()
        };
        assert_eq!(owned(0, 0), [0, 4, 8]);
        assert_eq!(owned(1, 0), [2, 6, 10]);
        assert_eq!(owned(0, 1), [1, 5, 9]);
        assert_eq!(owned(1, 1), [3, 7, 11]);
    }

    #[test]
    fn all_owns_every_key_and_worker_of_agrees_with_owns() {
        assert!((0..100).all(|k| Keys::all().owns(k)));
        for k in 0..100 {
            let (p, w) = (k % 3, Keys::worker_of(k, 4, 3));
            let owners = (0..4)
                .filter(|&w| Keys::new(w, 4, p, 3).owns(k))
                .collect::<Vec<_>>();
            assert_eq!(owners, [w]);
        }
    }
}
