//! Where a run is, as one value with one transition function, and the exit code each way a run ends asks for.
//!
//! A run starts from a checked state, catches up from receipts until a block seals from shreds, then follows the
//! chain live. A stop signal makes it wait for the blocks pending holds to seal (draining), and a run ends
//! either when that is done or when the sealed side ended it on a cause. The process exit code is a function of
//! how it ended and nothing else: [`Exit::code`] is the one table.

/// How a run ended, and so the process exit code it asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The run proved what it is for: no cause, pending equal to sealed, shreds sealed blocks to the end.
    Proved,
    /// Anything else that is not a stop on a cause or an unfinished drain: a reducer error was recorded, pending
    /// differed from the sealed state, the run stopped while still catching up, or the shred stream was lost.
    Unproven,
    /// The run ended itself on a cause and wrote no state.
    Cause,
    /// The drain did not finish: the state written is of the last sealed block and pending held more.
    Unsealed,
}

impl Exit {
    /// The process exit code: 0, 1, 2 or 3.
    pub const fn code(self) -> u8 {
        match self {
            Self::Proved => 0,
            Self::Unproven => 1,
            Self::Cause => 2,
            Self::Unsealed => 3,
        }
    }
}

/// Where a run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The start state is being checked against the endpoint.
    Starting,
    /// Applying sealed blocks from their receipts, until one seals from shreds.
    CatchingUp,
    /// Following the chain: pending is ahead of the sealed side.
    Live,
    /// Told to stop, and waiting for the blocks pending holds to seal.
    Draining,
    /// Over, and how.
    Ended(Exit),
}

/// What moves a run from one phase to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The start state was checked: the run begins from it.
    Started,
    /// The sealed side applied a block; `from_shreds` when pending already held exactly it.
    Sealed {
        /// Whether pending already held exactly this block.
        from_shreds: bool,
    },
    /// The stop signal came.
    Stop,
    /// The sealed side found a cause and the run ends on it.
    Cause,
    /// The run is over, with the exit its report holds.
    Finished(Exit),
}

impl Phase {
    /// The phase after `event`. The one transition function of a run: an ended run stays ended, a run never goes
    /// back to catching up once a block sealed from shreds, and a stop is final.
    pub const fn on(self, event: Event) -> Self {
        match (self, event) {
            (Self::Ended(exit), _) | (_, Event::Finished(exit)) => Self::Ended(exit),
            (_, Event::Cause) => Self::Ended(Exit::Cause),
            (Self::Starting, Event::Started) => Self::CatchingUp,
            (Self::Starting | Self::CatchingUp | Self::Live, Event::Stop) => Self::Draining,
            (Self::CatchingUp, Event::Sealed { from_shreds: true }) => Self::Live,
            (phase, _) => phase,
        }
    }

    /// Whether the run has gone live: a block sealed from shreds and the run has not ended.
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Live)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{Event, Exit, Phase};

    const PHASES: [Phase; 8] = [
        Phase::Starting,
        Phase::CatchingUp,
        Phase::Live,
        Phase::Draining,
        Phase::Ended(Exit::Proved),
        Phase::Ended(Exit::Unproven),
        Phase::Ended(Exit::Cause),
        Phase::Ended(Exit::Unsealed),
    ];

    const EVENTS: [Event; 9] = [
        Event::Started,
        Event::Sealed { from_shreds: false },
        Event::Sealed { from_shreds: true },
        Event::Stop,
        Event::Cause,
        Event::Finished(Exit::Proved),
        Event::Finished(Exit::Unproven),
        Event::Finished(Exit::Cause),
        Event::Finished(Exit::Unsealed),
    ];

    /// The exit codes are the documented ones and no two ways of ending share one.
    #[test]
    fn the_exit_table_is_zero_to_three() {
        let codes = [Exit::Proved, Exit::Unproven, Exit::Cause, Exit::Unsealed].map(Exit::code);
        assert_eq!(codes, [0, 1, 2, 3]);
    }

    /// Every phase and event, against the table a reader would write down.
    #[test]
    fn every_transition_is_the_documented_one() {
        use Phase::{CatchingUp, Draining, Ended, Live, Starting};
        let sealed = |from_shreds| Event::Sealed { from_shreds };
        for phase in PHASES {
            for event in EVENTS {
                let want = match (phase, event) {
                    (Ended(exit), _) | (_, Event::Finished(exit)) => Ended(exit),
                    (_, Event::Cause) => Ended(Exit::Cause),
                    (Starting, Event::Started) => CatchingUp,
                    (Starting | CatchingUp | Live, Event::Stop) => Draining,
                    (CatchingUp, e) if e == sealed(true) => Live,
                    (phase, _) => phase,
                };
                assert_eq!(phase.on(event), want, "{phase:?} on {event:?}");
            }
        }
    }

    fn event() -> impl Strategy<Value = Event> {
        prop::sample::select(EVENTS.to_vec())
    }

    proptest! {
        /// Over any sequence of events: an ended run stays as it ended, a run that has gone live is never again
        /// catching up or starting, and a run that was told to stop never goes live.
        #[test]
        fn a_run_only_moves_forward(events in prop::collection::vec(event(), 0..40)) {
            let mut phase = Phase::Starting;
            let mut live = false;
            let mut stopped = false;
            for event in events {
                let before = phase;
                phase = phase.on(event);
                if let Phase::Ended(_) = before {
                    prop_assert_eq!(phase, before);
                }
                live |= phase.is_live();
                stopped |= event == Event::Stop && !matches!(before, Phase::Ended(_));
                if live {
                    prop_assert!(!matches!(phase, Phase::Starting | Phase::CatchingUp));
                }
                if stopped && !live {
                    prop_assert!(!phase.is_live());
                }
            }
        }
    }
}
