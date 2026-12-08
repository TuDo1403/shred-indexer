//! The dry-run executor: what it knows of each intent's key, and the one function that moves it.
//!
//! "Sent" is a line in a file: nothing is signed or submitted. What a real executor adds (signer, nonces,
//! confirmation from receipts) changes how an intent leaves `InFlight`, not how it enters it.

use std::collections::HashMap;

use alloy::primitives::B256;

/// What the executor knows of one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    /// Never sent, or not for as long as its last deadline lasted.
    New,
    /// Sent, and not to be sent again while the chain is at or before block `until`.
    InFlight { until: u64 },
    /// An intent whose deadline had already passed when it was offered: useless, and not sent.
    Expired,
}

impl State {
    /// The one transition: an intent with `deadline` is offered at block `now`, to a key in this state. Returns
    /// the next state and whether the intent is sent.
    pub(super) const fn offered(self, now: u64, deadline: u64) -> (Self, bool) {
        match self {
            Self::InFlight { until } if now <= until => (self, false),
            _ if now > deadline => (Self::Expired, false),
            _ => (Self::InFlight { until: deadline }, true),
        }
    }
}

/// The in-flight table. Only a key in flight is held: `New` is a key it has none of, and `Expired` is not kept
/// since the next offer of that key is a new one.
#[derive(Debug, Default)]
pub(super) struct Executor {
    /// The newest block any offer was made at: the chain's clock, which never goes back (a rollback does not
    /// unsend what was sent).
    now: u64,
    table: HashMap<B256, State>,
}

impl Executor {
    /// Moves the clock to `block` and forgets the keys whose deadline has passed.
    pub(super) fn at(&mut self, block: u64) {
        self.now = self.now.max(block);
        let now = self.now;
        self.table
            .retain(|_, state| matches!(state, State::InFlight { until } if now <= *until));
    }

    /// Whether the intent is sent now, at the clock [`Executor::at`] set.
    pub(super) fn offer(&mut self, key: B256, deadline: u64) -> bool {
        let state = self.table.get(&key).copied().unwrap_or(State::New);
        let (next, send) = state.offered(self.now, deadline);
        if matches!(next, State::InFlight { .. }) {
            self.table.insert(key, next);
        }
        send
    }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::B256;

    use super::{Executor, State};

    /// Every row of the transition function: a state, the block, the deadline, and what comes of the offer.
    #[test]
    fn every_transition_is_the_documented_one() {
        let rows = [
            (State::New, 10, 20, State::InFlight { until: 20 }, true),
            (State::New, 21, 20, State::Expired, false),
            (State::New, 20, 20, State::InFlight { until: 20 }, true),
            (
                State::InFlight { until: 20 },
                15,
                40,
                State::InFlight { until: 20 },
                false,
            ),
            (
                State::InFlight { until: 20 },
                20,
                40,
                State::InFlight { until: 20 },
                false,
            ),
            (
                State::InFlight { until: 20 },
                21,
                40,
                State::InFlight { until: 40 },
                true,
            ),
            (
                State::InFlight { until: 20 },
                21,
                21,
                State::InFlight { until: 21 },
                true,
            ),
            (State::InFlight { until: 20 }, 25, 24, State::Expired, false),
            (State::Expired, 30, 40, State::InFlight { until: 40 }, true),
            (State::Expired, 30, 29, State::Expired, false),
        ];
        for (from, now, deadline, to, sent) in rows {
            assert_eq!(from.offered(now, deadline), (to, sent), "{from:?} at {now}");
        }
    }

    #[test]
    fn an_intent_in_flight_is_dropped_until_its_deadline() {
        let mut executor = Executor::default();
        let (key, other) = (B256::repeat_byte(1), B256::repeat_byte(2));
        executor.at(10);
        assert!(executor.offer(key, 12), "the first offer is sent");
        assert!(executor.offer(other, 12), "another key is its own");
        for block in [10, 11, 12] {
            executor.at(block);
            assert!(
                !executor.offer(key, 12),
                "block {block} is within the deadline"
            );
        }
        // The deadline passed: the key is free again, and the clock does not go back with a lower block.
        executor.at(13);
        assert!(executor.offer(key, 20));
        executor.at(5);
        assert!(!executor.offer(key, 20), "a rollback does not unsend");
        // An intent that is late when it is offered is not sent, and does not hold its key.
        executor.at(30);
        assert!(!executor.offer(key, 25));
        assert!(executor.offer(key, 31));
    }
}
