//! A fixed-size histogram of durations in whole microseconds.

use std::time::Duration;

use serde::Serialize;

const BUCKETS: usize = 256;

/// Counts of durations in fixed buckets, so two runs are comparable.
///
/// A value below 8 µs has its own bucket. From 8 µs up there are eight buckets per power of two
/// (each at most 12.5 % wide) up to about 4.5 hours; the last bucket takes everything above.
#[derive(Debug, Clone)]
pub struct Histogram {
    counts: [u64; BUCKETS],
    count: u64,
    max_us: u64,
    /// Every sample added up, for the `_sum` of a Prometheus histogram: one add per `record`.
    sum_us: u64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self {
            counts: [0; BUCKETS],
            count: 0,
            max_us: 0,
            sum_us: 0,
        }
    }
}

/// The figures of a [`Histogram`] that go into a report. Microseconds; zeros when nothing was recorded.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Summary {
    /// Samples recorded.
    pub count: u64,
    /// Median.
    pub p50_us: u64,
    /// 90th percentile.
    pub p90_us: u64,
    /// 99th percentile.
    pub p99_us: u64,
    /// 99.9th percentile.
    pub p999_us: u64,
    /// The largest sample, exact.
    pub max_us: u64,
}

fn bucket(us: u64) -> usize {
    if us < 8 {
        return us as usize;
    }
    let e = 63 - us.leading_zeros();
    let sub = (us >> (e - 3)) & 7;
    (8 * (e as usize - 2) + sub as usize).min(BUCKETS - 1)
}

/// The largest value bucket `i` holds. The last bucket has none: its callers use the maximum.
const fn upper_bound(i: usize) -> u64 {
    if i < 8 {
        return i as u64;
    }
    let shift = i / 8 - 1;
    ((8 + i as u64 % 8) << shift) + (1 << shift) - 1
}

impl Histogram {
    /// Counts one duration.
    pub fn record(&mut self, took: Duration) {
        let us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        self.counts[bucket(us)] += 1;
        self.count += 1;
        self.max_us = self.max_us.max(us);
        self.sum_us = self.sum_us.saturating_add(us);
    }

    /// The sum of every duration recorded, in microseconds.
    pub(crate) const fn sum_us(&self) -> u64 {
        self.sum_us
    }

    /// Every bucket as its upper bound in microseconds and its count, in rising order. The last bucket takes
    /// everything above the range, so its bound is `u64::MAX`.
    pub fn buckets(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.counts.iter().enumerate().map(|(i, n)| {
            (
                if i == BUCKETS - 1 {
                    u64::MAX
                } else {
                    upper_bound(i)
                },
                *n,
            )
        })
    }

    /// Adds what `other` counted.
    pub fn merge(&mut self, other: &Self) {
        for (mine, theirs) in self.counts.iter_mut().zip(&other.counts) {
            *mine += theirs;
        }
        self.count += other.count;
        self.sum_us = self.sum_us.saturating_add(other.sum_us);
        self.max_us = self.max_us.max(other.max_us);
    }

    /// The value at `per_mille` thousandths by nearest rank: the upper bound of the bucket that
    /// holds it, never above the largest value recorded; 0 when empty.
    pub(crate) fn quantile_us(&self, per_mille: u32) -> u64 {
        let rank = (self.count * u64::from(per_mille)).div_ceil(1000).max(1);
        let mut seen = 0;
        for (i, n) in self.counts.iter().enumerate() {
            seen += n;
            if seen >= rank {
                return if i == BUCKETS - 1 {
                    self.max_us
                } else {
                    upper_bound(i).min(self.max_us)
                };
            }
        }
        0
    }

    /// The count, four quantiles and the maximum.
    pub fn summary(&self) -> Summary {
        Summary {
            count: self.count,
            p50_us: self.quantile_us(500),
            p90_us: self.quantile_us(900),
            p99_us: self.quantile_us(990),
            p999_us: self.quantile_us(999),
            max_us: self.max_us,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_summary_is_zeros() {
        assert_eq!(Histogram::default().summary(), Summary::default());
    }

    #[test]
    fn merging_two_histograms_is_recording_into_one() {
        let (mut a, mut b, mut both) = (
            Histogram::default(),
            Histogram::default(),
            Histogram::default(),
        );
        for us in [3, 40, 900] {
            a.record(Duration::from_micros(us));
            both.record(Duration::from_micros(us));
        }
        for us in [7, 12_000] {
            b.record(Duration::from_micros(us));
            both.record(Duration::from_micros(us));
        }
        a.merge(&b);
        assert_eq!(a.summary(), both.summary());
    }

    #[test]
    fn values_below_eight_are_exact() {
        let mut h = Histogram::default();
        for us in [0, 1, 7] {
            h.record(Duration::from_micros(us));
        }
        assert_eq!(
            (h.quantile_us(1), h.quantile_us(500), h.quantile_us(1000)),
            (0, 1, 7)
        );
    }

    #[test]
    fn quantiles_are_within_an_eighth_above_the_true_value() {
        let mut h = Histogram::default();
        for us in 1..=1000 {
            h.record(Duration::from_micros(us));
        }
        let s = h.summary();
        assert_eq!((s.count, s.max_us), (1000, 1000));
        for (got, exact) in [(s.p50_us, 500), (s.p90_us, 900), (s.p99_us, 990)] {
            assert!(got >= exact && got * 8 <= exact * 9, "{got} for {exact}");
        }
        assert_eq!(s.p999_us, 1000); // capped at the largest value recorded
    }

    #[test]
    fn the_buckets_add_up_to_the_count_and_the_sum_is_exact() {
        let mut h = Histogram::default();
        for us in [0, 3, 40, 900, 900, 12_000] {
            h.record(Duration::from_micros(us));
        }
        h.record(Duration::from_secs(48 * 3600));
        let buckets: Vec<_> = h.buckets().collect();
        assert_eq!(buckets.len(), BUCKETS);
        assert_eq!(
            buckets.iter().map(|(_, n)| n).sum::<u64>(),
            h.summary().count
        );
        // Bounds rise, and a sample is counted in the first bucket whose bound holds it.
        assert!(buckets.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(
            buckets.iter().find(|(_, n)| *n == 2).map(|b| b.0 >= 900),
            Some(true)
        );
        assert_eq!(
            h.sum_us(),
            3 + 40 + 900 + 900 + 12_000 + 48 * 3600 * 1_000_000
        );
    }

    #[test]
    fn a_value_beyond_the_range_is_kept_as_the_maximum() {
        let mut h = Histogram::default();
        h.record(Duration::from_secs(48 * 3600));
        let s = h.summary();
        assert_eq!(
            (s.count, s.max_us, s.p50_us),
            (1, 48 * 3600 * 1_000_000, 48 * 3600 * 1_000_000)
        );
    }
}
