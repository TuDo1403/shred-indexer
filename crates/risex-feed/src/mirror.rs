//! A mirror: the ring's frames applied to a [`Shard`], the code the in-process monitor runs, so a consumer
//! reads accounts, positions, margins and verdicts from its own memory.

use crate::{
    frame::Frame,
    ring::{ReadError, Reader},
};
use risex_views::{At, Change, Shard, Update};
use std::path::Path;

/// What one [`Mirror::step`] did.
#[derive(Debug)]
pub enum Step<'a> {
    /// The reader has caught up: nothing new in the ring.
    Idle,
    /// A frame was applied to the shard.
    Applied,
    /// A commit was applied: the end of the updates of one transaction. `changes` are the units whose verdict
    /// changed with it (until the next step), `wall_ns` is the writer's clock when it committed.
    Committed {
        /// The position of the transaction.
        at: At,
        /// The writer's wall clock, nanoseconds since the epoch.
        wall_ns: u64,
        /// What changed.
        changes: &'a [Change],
    },
}

/// A reader of the ring and the shard it feeds.
#[derive(Debug)]
pub struct Mirror {
    reader: Reader,
    shard: Shard,
    scratch: Vec<u8>,
    changes: Vec<Change>,
    /// The users whose record frames were applied since the last commit, and the commit just applied.
    records: Vec<u32>,
    committed: bool,
}

impl Mirror {
    /// Attaches to the ring at `path`, at its first frame (so before the writer's opening set is overwritten,
    /// see [`Reader::open`]). `wake` is the shard's wake filter, which the in-process monitor uses too.
    pub fn open(path: &Path, wake: bool) -> Result<Self, ReadError> {
        Ok(Self {
            reader: Reader::open(path)?,
            shard: Shard::with_wake(wake),
            scratch: Vec::new(),
            changes: Vec::new(),
            records: Vec::new(),
            committed: false,
        })
    }

    /// Applies the next frame, if there is one. An error is final: the mirror may be behind or missing an
    /// account, and is to be replaced (the next slice brings a way to join late).
    pub fn step(&mut self) -> Result<Step<'_>, ReadError> {
        self.changes.clear();
        if std::mem::take(&mut self.committed) {
            self.records.clear();
        }
        Ok(match self.reader.next(&mut self.scratch)? {
            None => Step::Idle,
            Some(Frame::Update(update)) => {
                if let Update::Record(record) = &update {
                    self.records.push(record.user);
                }
                self.shard.apply(update, &mut self.changes);
                Step::Applied
            }
            Some(Frame::Commit { at, wall_ns }) => {
                self.shard.apply(Update::Commit, &mut self.changes);
                self.committed = true;
                Step::Committed {
                    at,
                    wall_ns,
                    changes: &self.changes,
                }
            }
            // `Reader::next` turns a lost frame into an error.
            Some(Frame::Lost) => return Err(ReadError::Lost),
        })
    }

    /// After a [`Step::Committed`]: the users whose records the commit carried (until the next step), repeats
    /// included. A reader that wants the accounts a commit touched asks here.
    pub fn records(&self) -> &[u32] {
        &self.records
    }

    /// The shard the frames were applied to.
    pub const fn shard(&self) -> &Shard {
        &self.shard
    }

    /// The reader, for its run id.
    pub const fn reader(&self) -> &Reader {
        &self.reader
    }
}
