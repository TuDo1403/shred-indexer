//! What the pending thread knows of one worker thread, and the one function that moves it.

use std::time::{Duration, Instant};

/// The least and the most time between two attempts to rebuild a worker that fell behind.
const RETRY_MIN: Duration = Duration::from_millis(50);
const RETRY_MAX: Duration = Duration::from_secs(2);

/// What the pending thread knows of one worker thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Health {
    /// Takes frames.
    Live,
    /// A frame was dropped: stale until reset and sent its keys again, which is not tried before `retry_at`;
    /// `delay` is how long the next failure waits, growing to a limit.
    Behind { retry_at: Instant, delay: Duration },
    /// The reset went in and the batch of its keys is next.
    Resetting { delay: Duration },
    /// The thread ended (it panicked): its queue is closed, and no rebuild helps.
    Dead,
}

/// What happens to a worker's queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Event {
    /// A frame did not fit the queue, at this time.
    Dropped(Instant),
    /// The queue is closed.
    Gone,
    /// The reset went in.
    ResetSent,
    /// The reset, or the batch after it, did not fit, at this time.
    Refused(Instant),
    /// The batch went in.
    Rebuilt,
}

impl Health {
    /// The one transition function. An event that does not apply to the state changes nothing.
    pub(super) fn on(self, event: Event) -> Self {
        let wait = |delay: Duration, now: Instant| Self::Behind {
            retry_at: now + delay,
            delay: (delay * 2).min(RETRY_MAX),
        };
        match (self, event) {
            (Self::Dead, _) | (_, Event::Gone) => Self::Dead,
            (Self::Live, Event::Dropped(now)) => Self::Behind {
                retry_at: now,
                delay: RETRY_MIN,
            },
            (Self::Behind { delay, .. }, Event::ResetSent) => Self::Resetting { delay },
            (Self::Behind { delay, .. } | Self::Resetting { delay }, Event::Refused(now)) => {
                wait(delay, now)
            }
            (Self::Resetting { .. }, Event::Rebuilt) => Self::Live,
            (state, _) => state,
        }
    }

    /// Whether a rebuild is to be tried now.
    pub(super) fn due(self, now: Instant) -> bool {
        matches!(self, Self::Behind { retry_at, .. } if now >= retry_at)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Event, Health, RETRY_MAX, RETRY_MIN};

    /// Every row of the transition function: a state, an event, and the state it makes.
    #[test]
    fn every_transition_is_the_documented_one() {
        let now = Instant::now();
        let behind = |retry_at, delay| Health::Behind { retry_at, delay };
        let rows = [
            (Health::Live, Event::Dropped(now), behind(now, RETRY_MIN)),
            (Health::Live, Event::Gone, Health::Dead),
            (Health::Live, Event::ResetSent, Health::Live),
            (Health::Live, Event::Rebuilt, Health::Live),
            (
                behind(now, RETRY_MIN),
                Event::ResetSent,
                Health::Resetting { delay: RETRY_MIN },
            ),
            (
                behind(now, RETRY_MIN),
                Event::Refused(now),
                behind(now + RETRY_MIN, RETRY_MIN * 2),
            ),
            (
                behind(now, RETRY_MAX),
                Event::Refused(now),
                behind(now + RETRY_MAX, RETRY_MAX),
            ),
            (
                behind(now, RETRY_MIN),
                Event::Dropped(now),
                behind(now, RETRY_MIN),
            ),
            (behind(now, RETRY_MIN), Event::Gone, Health::Dead),
            (
                Health::Resetting { delay: RETRY_MIN },
                Event::Rebuilt,
                Health::Live,
            ),
            (
                Health::Resetting { delay: RETRY_MIN },
                Event::Refused(now),
                behind(now + RETRY_MIN, RETRY_MIN * 2),
            ),
            (
                Health::Resetting { delay: RETRY_MIN },
                Event::Gone,
                Health::Dead,
            ),
            (Health::Dead, Event::Rebuilt, Health::Dead),
            (Health::Dead, Event::Dropped(now), Health::Dead),
        ];
        for (from, event, to) in rows {
            assert_eq!(from.on(event), to, "{from:?} on {event:?}");
        }
    }

    #[test]
    fn only_a_worker_behind_is_due_and_only_after_its_wait() {
        let now = Instant::now();
        let later = now + Duration::from_millis(10);
        let behind = Health::Behind {
            retry_at: later,
            delay: RETRY_MIN,
        };
        assert!(!behind.due(now) && behind.due(later));
        assert!(!Health::Live.due(later) && !Health::Dead.due(later));
        assert!(!Health::Resetting { delay: RETRY_MIN }.due(later));
    }
}
