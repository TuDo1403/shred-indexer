//! A mirror: the ring's frames applied to a [`Shard`], the code the in-process monitor runs, so a consumer
//! reads accounts, positions, margins and verdicts from its own memory. It starts from the ring's first frame
//! when that is still there, and otherwise joins: the full set the sealed side wrote ([`crate::full`]), then
//! the ring from the block index ([`crate::ring::Reader::entry_after`]).

use crate::{
    frame::Frame,
    full::{full_path, read_full},
    ring::{ReadError, Reader},
};
use risex_views::{At, Change, Shard, Update};
use std::{
    io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

/// How long [`Mirror::open`] waits for a full set and an entry it can join from, when it starts late: several
/// full-set intervals (the default is ten seconds).
const OPEN_PATIENCE: Duration = Duration::from_secs(60);
/// How often a join that waits looks again.
const JOIN_POLL: Duration = Duration::from_millis(50);

/// How a mirror began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    /// At the ring's first frame: it holds everything the writer published.
    FromStart,
    /// From the full set of the sealed state at `block`, then the ring from the first entry above it. The
    /// accounts the pending state touched after that block are the pending state's; the others are the sealed
    /// state's.
    Joined {
        /// The block of the full set.
        block: u64,
        /// For a mirror that rejoined after a lap ([`Mirror::rejoin`]): how many blocks lie between the last
        /// commit it applied and `block`, which it did not see. The ring has no commit counter (one would
        /// cost the pending thread a store per commit), so the gap is in blocks. `None` for a first join.
        missed_blocks: Option<u64>,
    },
}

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
    path: PathBuf,
    wake: bool,
    opened: Opened,
    /// The newest block a commit named.
    last_block: u64,
    scratch: Vec<u8>,
    changes: Vec<Change>,
    /// The users whose record frames were applied since the last commit, and the commit just applied.
    records: Vec<u32>,
    committed: bool,
}

/// Why one attempt to join did not make a mirror.
enum Attempt {
    /// Not yet: the next full set or the next entry may do. Carries what to say if the patience ends.
    Wait(ReadError),
    /// Never: waiting does not help.
    Fatal(ReadError),
}

impl Mirror {
    fn new(reader: Reader, shard: Shard, path: &Path, wake: bool, opened: Opened) -> Self {
        Self {
            reader,
            shard,
            path: path.to_path_buf(),
            wake,
            opened,
            last_block: 0,
            scratch: Vec::new(),
            changes: Vec::new(),
            records: Vec::new(),
            committed: false,
        }
    }

    /// Attaches to the ring at `path`: at its first frame when that is still there, and otherwise by joining
    /// ([`Mirror::join`]), waiting up to a minute for a full set and an entry to join from. `wake` is the
    /// shard's wake filter, which the in-process monitor uses too.
    pub fn open(path: &Path, wake: bool) -> Result<Self, ReadError> {
        Self::open_within(path, wake, OPEN_PATIENCE)
    }

    /// [`Mirror::open`], waiting `patience` (not a minute) for something to join from when it must join.
    pub fn open_within(path: &Path, wake: bool, patience: Duration) -> Result<Self, ReadError> {
        match Reader::open(path) {
            Ok(reader) => Ok(Self::new(
                reader,
                Shard::with_wake(wake),
                path,
                wake,
                Opened::FromStart,
            )),
            Err(ReadError::TooLate) => Self::join(path, wake, patience),
            Err(error) => Err(error),
        }
    }

    /// Joins from the newest full set of the ring's run: the full set is applied to a fresh shard, then the doubt
    /// recorded with the first block entry above the full set's block, then one commit (whose changes are not
    /// reported, as the monitor's own start's are not), and the mirror follows the ring from that entry. A mirror
    /// that joined during a doubt starts suspect.
    ///
    /// It never guesses. A full set of another run, one that is damaged or absent, no entry above its block
    /// yet, and an entry whose place in the ring is already overwritten all wait, looking again every 50 ms, for
    /// a newer file or entry; when `patience` has passed the error of the last look is returned
    /// ([`ReadError::OtherRun`], [`ReadError::Malformed`], [`ReadError::NoJoin`] for no file, no entry and an
    /// overwritten place). A ring
    /// that is not a ring is an error at once.
    pub fn join(path: &Path, wake: bool, patience: Duration) -> Result<Self, ReadError> {
        let deadline = Instant::now() + patience;
        loop {
            match Self::try_join(path, wake) {
                Ok(mirror) => return Ok(mirror),
                Err(Attempt::Wait(_)) if Instant::now() < deadline => thread::sleep(JOIN_POLL),
                Err(Attempt::Wait(error) | Attempt::Fatal(error)) => return Err(error),
            }
        }
    }

    fn try_join(path: &Path, wake: bool) -> Result<Self, Attempt> {
        let full = match read_full(&full_path(path)) {
            Ok(full) => full,
            Err(ReadError::Io(error)) if error.kind() != io::ErrorKind::NotFound => {
                return Err(Attempt::Fatal(ReadError::Io(error)));
            }
            // No file yet: the sealed side has not written one.
            Err(ReadError::Io(_)) => return Err(Attempt::Wait(ReadError::NoJoin)),
            Err(error) => return Err(Attempt::Wait(error)),
        };
        let index = Reader::attach(path).map_err(Attempt::Fatal)?;
        if full.run != index.run_id() {
            return Err(Attempt::Wait(ReadError::OtherRun));
        }
        let entry = match index.entry_after(full.block) {
            Ok(Some(entry)) => entry,
            Ok(None) | Err(ReadError::TooLate | ReadError::OtherRun) => {
                return Err(Attempt::Wait(ReadError::NoJoin));
            }
            Err(error) => return Err(Attempt::Fatal(error)),
        };
        let mut shard = Shard::with_wake(wake);
        let mut changes = Vec::new();
        for frame in full.frames {
            match frame {
                Frame::Update(update) => shard.apply(update, &mut changes),
                Frame::Commit { .. } => shard.apply(Update::Commit, &mut changes),
                Frame::Lost => return Err(Attempt::Fatal(ReadError::Malformed)),
            }
        }
        if let Some(at) = entry.doubt {
            shard.apply(Update::Suspect(at), &mut changes);
        }
        shard.apply(Update::Commit, &mut changes);
        let reader = match Reader::at(path, &entry) {
            Ok(reader) => reader,
            Err(ReadError::TooLate | ReadError::OtherRun) => {
                return Err(Attempt::Wait(ReadError::NoJoin));
            }
            Err(error) => return Err(Attempt::Fatal(error)),
        };
        let opened = Opened::Joined {
            block: full.block,
            missed_blocks: None,
        };
        let mut mirror = Self::new(reader, shard, path, wake, opened);
        mirror.last_block = full.block;
        Ok(mirror)
    }

    /// Replaces this mirror, which was lapped, with one joined from the ring now ([`Mirror::join`]). Its
    /// [`Opened::Joined::missed_blocks`] is the blocks between this mirror's last commit and the join. On an
    /// error this mirror is unchanged (and still lapped).
    pub fn rejoin(&mut self, patience: Duration) -> Result<(), ReadError> {
        let mut next = Self::join(&self.path, self.wake, patience)?;
        if let Opened::Joined { block, .. } = next.opened {
            next.opened = Opened::Joined {
                block,
                missed_blocks: Some(block.saturating_sub(self.last_block)),
            };
        }
        *self = next;
        Ok(())
    }

    /// How this mirror began.
    pub const fn opened(&self) -> &Opened {
        &self.opened
    }

    /// Applies the next frame, if there is one. An error is final for this reader: the mirror may be behind or
    /// missing an account. [`Mirror::rejoin`] makes it whole again from the ring now.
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
                self.last_block = self.last_block.max(at.block);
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
