//! A mirror: the ring's frames handed to a [`Worker`], the code the in-process host runs, so a consumer reads
//! what the worker holds from its own memory. It starts from the ring's first frame when that is still there,
//! and otherwise joins: the full set the sealed side wrote ([`crate::full`]), then the ring from the block index
//! ([`crate::ring::Reader::entry_after`]).

use std::{
    fmt, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use rise_plugin::{At, Codec, Effects, Frame as Handed, Worker};

use crate::{
    frame::Frame,
    full::{full_path, read_full},
    ring::{ReadError, Reader},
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
pub enum Step<'a, O> {
    /// The reader has caught up: nothing new in the ring.
    Idle,
    /// A frame was handed to the worker.
    Applied,
    /// A commit was handed to the worker: the end of the records of one transaction. `out` is what the worker
    /// raised with it (until the next step), `wall_ns` is the writer's clock when it committed.
    Committed {
        /// The position of the transaction.
        at: At,
        /// The writer's wall clock, nanoseconds since the epoch.
        wall_ns: u64,
        /// The rows the worker raised.
        out: &'a [O],
    },
}

/// The state of a mirror: what it has read of its ring, and the one thing that ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// Opened or joined, and no frame read since.
    Attached,
    /// Reading frames.
    Following,
    /// The writer got ahead of the reader: every step is this error, until a rejoin.
    Lapped {
        /// Where the reader was.
        at: u64,
        /// The writer's counter when it noticed.
        written: u64,
    },
}

/// What happens to a [`Reading`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A frame was read.
    Frame,
    /// The reader was lapped.
    Lapped {
        /// Where the reader was.
        at: u64,
        /// The writer's counter when it noticed.
        written: u64,
    },
    /// A rejoin made a mirror.
    Rejoined,
}

impl Reading {
    /// The reading after `event`: the one place a mirror's state changes. A rejoin that failed is no event: the
    /// mirror is as it was.
    #[must_use]
    pub const fn on(self, event: Event) -> Self {
        match (event, self) {
            (Event::Lapped { at, written }, _) => Self::Lapped { at, written },
            (Event::Rejoined, _) => Self::Attached,
            (Event::Frame, Self::Attached | Self::Following) => Self::Following,
            (Event::Frame, lapped @ Self::Lapped { .. }) => lapped,
        }
    }
}

/// A reader of the ring and the worker it feeds.
pub struct Mirror<W: Worker> {
    reader: Reader,
    worker: W,
    /// Makes the empty worker a join starts from.
    make: Box<dyn Fn() -> W + Send>,
    plugin: u8,
    path: PathBuf,
    opened: Opened,
    reading: Reading,
    /// The newest block a commit named.
    last_block: u64,
    scratch: Vec<u8>,
    /// What the worker raised since the last step.
    fx: Effects<W::Output>,
}

impl<W: Worker> fmt::Debug for Mirror<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mirror")
            .field("path", &self.path)
            .field("plugin", &self.plugin)
            .field("opened", &self.opened)
            .field("reading", &self.reading)
            .field("last_block", &self.last_block)
            .finish_non_exhaustive()
    }
}

/// Why one attempt to join did not make a mirror.
enum Attempt {
    /// Not yet: the next full set or the next entry may do. Carries what to say if the patience ends.
    Wait(ReadError),
    /// Never: waiting does not help.
    Fatal(ReadError),
}

/// What a join made: the reader, the worker that holds the full set, and the full set's block.
struct Joined<W> {
    reader: Reader,
    worker: W,
    block: u64,
}

/// Hands one frame of the ring to the worker; a lost marker is an error.
fn hand<W: Worker>(
    worker: &mut W,
    fx: &mut Effects<W::Output>,
    frame: Frame<W::Record>,
) -> Result<(), ReadError> {
    worker.on(
        match frame {
            Frame::Record(record) => Handed::Record(record),
            Frame::Suspect(at) => Handed::Suspect(at),
            Frame::Settled => Handed::Settled,
            Frame::Reset => Handed::Reset,
            Frame::Commit { at, .. } => Handed::Commit(at),
            Frame::Lost => return Err(ReadError::Lost),
        },
        fx,
    );
    Ok(())
}

impl<W: Worker> Mirror<W>
where
    W::Record: Codec,
{
    /// Attaches to the ring of `plugin` at `path`: at its first frame when that is still there, and otherwise
    /// by joining ([`Mirror::join`]), waiting up to a minute for a full set and an entry to join from. `make`
    /// makes the empty worker that the frames are handed to.
    pub fn open(
        path: &Path,
        plugin: u8,
        make: impl Fn() -> W + Send + 'static,
    ) -> Result<Self, ReadError> {
        Self::open_within(path, plugin, OPEN_PATIENCE, make)
    }

    /// [`Mirror::open`], waiting `patience` (not a minute) for something to join from when it must join.
    pub fn open_within(
        path: &Path,
        plugin: u8,
        patience: Duration,
        make: impl Fn() -> W + Send + 'static,
    ) -> Result<Self, ReadError> {
        match Reader::open(path, plugin) {
            Ok(reader) => {
                let worker = make();
                Ok(Self::new(
                    reader,
                    worker,
                    Box::new(make),
                    path,
                    plugin,
                    Opened::FromStart,
                    0,
                ))
            }
            Err(ReadError::TooLate) => Self::join(path, plugin, patience, make),
            Err(error) => Err(error),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        reader: Reader,
        worker: W,
        make: Box<dyn Fn() -> W + Send>,
        path: &Path,
        plugin: u8,
        opened: Opened,
        last_block: u64,
    ) -> Self {
        Self {
            reader,
            worker,
            make,
            plugin,
            path: path.to_path_buf(),
            opened,
            reading: Reading::Attached,
            last_block,
            scratch: Vec::new(),
            fx: Effects::default(),
        }
    }

    /// Joins from the newest full set of the ring's run: the full set is handed to a fresh worker, then the
    /// doubt recorded with the first block entry above the full set's block, then one commit (whose rows are not
    /// reported, as the host's own start's are not), and the mirror follows the ring from that entry. A mirror
    /// that joined during a doubt starts suspect.
    ///
    /// It never guesses. A full set of another run, one that is damaged or absent, no entry above its block
    /// yet, and an entry whose place in the ring is already overwritten all wait, looking again every 50 ms, for
    /// a newer file or entry; when `patience` has passed the error of the last look is returned
    /// ([`ReadError::OtherRun`], [`ReadError::Malformed`], [`ReadError::NoJoin`] for no file, no entry and an
    /// overwritten place). A ring that is not a ring is an error at once.
    pub fn join(
        path: &Path,
        plugin: u8,
        patience: Duration,
        make: impl Fn() -> W + Send + 'static,
    ) -> Result<Self, ReadError> {
        let Joined {
            reader,
            worker,
            block,
        } = Self::joined(path, plugin, patience, &make)?;
        let opened = Opened::Joined {
            block,
            missed_blocks: None,
        };
        Ok(Self::new(
            reader,
            worker,
            Box::new(make),
            path,
            plugin,
            opened,
            block,
        ))
    }

    fn joined(
        path: &Path,
        plugin: u8,
        patience: Duration,
        make: &dyn Fn() -> W,
    ) -> Result<Joined<W>, ReadError> {
        let deadline = Instant::now() + patience;
        loop {
            match Self::try_join(path, plugin, make) {
                Ok(joined) => return Ok(joined),
                Err(Attempt::Wait(_)) if Instant::now() < deadline => thread::sleep(JOIN_POLL),
                Err(Attempt::Wait(error) | Attempt::Fatal(error)) => return Err(error),
            }
        }
    }

    fn try_join(path: &Path, plugin: u8, make: &dyn Fn() -> W) -> Result<Joined<W>, Attempt> {
        let full = match read_full::<W::Record>(&full_path(path), plugin) {
            Ok(full) => full,
            Err(ReadError::Io(error)) if error.kind() != io::ErrorKind::NotFound => {
                return Err(Attempt::Fatal(ReadError::Io(error)));
            }
            // No file yet: the sealed side has not written one.
            Err(ReadError::Io(_)) => return Err(Attempt::Wait(ReadError::NoJoin)),
            Err(error) => return Err(Attempt::Wait(error)),
        };
        let index = Reader::attach(path, plugin).map_err(Attempt::Fatal)?;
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
        let mut worker = make();
        let mut fx = Effects::default();
        // A full set that holds a lost marker is damaged: there is no such frame in one that was written.
        for frame in full.frames {
            hand(&mut worker, &mut fx, frame).map_err(|_| Attempt::Fatal(ReadError::Malformed))?;
        }
        let at = At {
            block: full.block,
            tx: 0,
        };
        if let Some(doubt) = entry.doubt {
            worker.on(Handed::Suspect(doubt), &mut fx);
        }
        worker.on(Handed::Commit(at), &mut fx);
        let reader = match Reader::at(path, plugin, &entry) {
            Ok(reader) => reader,
            Err(ReadError::TooLate | ReadError::OtherRun) => {
                return Err(Attempt::Wait(ReadError::NoJoin));
            }
            Err(error) => return Err(Attempt::Fatal(error)),
        };
        Ok(Joined {
            reader,
            worker,
            block: full.block,
        })
    }

    /// Replaces this mirror, which was lapped, with one joined from the ring now ([`Mirror::join`]). Its
    /// [`Opened::Joined::missed_blocks`] is the blocks between this mirror's last commit and the join. On an
    /// error this mirror is unchanged, in the state it was in.
    pub fn rejoin(&mut self, patience: Duration) -> Result<(), ReadError> {
        let Joined {
            reader,
            worker,
            block,
        } = Self::joined(&self.path, self.plugin, patience, &*self.make)?;
        self.reader = reader;
        self.worker = worker;
        self.opened = Opened::Joined {
            block,
            missed_blocks: Some(block.saturating_sub(self.last_block)),
        };
        self.last_block = block;
        self.reading = self.reading.on(Event::Rejoined);
        self.fx.out.clear();
        Ok(())
    }

    /// How this mirror began.
    pub const fn opened(&self) -> &Opened {
        &self.opened
    }

    /// Where this mirror stands with its ring.
    pub const fn reading(&self) -> Reading {
        self.reading
    }

    /// Hands the next frame to the worker, if there is one. An error is final for this reader: the mirror may be
    /// behind or missing an account. [`Mirror::rejoin`] makes it whole again from the ring now.
    pub fn step(&mut self) -> Result<Step<'_, W::Output>, ReadError> {
        self.step_seen(|_| {})
    }

    /// [`Mirror::step`], showing `seen` each record just before the worker gets it: a reader that wants the keys a
    /// commit touched collects them here.
    pub fn step_seen(
        &mut self,
        seen: impl FnOnce(&W::Record),
    ) -> Result<Step<'_, W::Output>, ReadError> {
        if let Reading::Lapped { at, written } = self.reading {
            return Err(ReadError::Lapped { at, written });
        }
        self.fx.out.clear();
        let frame = match self.reader.next::<W::Record>(&mut self.scratch) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(Step::Idle),
            Err(error) => {
                if let ReadError::Lapped { at, written } = error {
                    self.reading = self.reading.on(Event::Lapped { at, written });
                }
                return Err(error);
            }
        };
        // A worker that was just made has nothing to forget: an opening `Reset` is not handed to it, and what its
        // first commit finds is reported as changes, as a shard fed the same updates reports them.
        let fresh = self.reading == Reading::Attached && self.opened == Opened::FromStart;
        self.reading = self.reading.on(Event::Frame);
        let commit = match &frame {
            Frame::Commit { at, wall_ns } => Some((*at, *wall_ns)),
            Frame::Record(record) => {
                seen(record);
                None
            }
            _ => None,
        };
        if !(fresh && matches!(frame, Frame::Reset)) {
            hand(&mut self.worker, &mut self.fx, frame)?;
        }
        Ok(match commit {
            None => Step::Applied,
            Some((at, wall_ns)) => {
                self.last_block = self.last_block.max(at.block);
                Step::Committed {
                    at,
                    wall_ns,
                    out: &self.fx.out,
                }
            }
        })
    }

    /// The worker the frames are handed to.
    pub const fn worker(&self) -> &W {
        &self.worker
    }

    /// The reader, for its run id.
    pub const fn reader(&self) -> &Reader {
        &self.reader
    }
}
