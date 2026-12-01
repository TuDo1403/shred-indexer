//! Where a run is: one value, [`Phase`], one transition function, [`Phase::on`], and one shared cell,
//! [`PhaseCell`], that every side moves it through. [`Exit::code`] is the one table of exit codes.
//!
//! A run starts from a checked state, catches up from receipts until a block seals from shreds, then follows the
//! chain live. A stop signal makes it wait for the blocks pending holds to seal (draining), and a run ends
//! either when that is done or when the sealed side ended it on a cause. The pending side moves it at a seal from
//! shreds and at the stop, the sealed side at a cause, the run at its start and its end: never per shred or per
//! transaction. Whoever reads it (the loop's drain, the health verdict) reads this value and keeps no copy of its own
//! beyond the one it got from the move it made.

use std::sync::atomic::{AtomicU8, Ordering};

/// How a run ended, and so the process exit code it asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The run proved what it is for: no cause, stopped on or gone past, pending equal to sealed, shreds sealed
    /// blocks to the end.
    Proved,
    /// Anything else that is not a stop on a cause or an unfinished drain: a reducer error was recorded, a cause
    /// was gone past (`--on-error continue`), pending differed from the sealed state, the run stopped while still
    /// catching up, the shred stream was lost or fewer than half of the blocks after catch-up sealed from shreds,
    /// or a plugin's output did not reach its consumer.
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    /// The start state is being checked against the endpoint.
    #[default]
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

    /// Whether a stop has come, or the run ended: the loop takes no more shreds past the block it stopped at.
    pub const fn stopping(self) -> bool {
        matches!(self, Self::Draining | Self::Ended(_))
    }

    /// Whether the run is past its catch-up: live, draining or ended. The health verdict judges a run that is
    /// not by the lighter rules of a start.
    pub(crate) const fn caught_up(self) -> bool {
        !matches!(self, Self::Starting | Self::CatchingUp)
    }

    const fn to_bits(self) -> u8 {
        match self {
            Self::Starting => 0,
            Self::CatchingUp => 1,
            Self::Live => 2,
            Self::Draining => 3,
            Self::Ended(Exit::Proved) => 4,
            Self::Ended(Exit::Unproven) => 5,
            Self::Ended(Exit::Cause) => 6,
            Self::Ended(Exit::Unsealed) => 7,
        }
    }

    const fn from_bits(bits: u8) -> Self {
        match bits {
            0 => Self::Starting,
            1 => Self::CatchingUp,
            2 => Self::Live,
            3 => Self::Draining,
            4 => Self::Ended(Exit::Proved),
            5 => Self::Ended(Exit::Unproven),
            6 => Self::Ended(Exit::Cause),
            _ => Self::Ended(Exit::Unsealed),
        }
    }
}

/// A run's [`Phase`], shared by the sides that move it and the readers that judge it. Every move is
/// [`Phase::on`] applied to the value held, so two sides moving it at once still pass through the one function.
#[derive(Debug, Default)]
pub struct PhaseCell(AtomicU8);

impl PhaseCell {
    /// The phase now.
    pub fn get(&self) -> Phase {
        Phase::from_bits(self.0.load(Ordering::Acquire))
    }

    /// Moves the phase by `event` and returns the phase after it, which is the one a caller that decides on it
    /// should decide on.
    pub fn apply(&self, event: Event) -> Phase {
        let mut now = self.0.load(Ordering::Acquire);
        loop {
            let next = Phase::from_bits(now).on(event);
            if next.to_bits() == now {
                return next;
            }
            match self.0.compare_exchange_weak(
                now,
                next.to_bits(),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return next,
                Err(seen) => now = seen,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{Event, Exit, Phase, PhaseCell};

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

    /// Every phase that has not ended against every event, as literal rows: (phase, event, phase after).
    #[test]
    fn every_transition_of_a_run_that_has_not_ended_is_the_documented_one() {
        use Event::{Cause, Finished, Sealed, Started, Stop};
        use Phase::{CatchingUp, Draining, Ended, Live, Starting};
        let rows = [
            (Starting, Started, CatchingUp),
            (Starting, Sealed { from_shreds: false }, Starting),
            (Starting, Sealed { from_shreds: true }, Starting),
            (Starting, Stop, Draining),
            (Starting, Cause, Ended(Exit::Cause)),
            (Starting, Finished(Exit::Proved), Ended(Exit::Proved)),
            (Starting, Finished(Exit::Unproven), Ended(Exit::Unproven)),
            (Starting, Finished(Exit::Cause), Ended(Exit::Cause)),
            (Starting, Finished(Exit::Unsealed), Ended(Exit::Unsealed)),
            (CatchingUp, Started, CatchingUp),
            (CatchingUp, Sealed { from_shreds: false }, CatchingUp),
            (CatchingUp, Sealed { from_shreds: true }, Live),
            (CatchingUp, Stop, Draining),
            (CatchingUp, Cause, Ended(Exit::Cause)),
            (CatchingUp, Finished(Exit::Proved), Ended(Exit::Proved)),
            (CatchingUp, Finished(Exit::Unproven), Ended(Exit::Unproven)),
            (CatchingUp, Finished(Exit::Cause), Ended(Exit::Cause)),
            (CatchingUp, Finished(Exit::Unsealed), Ended(Exit::Unsealed)),
            (Live, Started, Live),
            (Live, Sealed { from_shreds: false }, Live),
            (Live, Sealed { from_shreds: true }, Live),
            (Live, Stop, Draining),
            (Live, Cause, Ended(Exit::Cause)),
            (Live, Finished(Exit::Proved), Ended(Exit::Proved)),
            (Live, Finished(Exit::Unproven), Ended(Exit::Unproven)),
            (Live, Finished(Exit::Cause), Ended(Exit::Cause)),
            (Live, Finished(Exit::Unsealed), Ended(Exit::Unsealed)),
            (Draining, Started, Draining),
            (Draining, Sealed { from_shreds: false }, Draining),
            (Draining, Sealed { from_shreds: true }, Draining),
            (Draining, Stop, Draining),
            (Draining, Cause, Ended(Exit::Cause)),
            (Draining, Finished(Exit::Proved), Ended(Exit::Proved)),
            (Draining, Finished(Exit::Unproven), Ended(Exit::Unproven)),
            (Draining, Finished(Exit::Cause), Ended(Exit::Cause)),
            (Draining, Finished(Exit::Unsealed), Ended(Exit::Unsealed)),
        ];
        for (phase, event, after) in rows {
            assert_eq!(phase.on(event), after, "{phase:?} on {event:?}");
        }
    }

    /// An ended run stays as it ended, whatever comes.
    #[test]
    fn an_ended_run_stays_ended() {
        for exit in [Exit::Proved, Exit::Unproven, Exit::Cause, Exit::Unsealed] {
            for event in EVENTS {
                assert_eq!(
                    Phase::Ended(exit).on(event),
                    Phase::Ended(exit),
                    "{event:?}"
                );
            }
        }
    }

    /// What the loop and the health verdict ask of a phase, one row each.
    #[test]
    fn stopping_and_caught_up_are_as_documented() {
        let rows = [
            (Phase::Starting, false, false),
            (Phase::CatchingUp, false, false),
            (Phase::Live, false, true),
            (Phase::Draining, true, true),
            (Phase::Ended(Exit::Proved), true, true),
            (Phase::Ended(Exit::Cause), true, true),
        ];
        for (phase, stopping, caught_up) in rows {
            assert_eq!(
                (phase.stopping(), phase.caught_up()),
                (stopping, caught_up),
                "{phase:?}"
            );
        }
    }

    /// Every phase survives the byte the cell keeps it in, and no two share one.
    #[test]
    fn a_phase_round_trips_through_the_cell_s_byte() {
        for phase in PHASES {
            assert_eq!(Phase::from_bits(phase.to_bits()), phase);
        }
        let mut bytes = PHASES.map(Phase::to_bits);
        bytes.sort_unstable();
        assert_eq!(bytes, [0, 1, 2, 3, 4, 5, 6, 7]);
    }

    /// The cell moves a live run as the function does, and says the phase after the move.
    #[test]
    fn the_cell_moves_a_live_run_as_the_function_does() {
        for event in EVENTS {
            let cell = PhaseCell::default();
            cell.apply(Event::Started);
            cell.apply(Event::Sealed { from_shreds: true });
            assert_eq!(cell.get(), Phase::Live);
            assert_eq!(cell.apply(event), Phase::Live.on(event), "{event:?}");
            assert_eq!(cell.get(), Phase::Live.on(event));
        }
    }

    fn event() -> impl Strategy<Value = Event> {
        prop::sample::select(EVENTS.to_vec())
    }

    proptest! {
        /// The cell holds exactly what folding `Phase::on` over the same events gives, whatever the events.
        #[test]
        fn the_cell_equals_the_fold_of_the_function(events in prop::collection::vec(event(), 0..40)) {
            let cell = PhaseCell::default();
            let mut phase = Phase::Starting;
            for event in events {
                phase = phase.on(event);
                prop_assert_eq!(cell.apply(event), phase);
                prop_assert_eq!(cell.get(), phase);
            }
        }

        /// A run that was told to stop before it went live never goes live.
        #[test]
        fn a_run_stopped_in_its_catch_up_never_goes_live(events in prop::collection::vec(event(), 0..40)) {
            let mut phase = Phase::CatchingUp.on(Event::Stop);
            for event in events {
                phase = phase.on(event);
                prop_assert_ne!(phase, Phase::Live);
                prop_assert_ne!(phase, Phase::CatchingUp);
            }
        }
    }
}
