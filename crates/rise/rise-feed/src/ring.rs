//! A ring of frames in a file that one process writes and any number read.
//!
//! The file is a header of `HEADER_WORDS` words and `capacity` words of data, `capacity` a power of two. The
//! header's words: the magic `RISEFEED`, the format version (3), the capacity, the run id (random, new for each
//! run of a writer), and, on a line of its own so a reader's load does not share a cache line with the words
//! above, `written`: how many data words the writer has published since the run began; then, from word 16, the
//! block index. Word `n` of the run lives at data index `n % capacity`.
//!
//! # The block index
//!
//! `INDEX_ENTRIES` entries of three words, used round: the block (as `block + 1`, so that 0 is a slot never
//! written and `u64::MAX` is one being written), the ring position, and the doubt in force. The writer
//! records one when the pending state starts a block above the last it recorded ([`Writer::block_starts`]), so a
//! reader that knows the sealed state at `B` can start from the first entry above `B` ([`Reader::entry_after`],
//! [`Reader::at`]). The slot is overwritten as: store `u64::MAX` in the block word, fence (release), store the
//! position and the doubt, store the block word (release). A reader reads the block word, fence (acquire), the
//! other two, fence (acquire), the block word again, and takes the entry only if both reads are the same, not
//! `u64::MAX`: a block is never recorded twice in a slot, and an overwrite goes through `u64::MAX`, so the same
//! value twice means no overwrite began between the two reads (`tests/index_model.rs` shows that dropping the
//! second read finds a torn entry). A slot that is torn is read again; the scan gives up (and the reader waits)
//! rather than skip it, since it is the oldest entry, which a reader below it needs.
//!
//! # The rule
//!
//! A frame is always whole in the ring. When one does not fit between the writer's place and the end, the
//! writer stores one filler header there that says how many words to skip, and puts the frame at index 0:
//! the counter moves past both with one store.
//!
//! Let `M` be the words of the largest frame ([`MAX_FRAME`]) and `GUARD = 2 * M`. One push stores at most a
//! filler word and a frame, and the frame starts less than `M` words past the counter (it did not fit in the
//! words left, which are fewer than the frame's), so a push writes nothing further than `GUARD` words past the
//! counter as it was before the push, and the first word it overwrites is one the counter had passed by
//! `capacity` less that.
//!
//! - **Writer.** Fence (release), store the filler and the frame's words, store `written` (release).
//! - **Reader at position `p`.** Load `written` (acquire) as `w0`. Nothing new if `w0 == p`. If
//!   `w0 - p > capacity - GUARD`, the writer may already be on words the reader has not read: lapped. Else copy
//!   the header and then the frame's words (loads, relaxed), fence (acquire), load `written` as `w1`. If
//!   `w1 - p > capacity - GUARD`, a store of the writer may have landed in the copy: discard it, lapped. Else
//!   every store that landed in the copy was one of a frame already published, so the copy is whole.
//!
//! The second check is what a reader must not leave out: the writer does not wait, so the words a reader is
//! copying can be overwritten while it copies, and only a counter read after the copy says whether they were.
//! The fences are the ordinary ones of a sequence lock: a release store of the counter orders what came
//! before it, not the stores that come after it, so the writer's fence keeps the next push's stores behind
//! the counter store they follow, and the reader's fence keeps its copy ahead of the counter load that checks
//! it. `tests/ring_model.rs` checks the rule over every interleaving of word stores and loads (and shows
//! that dropping the second check, or `GUARD = M`, breaks it); `tests/ring.rs` runs it between threads.
//!
//! A reader never writes to the file and the writer never reads anything a reader did.

use crate::{
    frame::{self, FILLER, Frame, MAX_FRAME, Refused, decode},
    map::{Map, ReadOnly},
};
use rise_plugin::{At, Codec};
use std::{
    collections::hash_map::RandomState,
    fs::{self, File, OpenOptions},
    hash::{BuildHasher, Hasher},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{Ordering, fence},
    time::{SystemTime, UNIX_EPOCH},
};

const MAGIC: u64 = u64::from_le_bytes(*b"RISEFEED");
/// Of the header and of every plugin's records: a codec that changes what its bytes mean raises it (3: the risk
/// record's margin scale and its market row's trading halt), and `full.rs`'s with it.
const VERSION: u64 = 3;
const W_MAGIC: usize = 0;
const W_VERSION: usize = 1;
const W_CAPACITY: usize = 2;
const W_RUN: usize = 3;
/// On its own 64-byte line, the 128 bytes before the index being two of them.
const W_WRITTEN: usize = 8;
/// Where the block index begins.
const W_INDEX: usize = 16;
/// The entries of the block index: at a block a second, a little over seventeen minutes.
const INDEX_ENTRIES: usize = 1024;
/// The words of an entry: block, position, doubt.
const ENTRY_WORDS: usize = 3;
const HEADER_WORDS: usize = W_INDEX + INDEX_ENTRIES * ENTRY_WORDS;
/// An entry's block word while the entry is being written.
const BUSY: u64 = u64::MAX;
/// The doubt word of "no doubt".
const NO_DOUBT: u64 = u64::MAX;
/// How many times a scan of the index starts again when it meets an entry being written.
const SCAN_TRIES: usize = 8;

/// The words of the largest frame.
const M: u64 = (MAX_FRAME / 8) as u64;
/// The most words a push reaches past the counter.
const GUARD: u64 = 2 * M;
/// The smallest ring, in bytes.
const MIN_BYTES: u64 = 4 * MAX_FRAME as u64;

/// What [`Writer::push`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// The frame is in the ring.
    Written,
    /// The frame could not be a frame (a record its codec refused); a `Lost` frame was written in its place,
    /// which every reader stops at.
    TooLarge,
}

/// The one writer of a ring.
#[derive(Debug)]
pub struct Writer {
    pub(crate) path: PathBuf,
    map: Map,
    /// Words of data.
    capacity: u64,
    /// `written`, as this thread knows it: nobody else writes it.
    written: u64,
    run: u64,
    /// Whose ring this is: written in every frame's header.
    plugin: u8,
    /// One frame's bytes, built before they are stored.
    scratch: Box<[u8; MAX_FRAME]>,
    /// The entries of the block index written so far, and the last block among them.
    entries: usize,
    last_block: Option<u64>,
    /// What the sink counted of the frames it was handed (`tap.rs`).
    pub(crate) frames: u64,
    pub(crate) lost: u64,
}

impl Writer {
    /// Creates the ring of `plugin` at `path`, or begins a new run in the file that is there when it is a ring of
    /// the right size (readers attached to the old run then find another run id and stop). A ring of another size is retired
    /// (its run id is changed in the old file, so that readers attached to it stop with an error instead of waiting
    /// for frames that never come), removed and made again, because a file that shrinks under a mapping faults
    /// its readers. A file that is not a ring is never touched: the error says so. The capacity is `capacity_bytes`
    /// rounded up to a power of two, at least four of the largest frames. A new file is written whole with zeros
    /// (a file system that cannot hold it fails here, not as a bus error in the run). Nothing in an existing
    /// ring is read except its magic, to know it is one, and its run id, to choose another. A capacity above
    /// 2^63 bytes is `InvalidInput`.
    ///
    /// One writer per path: a second process creating the same ring corrupts it.
    pub fn create(path: &Path, capacity_bytes: u64, plugin: u8) -> io::Result<Self> {
        let capacity = capacity_bytes
            .max(MIN_BYTES)
            .checked_next_power_of_two()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the ring's capacity is too large",
                )
            })?
            / 8;
        let len = (HEADER_WORDS as u64 + capacity) * 8;
        let (old_run, reuse) = match fs::metadata(path) {
            Ok(meta) if meta.is_file() && meta.len() == 0 => (None, false),
            Ok(meta) if meta.is_file() => {
                if !is_ring(path)? {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "{} exists and is not a feed ring: not touched",
                            path.display()
                        ),
                    ));
                }
                if meta.len() == len {
                    (old_run(path), true)
                } else {
                    retire(path)?;
                    fs::remove_file(path)?;
                    (None, false)
                }
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is not a file", path.display()),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (None, false),
            Err(error) => return Err(error),
        };
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        if reuse {
            // The same size: a no-op, never a shrink.
            file.set_len(len)?;
        } else {
            let zeros = vec![0u8; 1 << 20];
            let mut left = len;
            while left > 0 {
                let n = left.min(zeros.len() as u64) as usize;
                file.write_all(&zeros[..n])?;
                left -= n as u64;
            }
        }
        let map = Map::read_write(&file, true)?;
        let run = new_run_id(old_run);
        let words = map.words();
        // A reader that attaches while this runs must see a header that is whole or the magic missing.
        words[W_MAGIC].store(0, Ordering::Relaxed);
        // The stores below may not be seen before the cleared magic is, on a CPU that reorders them.
        fence(Ordering::Release);
        // A file that is begun again keeps its old index words otherwise.
        for word in &words[W_INDEX..HEADER_WORDS] {
            word.store(0, Ordering::Relaxed);
        }
        words[W_VERSION].store(VERSION, Ordering::Relaxed);
        words[W_CAPACITY].store(capacity, Ordering::Relaxed);
        words[W_RUN].store(run, Ordering::Relaxed);
        words[W_WRITTEN].store(0, Ordering::Release);
        words[W_MAGIC].store(MAGIC, Ordering::Release);
        Ok(Self {
            path: path.to_path_buf(),
            map,
            capacity,
            written: 0,
            run,
            plugin,
            scratch: Box::new([0; MAX_FRAME]),
            entries: 0,
            last_block: None,
            frames: 0,
            lost: 0,
        })
    }

    /// Records that the pending state starts applying `block` at the ring's place now: a reader joining from the
    /// sealed state of a block below `block` can follow from here. `doubt` is the `At` of the open `Suspect`, if
    /// there is one. Ignored unless `block` is above the last one recorded (a replay after a rollback, a seal behind
    /// a newer block). Three relaxed stores and one release, no allocation.
    ///
    /// shortcut: a doubt's block above 2^32 does not fit its word, which no chain reaches for a century.
    pub fn block_starts(&mut self, block: u64, doubt: Option<At>) {
        if self.last_block.is_some_and(|last| block <= last) || block >= BUSY - 1 {
            return;
        }
        self.last_block = Some(block);
        let first = W_INDEX + self.entries % INDEX_ENTRIES * ENTRY_WORDS;
        let slot = &self.map.words()[first..first + ENTRY_WORDS];
        self.entries += 1;
        debug_assert!(doubt.is_none_or(|at| at.block <= u64::from(u32::MAX)));
        slot[0].store(BUSY, Ordering::Relaxed);
        fence(Ordering::Release);
        slot[1].store(self.written, Ordering::Relaxed);
        slot[2].store(
            doubt.map_or(NO_DOUBT, |at| at.block << 32 | u64::from(at.tx)),
            Ordering::Relaxed,
        );
        slot[0].store(block + 1, Ordering::Release);
    }

    /// This run's id.
    pub const fn run_id(&self) -> u64 {
        self.run
    }

    /// Whether the ring's pages were made writable when it was mapped (Linux 5.14 and later), so that the first
    /// lap takes no page fault. When it is not, the writer works as before and its first stores fault: a caller
    /// that cares says so once.
    pub const fn prefaulted(&self) -> bool {
        self.map.populated()
    }

    /// The data words published so far.
    pub const fn written_words(&self) -> u64 {
        self.written
    }

    /// Writes `frame`. Never blocks, never allocates, never reads a reader's doing.
    pub fn push<R: Codec>(&mut self, frame: &Frame<R>) -> Pushed {
        match frame::encode(frame, self.plugin, &mut self.scratch) {
            Ok(bytes) => self.store(bytes),
            Err(_) => self.lost(),
        }
    }

    /// Writes `record` as a frame, without taking it.
    pub fn push_record<R: Codec>(&mut self, record: &R) -> Pushed {
        match frame::encode_record(record, self.plugin, &mut self.scratch) {
            Ok(bytes) => self.store(bytes),
            Err(_) => self.lost(),
        }
    }

    /// Writes a commit frame.
    pub fn push_commit(&mut self, at: At, wall_ns: u64) -> Pushed {
        let bytes = frame::encode_commit(at, wall_ns, self.plugin, &mut self.scratch);
        self.store(bytes)
    }

    fn lost(&mut self) -> Pushed {
        let bytes = frame::encode_lost(self.plugin, &mut self.scratch);
        self.store(bytes);
        Pushed::TooLarge
    }

    /// Stores the first `bytes` of the scratch as the next frame and publishes it.
    fn store(&mut self, bytes: usize) -> Pushed {
        let words = (bytes / 8) as u64;
        let ring = self.map.words();
        let data = &ring[HEADER_WORDS..];
        let at = (self.written & (self.capacity - 1)) as usize;
        let room = self.capacity - at as u64;
        // Keeps these stores behind the store of the counter that published the push before.
        fence(Ordering::Release);
        let (start, advance) = if words > room {
            data[at].store(
                frame::header_word(room as u32, FILLER, 0),
                Ordering::Relaxed,
            );
            (0, room + words)
        } else {
            (at, words)
        };
        for (word, chunk) in data[start..]
            .iter()
            .zip(self.scratch[..bytes].chunks_exact(8))
        {
            let mut le = [0; 8];
            le.copy_from_slice(chunk);
            word.store(u64::from_le_bytes(le), Ordering::Relaxed);
        }
        self.written += advance;
        ring[W_WRITTEN].store(self.written, Ordering::Release);
        Pushed::Written
    }
}

/// Whether the file at `path` starts with the ring's magic.
fn is_ring(path: &Path) -> io::Result<bool> {
    let mut magic = [0u8; 8];
    let mut file = File::open(path)?;
    Ok(file.read_exact(&mut magic).is_ok() && u64::from_le_bytes(magic) == MAGIC)
}

/// Ends the run in an old ring file that is about to be replaced: a new run id, and a counter no reader's
/// position can equal, so that every reader attached to it (one idle included) gets `OtherRun`. The mapping is the
/// old file's own size, which no one changes.
fn retire(path: &Path) -> io::Result<()> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let map = Map::read_write(&file, false)?;
    let words = map.words();
    if words.len() > W_WRITTEN {
        let old = words[W_RUN].load(Ordering::Relaxed);
        words[W_RUN].store(new_run_id(Some(old)), Ordering::Relaxed);
        words[W_WRITTEN].store(u64::MAX, Ordering::Release);
    }
    Ok(())
}

/// The run id of a ring file that is there, to not reuse it.
fn old_run(path: &Path) -> Option<u64> {
    ReadOnly::open(&File::open(path).ok()?).ok()?.load(W_RUN)
}

/// A random, non-zero run id that is not `old`.
fn new_run_id(old: Option<u64>) -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos()),
    );
    hasher.write_u32(std::process::id());
    let id = hasher.finish().max(1);
    if Some(id) == old {
        id.wrapping_add(1).max(1)
    } else {
        id
    }
}

/// Why a reader stopped. No path resumes: a reader that gets any of these is to be replaced.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The writer got more than a ring's room ahead of the reader.
    #[error("lapped: the reader was at word {at}, the writer at {written}")]
    Lapped {
        /// Where the reader was.
        at: u64,
        /// The writer's counter when it noticed.
        written: u64,
    },
    /// The opening frames are already overwritten: the reader started too late to have them.
    #[error("too late: the ring's opening frames are overwritten")]
    TooLate,
    /// The file belongs to another run of the writer.
    #[error("the ring is another run's")]
    OtherRun,
    /// The file is not a ring of this format and version, or holds the frames of another plugin.
    #[error("not a ring of this format and version, or of another plugin")]
    Unsupported,
    /// What is in the file contradicts the format.
    #[error("the ring holds something that is not a frame")]
    Malformed,
    /// No full set and block entry the reader could join from were usable within the time it had.
    #[error("nothing to join from: no usable full set with a block entry above it")]
    NoJoin,
    /// The writer lost a frame: a mirror that went on would be missing an account.
    #[error("the writer lost a frame")]
    Lost,
    /// The file could not be opened or mapped.
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<Refused> for ReadError {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Malformed => Self::Malformed,
            Refused::Plugin => Self::Unsupported,
        }
    }
}

/// Where the pending state started a block, as the writer recorded it ([`Writer::block_starts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// The run of the ring the entry is of: a position means nothing in another.
    pub run: u64,
    /// The block the pending state started.
    pub block: u64,
    /// The ring position of the first frame the pending state wrote for the block or after.
    pub position: u64,
    /// The `At` of the open `Suspect` then, if any.
    pub doubt: Option<At>,
}

/// A reader of a ring. It maps the file read-only and keeps its place in its own memory.
#[derive(Debug)]
pub struct Reader {
    map: ReadOnly,
    capacity: u64,
    run: u64,
    /// The plugin whose frames it reads.
    plugin: u8,
    /// The next word to read, counted from the start of the run.
    position: u64,
}

impl Reader {
    /// Attaches at the first frame of the run that is in the file, to read the frames of `plugin`.
    /// [`ReadError::TooLate`] when the opening frames may be overwritten already.
    pub fn open(path: &Path, plugin: u8) -> Result<Self, ReadError> {
        let (reader, written) = Self::map_header(path, plugin)?;
        if written > reader.capacity - GUARD {
            return Err(ReadError::TooLate);
        }
        Ok(reader)
    }

    /// Attaches at the writer's place now, whatever it is: for a reader that joins ([`Reader::entry_after`],
    /// [`Reader::at`]) and cannot have the opening frames. It reads what is written from here on.
    pub fn attach(path: &Path, plugin: u8) -> Result<Self, ReadError> {
        let (mut reader, written) = Self::map_header(path, plugin)?;
        reader.position = written;
        Ok(reader)
    }

    /// Attaches at the frame boundary an index entry names. [`ReadError::OtherRun`] when the entry is of another
    /// run than the file's, [`ReadError::TooLate`] when the writer is already past the room a reader may be
    /// behind by.
    pub fn at(path: &Path, plugin: u8, entry: &Entry) -> Result<Self, ReadError> {
        let (mut reader, written) = Self::map_header(path, plugin)?;
        if reader.run != entry.run {
            return Err(ReadError::OtherRun);
        }
        // Counters only grow within a run, and an entry is recorded at or behind the counter.
        if written < entry.position {
            return Err(ReadError::Malformed);
        }
        reader.position = entry.position;
        if reader.lapped(written) {
            return Err(ReadError::TooLate);
        }
        Ok(reader)
    }

    /// The first recorded entry whose block is above `after`: where a reader that holds the sealed state of block
    /// `after` follows from. `None` when there is none yet or one is being written (wait and ask again);
    /// [`ReadError::TooLate`] when the index may have lost entries above `after` (it has wrapped and holds no entry
    /// at or below `after`, which would show that nothing above it was lost), so that the first it holds could
    /// skip what a block between did. Never an entry that was read while the writer overwrote it.
    pub fn entry_after(&self, after: u64) -> Result<Option<Entry>, ReadError> {
        for _ in 0..SCAN_TRIES {
            if let Some(found) = self.scan(after) {
                return found;
            }
        }
        Ok(None)
    }

    /// One pass over the index; `None` when a slot was being written and the pass is to be made again.
    fn scan(&self, after: u64) -> Option<Result<Option<Entry>, ReadError>> {
        let word = |index: usize| self.map.load(index).unwrap_or(0);
        let mut best: Option<Entry> = None;
        // An entry at or below `after` that is still there, or a slot never written: nothing above `after` was
        // overwritten.
        let mut covered = false;
        for slot in 0..INDEX_ENTRIES {
            let first = W_INDEX + slot * ENTRY_WORDS;
            let tag = word(first);
            fence(Ordering::Acquire);
            let position = word(first + 1);
            let doubt = word(first + 2);
            fence(Ordering::Acquire);
            if tag != word(first) || tag == BUSY {
                return None;
            }
            if tag == 0 {
                covered = true;
                continue;
            }
            let block = tag - 1;
            if block <= after {
                covered = true;
            } else if best.is_none_or(|best| block < best.block) {
                best = Some(Entry {
                    run: self.run,
                    block,
                    position,
                    doubt: (doubt != NO_DOUBT).then_some(At {
                        block: doubt >> 32,
                        tx: doubt as u32,
                    }),
                });
            }
        }
        if word(W_RUN) != self.run {
            return Some(Err(ReadError::OtherRun));
        }
        Some(match best {
            Some(entry) if covered => Ok(Some(entry)),
            Some(_) => Err(ReadError::TooLate),
            None => Ok(None),
        })
    }

    /// Maps the file and checks its header; a reader at the first word, and the counter it saw.
    fn map_header(path: &Path, plugin: u8) -> Result<(Self, u64), ReadError> {
        let map = ReadOnly::open(&File::open(path)?).map_err(|error| match error.kind() {
            io::ErrorKind::InvalidData => ReadError::Malformed,
            _ => ReadError::Io(error),
        })?;
        let word = |index: usize| map.load(index).unwrap_or(0);
        let magic = word(W_MAGIC);
        // An acquire load of the magic, as a relaxed load and a fence: the mapping is read-only.
        fence(Ordering::Acquire);
        // Before the length: a file that is not a ring, or one of another version (whose header is another
        // size), is said to be that, not damaged.
        if magic != MAGIC || word(W_VERSION) != VERSION {
            return Err(ReadError::Unsupported);
        }
        // The file is at least one word and a whole number of words long; a header needs more.
        if map.len() < HEADER_WORDS {
            return Err(ReadError::Malformed);
        }
        let capacity = word(W_CAPACITY);
        if !capacity.is_power_of_two()
            || capacity < 4 * M
            || (map.len() - HEADER_WORDS) as u64 != capacity
        {
            return Err(ReadError::Malformed);
        }
        let run = word(W_RUN);
        let written = word(W_WRITTEN);
        fence(Ordering::Acquire);
        Ok((
            Self {
                map,
                capacity,
                run,
                plugin,
                position: 0,
            },
            written,
        ))
    }

    /// The run this reader attached to.
    pub const fn run_id(&self) -> u64 {
        self.run
    }

    /// The next word to read, counted from the start of the run: the boundary of the frame the reader is at.
    pub const fn position(&self) -> u64 {
        self.position
    }

    /// The next frame, or `None` when the reader has caught up. `scratch` is where the frame's bytes are
    /// copied; keep it between calls so that it does not allocate once it is big enough.
    pub fn next<R: Codec>(&mut self, scratch: &mut Vec<u8>) -> Result<Option<Frame<R>>, ReadError> {
        // Every word the reader loads is relaxed (the mapping is read-only): the acquire of the counter is a
        // fence after its load, and the one before the second load is the one of the rule.
        let word = |index: usize| self.map.load(index).unwrap_or(0);
        let written = word(W_WRITTEN);
        fence(Ordering::Acquire);
        if written == self.position {
            return Ok(None);
        }
        if word(W_RUN) != self.run {
            return Err(ReadError::OtherRun);
        }
        // Counters only grow within a run.
        if written < self.position {
            return Err(ReadError::Malformed);
        }
        if self.lapped(written) {
            return Err(self.lapped_error(written));
        }
        loop {
            let at = (self.position & (self.capacity - 1)) as usize;
            let (len, kind, _) = frame::split_header(word(HEADER_WORDS + at));
            let len_words = u64::from(len);
            // What a torn header can say: it is only trusted after the second check below.
            let sane = (1..=M).contains(&len_words)
                && at as u64 + len_words <= self.capacity
                && self.position + len_words <= written;
            scratch.clear();
            if sane && kind != FILLER {
                scratch.resize(len as usize * 8, 0);
                for (chunk, index) in scratch.chunks_exact_mut(8).zip(at..) {
                    chunk.copy_from_slice(&word(HEADER_WORDS + index).to_le_bytes());
                }
            }
            // The copy is read before this load of the counter, whatever the machine reorders.
            fence(Ordering::Acquire);
            let after = word(W_WRITTEN);
            if word(W_RUN) != self.run || after < self.position {
                return Err(ReadError::OtherRun);
            }
            if self.lapped(after) {
                return Err(self.lapped_error(after));
            }
            if !sane {
                return Err(ReadError::Malformed);
            }
            if kind == FILLER {
                self.position += len_words;
                continue;
            }
            return match decode(scratch, self.plugin)? {
                Frame::Lost => Err(ReadError::Lost),
                frame => {
                    self.position += len_words;
                    Ok(Some(frame))
                }
            };
        }
    }

    /// Whether the writer, at counter `written`, may have reached the words from the reader's place on.
    const fn lapped(&self, written: u64) -> bool {
        written - self.position > self.capacity - GUARD
    }

    const fn lapped_error(&self, written: u64) -> ReadError {
        ReadError::Lapped {
            at: self.position,
            written,
        }
    }
}
