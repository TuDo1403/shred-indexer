//! Which route keys a worker owns: the routing math, in one place for the host and the plugins.

use std::{fmt, str::FromStr};

/// Which share of the route keys a process follows: partition `k` of `n`, which owns the keys with
/// `key % n == k`. Route keys are dense ids (an account's registry index, a market id), so the remainder
/// spreads them evenly and no hash is needed. A process on its own is `0/1`, which owns every key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    k: u64,
    n: u64,
}

impl Partition {
    /// Partition `k` of `n`; `None` when `n` is zero or `k` is not below it.
    #[must_use]
    pub const fn new(k: u64, n: u64) -> Option<Self> {
        if k < n { Some(Self { k, n }) } else { None }
    }

    /// The index of the partition.
    #[must_use]
    pub const fn k(&self) -> u64 {
        self.k
    }

    /// How many partitions there are.
    #[must_use]
    pub const fn n(&self) -> u64 {
        self.n
    }

    /// Whether this partition owns `key`. The whole (`n == 1`) skips the division: it is asked of every key
    /// the shred path touches.
    #[must_use]
    pub const fn owns(&self, key: u64) -> bool {
        self.n == 1 || key % self.n == self.k
    }

    /// The keys worker `worker` of `workers` owns within this partition.
    ///
    /// # Panics
    /// If `worker` is not below `workers`.
    #[must_use]
    pub const fn keys(self, worker: u64, workers: u64) -> Keys {
        assert!(worker < workers, "index out of range");
        Keys {
            worker,
            workers,
            partition: self,
        }
    }
}

impl Default for Partition {
    /// The whole: `0/1`.
    fn default() -> Self {
        Self { k: 0, n: 1 }
    }
}

impl fmt::Display for Partition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.k, self.n)
    }
}

impl FromStr for Partition {
    type Err = String;

    /// `K/N` with `N` at least 1 and `K` below it; the error names what was given.
    fn from_str(text: &str) -> Result<Self, String> {
        text.split_once('/')
            .and_then(|(k, n)| Self::new(k.parse().ok()?, n.parse().ok()?))
            .ok_or_else(|| format!("{text:?} is not K/N with N at least 1 and K below N"))
    }
}

/// The route keys one worker owns. Records are spread over `n` partitions by `key % n`, and each partition over
/// `workers` workers by `(key / n) % workers`. A `Route::All` record has no key and is for every worker, so
/// `Keys` never filters it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    worker: u64,
    workers: u64,
    partition: Partition,
}

impl Keys {
    /// Worker `worker` of `workers`, within partition `partition` of `partitions`.
    ///
    /// # Panics
    /// If a count is zero or an index is not below its count: a wiring mistake, not a runtime condition.
    #[must_use]
    pub const fn new(worker: u64, workers: u64, partition: u64, partitions: u64) -> Self {
        match Partition::new(partition, partitions) {
            Some(partition) => partition.keys(worker, workers),
            None => panic!("index out of range"),
        }
    }

    /// Every key: the scope of one worker in one partition, which is what a full publish for everybody uses.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            worker: 0,
            workers: 1,
            partition: Partition { k: 0, n: 1 },
        }
    }

    /// The worker, within its partition, that owns `key`. The host routes a `Route::To(key)` record to the
    /// partition `key % partitions` and then to this worker. One partition skips the division, which the
    /// host asks for every keyed record.
    #[must_use]
    pub const fn worker_of(key: u64, workers: u64, partitions: u64) -> u64 {
        (if partitions == 1 {
            key
        } else {
            key / partitions
        }) % workers
    }

    /// Whether this worker owns `key`.
    #[must_use]
    pub const fn owns(&self, key: u64) -> bool {
        self.partition.owns(key)
            && Self::worker_of(key, self.workers, self.partition.n) == self.worker
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{Keys, Partition};

    #[test]
    fn a_partition_reads_k_over_n_and_refuses_anything_else_naming_it() {
        assert_eq!(
            "1/3".parse::<Partition>(),
            Ok(Partition::new(1, 3).unwrap())
        );
        assert_eq!("0/1".parse::<Partition>(), Ok(Partition::default()));
        for bad in [
            "", "1", "1/", "/2", "a/2", "1/b", "1/0", "2/2", "3/2", "-1/2", "1/2/3", " 1/2",
        ] {
            let error = bad.parse::<Partition>().unwrap_err();
            assert!(error.contains(&format!("{bad:?}")), "{bad:?}: {error}");
        }
    }

    #[test]
    fn a_partition_owns_the_keys_that_leave_its_index() {
        let owned = |k, n| {
            (0..9)
                .filter(|&key| Partition::new(k, n).unwrap().owns(key))
                .collect::<Vec<_>>()
        };
        assert_eq!(owned(0, 3), [0, 3, 6]);
        assert_eq!(owned(2, 3), [2, 5, 8]);
        assert_eq!(owned(0, 1), (0..9).collect::<Vec<_>>());
    }

    /// Three partitions of two workers: every key is owned by one worker of one partition, and the worker the
    /// host routes it to is that one.
    #[test]
    fn three_partitions_of_two_workers_own_every_key_exactly_once() {
        for key in 0..1_000 {
            let owners: Vec<_> = (0..3)
                .flat_map(|p| (0..2).map(move |w| (p, w)))
                .filter(|&(p, w)| Keys::new(w, 2, p, 3).owns(key))
                .collect();
            assert_eq!(owners, [(key % 3, Keys::worker_of(key, 2, 3))], "{key}");
            assert!(Partition::new(key % 3, 3).unwrap().owns(key));
        }
    }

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
