//! What the consumer may believe of the pending state, as one pure value: no clock, thread or channel.
//!
//! Pending runs ahead of the sealed side, whose checks (`cleared`) decide whether a transaction pending saw
//! fail was a real failure. Three things shape the belief, and each call below is one event that moves it:
//!
//! - a **doubt** (`suspect`): the state is not to be trusted from a transaction on. It begins at a failed
//!   transaction or at a cause the run stopped on, is told to the consumer once, and ends when the sealed
//!   side's checks pass the newest block of a failure in it (`Told::Settled`) or when a rollback replaces the
//!   state: pending runs ahead, so a failure of a later block is in its state before the sealed side has
//!   looked at it, and settling at the first one would cover it;
//! - a **condemnation**: the run went on past a cause (`OnError::Continue`), so the state is not trusted from
//!   there for good: nothing settles a doubt any more, and a rollback, which restores a state that cause
//!   already spoiled, starts the doubt again;
//! - a **stand-in**: a rollback the sealed side never answered leaves pending's state replaced by an empty
//!   one, so nothing may be published from it until a rollback completes.

use risex_views::At;

/// What a call tells the consumer, if anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// Nothing changes for the consumer.
    Nothing,
    /// A doubt began at this point.
    Suspect(At),
    /// The doubt is over.
    Settled,
}

/// See the module documentation. A fresh value trusts the state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Trust {
    /// Where the doubt began, if there is one.
    suspect: Option<At>,
    /// The newest block of a failure since the doubt began: the checks must pass it to end the doubt.
    until: u64,
    /// The first cause the run went on past.
    condemned: Option<At>,
    /// Pending's state is a stand-in.
    lost: bool,
}

impl Trust {
    /// A transaction noted failed at `at`: a doubt begins, unless one is already held, which then lasts until
    /// the checks pass this block too.
    pub fn failed(&mut self, at: At) -> Told {
        if self.suspect.is_some() {
            self.until = self.until.max(at.block);
            return Told::Nothing;
        }
        self.suspect = Some(at);
        self.until = at.block;
        Told::Suspect(at)
    }

    /// The run counted a cause at `at` that the state's own errors did not announce: the same as a failure.
    pub fn stopped(&mut self, at: At) -> Told {
        self.failed(at)
    }

    /// The run goes on past a cause at `at`: a doubt begins there, and nothing settles one from now on. Only
    /// the first cause counts.
    pub fn condemned(&mut self, at: At) -> Told {
        if self.condemned.is_some() {
            return Told::Nothing;
        }
        self.condemned = Some(at);
        self.stopped(at)
    }

    /// The sealed side's checks have come as far as block `cleared`: a doubt whose failures are all at or
    /// before it is over, unless the run was condemned.
    pub const fn sealed_through(&mut self, cleared: u64) -> Told {
        if self.condemned.is_none() && self.suspect.is_some() && self.until <= cleared {
            self.suspect = None;
            self.until = 0;
            return Told::Settled;
        }
        Told::Nothing
    }

    /// Pending was replaced by the sealed state (`completed`) or the sealed side ended before it could answer
    /// (`!completed`, and the state is a stand-in). A completed rollback ends the doubts of the state it
    /// replaced; a condemned run's sealed state is not to be trusted either, so that doubt is told again.
    pub fn rolled_back(&mut self, completed: bool) -> Told {
        self.lost = !completed;
        if !completed {
            return Told::Nothing;
        }
        self.suspect = None;
        self.until = 0;
        match self.condemned {
            Some(at) => self.stopped(at),
            None => Told::Nothing,
        }
    }

    /// Whether anything may be published from pending's state: false while it is a stand-in.
    pub const fn may_publish(&self) -> bool {
        !self.lost
    }

    /// Where the doubt began, if there is one.
    pub const fn suspect(&self) -> Option<At> {
        self.suspect
    }
}
