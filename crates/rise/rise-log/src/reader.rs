//! Reading a log directory: which blocks it holds, and the blocks themselves.

use std::{
    collections::HashMap,
    fs::{self, File},
    os::unix::fs::{DirEntryExt, FileExt},
    path::{Path, PathBuf},
};

use alloy::primitives::{Address, keccak256};

use crate::{
    LogError, damaged,
    open::{FRAME, Frame, frame_at, whole_record_after},
    record::{LoggedBlock, Src, decode_one, skip_one},
    segment::{
        HEAD_MAX, Meta, OPEN_MAGIC, parse_sealed_name, read_head, read_sealed, right_name,
        sealed_name,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Sealed,
    Open,
}

/// A sealed file's name as a range: its first and last block.
type Named = (u64, u64);

/// The sealed segments a lenient listing left out: the range each name claims, and its path.
type Skipped = Vec<(Named, PathBuf)>;

/// A file of `segments/` that reads as a range but is not named for it, and the name it should have.
type Misnamed = (PathBuf, String);

/// The sealed files of a directory as [`sealed_entries`] lists them: each name's range with its inode, and the
/// misnamed files.
type Entries = (Vec<(Named, u64)>, Vec<Misnamed>);

/// One segment as listed: the range it holds and where.
#[derive(Debug, Clone)]
struct Seg {
    first: u64,
    last: u64,
    path: PathBuf,
    kind: Kind,
    /// The contracts label of the segment's header.
    contracts: String,
    /// The inode of a sealed file when it was listed; 0 for the open file.
    ino: u64,
}

/// The segments of a log directory. Readers never write: the open segment is read up to its last whole
/// record and is not repaired.
#[derive(Debug)]
pub struct Reader {
    dir: PathBuf,
    segs: Vec<Seg>,
    misnamed: Vec<Misnamed>,
}

/// Inclusive ranges of `segs`, merged where they touch, ascending.
fn merged<'a>(segs: impl Iterator<Item = &'a Seg>) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for s in segs {
        match out.last_mut() {
            Some((_, end)) if s.first <= end.saturating_add(1) => *end = (*end).max(s.last),
            _ => out.push((s.first, s.last)),
        }
    }
    out
}

/// The inclusive `(first, last)` of every sealed segment of `dir`, ascending, as [`Reader::sealed`] lists them,
/// from the file names alone: no file is opened, so it is cheap enough to call often, unlike [`Reader::open`],
/// which reads every segment's head and the open file. A name the writer does not give a range (`007-010.rxl`
/// for 7-10) is not a sealed segment.
/// A log without a `segments` directory has none.
pub fn sealed_names(dir: &Path) -> Result<Vec<(u64, u64)>, LogError> {
    Ok(sealed_entries(dir)?
        .0
        .into_iter()
        .map(|(named, _)| named)
        .collect())
}

/// [`sealed_names`] with each file's inode, which the directory entry carries: a name rewritten by a rename
/// has another one, so a reader can tell a replaced file from the one it listed, at no syscall. Beside them,
/// the files that read as a range but are not named for it, by path.
fn sealed_entries(dir: &Path) -> Result<Entries, LogError> {
    let entries = match fs::read_dir(dir.join(crate::SEGMENTS_DIR)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e.into()),
    };
    let (mut names, mut misnamed) = (Vec::new(), Vec::new());
    for entry in entries {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if let Some(named) = parse_sealed_name(name) {
            names.push((named, entry.ino()));
        } else if let Some(right) = right_name(name) {
            misnamed.push((entry.path(), right));
        }
    }
    names.sort_unstable();
    misnamed.sort_unstable();
    Ok((names, misnamed))
}

/// The shortest header: the magic, format, chain, an empty label and no tracked contract.
const MIN_HEADER: usize = 4 + 2 + 8 + 1 + 2;

/// Whether the frame at `at..end` of `file` has its check.
fn whole(file: &File, at: u64, end: u64) -> Result<bool, LogError> {
    let mut record = vec![0; (end - at) as usize];
    file.read_exact_at(&mut record, at)?;
    Ok(keccak256(&record[FRAME..])[..4] == record[4..FRAME])
}

/// The header of the open file `file` of `size` bytes and where its first frame starts. `None` when the file is
/// cut short inside its header, which is a file the writer has created and not written to.
fn open_head(file: &File, size: u64) -> Result<Option<(Meta, u64)>, LogError> {
    let mut head = vec![0; usize::try_from(size.min(HEAD_MAX)).unwrap_or(0)];
    file.read_exact_at(&mut head, 0)?;
    if head.len() < MIN_HEADER && OPEN_MAGIC.starts_with(&head[..head.len().min(4)]) {
        return Ok(None);
    }
    let mut src = Src::new(&head);
    let meta = Meta::parse(OPEN_MAGIC, &mut src)?;
    Ok(Some((meta, (head.len() - src.remaining()) as u64)))
}

/// The header and the first and last block of the open file at `path`, from its frames: it reads each record's
/// length and number, not the record, and checks only the last record, which is the only one a crash can have
/// torn. (Listing is done on every refresh of a server and the file is up to 150 MB; [`Blocks`] hashes the
/// records it reads.) `None` when the file is missing, or empty or cut short inside its header, which is a
/// file the writer has created and not written to, or holds no whole record. A record in the middle that is not
/// whole, with a whole one after it, is an error, as it is for the writer; one whose check fails is an error
/// when its block is read.
fn list_open(path: &Path) -> Result<Option<(Meta, u64, u64)>, LogError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let size = file.metadata()?.len();
    let Some((meta, mut pos)) = open_head(&file, size)? else {
        return Ok(None);
    };
    // The first and last record's number, the one before the last, and where the last starts.
    let (mut first, mut last, mut before, mut last_at) = (None, None, None, 0);
    while let Some(Frame { end, number, .. }) = frame_at(&file, size, pos)? {
        let broken = match last {
            _ if number == u64::MAX => Some("a record is block u64::MAX".to_string()),
            Some(last) if number != last + 1 => {
                Some(format!("block {number} follows block {last}"))
            }
            _ => None,
        };
        if let Some(why) = broken {
            // A whole record out of sequence is damage. One that is not whole ends the walk, like a record
            // that does not fit: the tail check below says whether it is a torn tail or damage.
            if whole(&file, pos, end)? {
                return Err(damaged(why));
            }
            break;
        }
        first.get_or_insert(number);
        (before, last, last_at) = (last, Some(number), pos);
        pos = end;
    }
    // The last record is the only one a crash can have torn: its check, or the record is not there.
    if last.is_some() && !whole(&file, last_at, pos)? {
        (last, pos) = (before, last_at);
    }
    // What is left from `pos` is a torn tail only if no whole record follows its start, as the writer's
    // `scan` decides it (`whole_record_after`): else the file is damaged in the middle, and listing the
    // blocks before it would hide the rest. A torn tail is at most one record, so the read is small.
    if pos < size {
        let mut tail = vec![0; (size - pos) as usize];
        file.read_exact_at(&mut tail, pos)?;
        if let Some(after) = whole_record_after(&tail, 0) {
            return Err(damaged(format!(
                "the record at byte {pos} is not whole, and a whole one starts at byte {}",
                pos + after as u64
            )));
        }
    }
    Ok(first.zip(last).map(|(first, last)| (meta, first, last)))
}

/// The sealed segment at `path`, named for the range `named`, from its head.
fn sealed_head(path: &Path, named: (u64, u64), ino: u64) -> Result<Seg, LogError> {
    let head = read_head(path)?;
    if (head.first, head.last) != named {
        return Err(LogError::Damaged {
            path: path.to_path_buf(),
            why: format!(
                "holds blocks {}-{}, named for {}-{}",
                head.first, head.last, named.0, named.1
            ),
        });
    }
    Ok(Seg {
        first: head.first,
        last: head.last,
        path: path.to_path_buf(),
        kind: Kind::Sealed,
        contracts: head.meta.contracts,
        ino,
    })
}

impl Reader {
    /// Lists the segments of `dir`. A sealed segment whose head is damaged, or does not match its file name, is
    /// an error naming the file.
    pub fn open(dir: &Path) -> Result<Self, LogError> {
        Self::list(dir, &[], false).map(|(reader, _)| reader)
    }

    /// [`Self::open`], except that a sealed segment with a damaged head or a head that names another range is left
    /// out of the listing and returned beside it, the range its name claims with its path, for a backfill that
    /// fills the gap it leaves. A name that [`sealed_name`](crate::sealed_name) does not give is not a segment:
    /// neither listed nor returned here (see [`Self::misnamed`]). The open file and the disk are as strict as in `open`. Only the backfill should use it: any other
    /// reader would treat the hole as a gap in the chain instead of damage.
    pub fn open_lenient(dir: &Path) -> Result<(Self, Skipped), LogError> {
        Self::list(dir, &[], true)
    }

    /// The listing of the same directory now. A sealed file is never modified in place, only replaced by
    /// a rename (which gives it a new inode, and the new head, label included, is read), so the heads of the
    /// files this reader already lists are reused and only new or replaced ones are read: a refresh of 19,000 segments opens none of them. The open file is read again.
    pub fn refresh(&self) -> Result<Self, LogError> {
        Self::list(&self.dir, &self.segs, false).map(|(reader, _)| reader)
    }

    fn list(dir: &Path, known: &[Seg], lenient: bool) -> Result<(Self, Skipped), LogError> {
        let known: HashMap<_, _> = known
            .iter()
            .filter(|s| s.kind == Kind::Sealed)
            .map(|s| ((s.first, s.last), s))
            .collect();
        let (mut segs, mut skipped) = (Vec::new(), Vec::new());
        let (entries, misnamed) = sealed_entries(dir)?;
        for (named, ino) in entries {
            if let Some(seg) = known.get(&named).filter(|s| s.ino == ino) {
                segs.push((*seg).clone());
                continue;
            }
            let path = dir
                .join(crate::SEGMENTS_DIR)
                .join(sealed_name(named.0, named.1));
            match sealed_head(&path, named, ino) {
                Ok(seg) => segs.push(seg),
                Err(LogError::Damaged { .. }) if lenient => {
                    skipped.push((named, path));
                }
                Err(e) => return Err(e),
            }
        }
        let open = dir.join(crate::OPEN_FILE);
        if let Some((meta, first, last)) = list_open(&open).map_err(|e| e.at(&open))? {
            segs.push(Seg {
                first,
                last,
                path: open,
                kind: Kind::Open,
                contracts: meta.contracts,
                ino: 0,
            });
        }
        segs.sort_by_key(|s| (s.first, s.last));
        let dir = dir.to_path_buf();
        Ok((
            Self {
                dir,
                segs,
                misnamed,
            },
            skipped,
        ))
    }

    /// The files of `segments/` that read as a range (`007-010.rxl`) but are not named for it, each with the name
    /// it should have, by path. They are not segments: no listing holds them, and their blocks are missing from
    /// the log. For the caller that opens the log to say so once; a name that is not a range (`notes.txt`) is not
    /// here.
    pub fn misnamed(&self) -> &[(PathBuf, String)] {
        &self.misnamed
    }

    /// Inclusive ranges the log holds, merged where they touch, ascending. The open segment counts up to
    /// its last whole record.
    pub fn coverage(&self) -> Vec<(u64, u64)> {
        merged(self.segs.iter())
    }

    /// [`Self::coverage`] of the segments whose header label is one of `labels`.
    pub fn coverage_of(&self, labels: &[&str]) -> Vec<(u64, u64)> {
        merged(
            self.segs
                .iter()
                .filter(|s| labels.contains(&s.contracts.as_str())),
        )
    }

    /// [`Self::coverage`] of the segments whose header label is none of `labels`.
    pub fn coverage_except(&self, labels: &[&str]) -> Vec<(u64, u64)> {
        merged(
            self.segs
                .iter()
                .filter(|s| !labels.contains(&s.contracts.as_str())),
        )
    }

    /// The contracts label of a segment that holds `block`; `None` when the log holds none.
    pub fn label_at(&self, block: u64) -> Option<&str> {
        self.locate(block).map(|s| s.contracts.as_str())
    }

    /// Inclusive ranges of the sealed segments, ascending by first block. Unlike [`Self::coverage`] they are not
    /// merged and may overlap: a backfill writes the segments of a gap newest first, and a range can be written
    /// twice. The open segment is not among them.
    pub fn sealed(&self) -> Vec<(u64, u64)> {
        self.segs
            .iter()
            .filter(|s| s.kind == Kind::Sealed)
            .map(|s| (s.first, s.last))
            .collect()
    }

    /// The blocks of `from..=to` in order. A block the log lacks is [`LogError::Gap`], and the iterator
    /// ends there; so does it after any other error.
    pub const fn blocks(&self, from: u64, to: u64) -> Blocks<'_> {
        Blocks::new(self, from, to)
    }

    fn locate(&self, n: u64) -> Option<&Seg> {
        self.segs.iter().find(|s| s.first <= n && n <= s.last)
    }
}

/// A segment being read: where its records are, and how far along them.
struct Cur {
    last: u64,
    body: Body,
    /// The number of the record at the body's position.
    number: u64,
    tracked: Vec<Address>,
    path: PathBuf,
}

enum Body {
    /// A sealed segment's records, decompressed whole, and where the next one starts.
    Sealed { bytes: Vec<u8>, pos: usize },
    /// The open file, its size when it was opened, and where the next frame starts. Records are read from it
    /// one at a time, only those returned (see [`Blocks::read_one`]), into `record`, which is kept for the next.
    Open {
        file: File,
        size: u64,
        pos: u64,
        record: Vec<u8>,
    },
}

/// The blocks of a range, read segment by segment: only one segment's bytes are held at a time.
#[derive(Debug)]
pub struct Blocks<'a> {
    reader: &'a Reader,
    next: u64,
    to: u64,
    cur: Option<Cur>,
    /// After an error, or past `u64::MAX`: `next` cannot say so when `to` is `u64::MAX`.
    done: bool,
}

impl std::fmt::Debug for Cur {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cur")
            .field("path", &self.path)
            .field("number", &self.number)
            .finish()
    }
}

impl<'a> Blocks<'a> {
    pub(super) const fn new(reader: &'a Reader, from: u64, to: u64) -> Self {
        Self {
            reader,
            next: from,
            to,
            cur: None,
            done: false,
        }
    }
}

impl Blocks<'_> {
    fn load(&self, seg: &Seg) -> Result<Cur, LogError> {
        match seg.kind {
            Kind::Sealed => {
                let (head, raw) = read_sealed(&seg.path)?;
                Ok(Cur {
                    last: seg.last,
                    body: Body::Sealed { bytes: raw, pos: 0 },
                    number: head.first,
                    tracked: head.meta.tracked,
                    path: seg.path.clone(),
                })
            }
            Kind::Open => Self::load_open(seg).map_err(|e| e.at(&seg.path)),
        }
    }

    /// The open file `seg` from its header and first frame. Its errors are not named yet.
    fn load_open(seg: &Seg) -> Result<Cur, LogError> {
        // Only the header and the first frame: the file is up to 150 MB, and a read may want one block.
        let file = File::open(&seg.path)?;
        let size = file.metadata()?.len();
        let (meta, pos) = open_head(&file, size)
            .and_then(|head| head.ok_or_else(|| damaged("the header is cut short")))?;
        let number = frame_at(&file, size, pos)?.map_or(0, |f| f.number);
        Ok(Cur {
            last: seg.last,
            body: Body::Open {
                file,
                size,
                pos,
                record: Vec::new(),
            },
            number,
            tracked: meta.tracked,
            path: seg.path.clone(),
        })
    }

    /// The error of a walk that finds no whole record where the listing had one.
    fn fewer_at(path: &Path) -> LogError {
        LogError::Damaged {
            path: path.to_path_buf(),
            why: "fewer records than blocks".into(),
        }
    }

    /// The record `cur` is at, built. An open file's record is read from the file and checked against its
    /// frame's check here, as a sealed segment's checksum covers its records when it is read: the listing
    /// hashed only the last one, and the records skipped on the way here are not hashed at all.
    fn read_one(cur: &mut Cur) -> Result<LoggedBlock, LogError> {
        let block = match &mut cur.body {
            Body::Sealed { bytes, pos } => {
                let mut src = Src::new(&bytes[*pos..]);
                let before = src.remaining();
                let block = decode_one(&mut src, &cur.tracked)?;
                *pos += before - src.remaining();
                block
            }
            Body::Open {
                file,
                size,
                pos,
                record,
            } => {
                let frame =
                    frame_at(file, *size, *pos)?.ok_or_else(|| Self::fewer_at(&cur.path))?;
                let start = *pos + FRAME as u64;
                record.resize((frame.end - start) as usize, 0);
                file.read_exact_at(record, start)?;
                if keccak256(&record)[..4] != frame.check {
                    return Err(crate::damaged(format!(
                        "the record at byte {pos} does not match its check"
                    )));
                }
                *pos = frame.end;
                decode_one(&mut Src::new(record), &cur.tracked)?
            }
        };
        Self::numbered(cur, block.number)?;
        Ok(block)
    }

    /// Whether the record just read or walked is the one `cur` expects, and if so, moves `cur` past it.
    fn numbered(cur: &mut Cur, found: u64) -> Result<(), LogError> {
        if found != cur.number {
            return Err(crate::damaged(format!(
                "record is block {found}, expected {}",
                cur.number
            )));
        }
        cur.number += 1;
        Ok(())
    }

    /// Moves `cur` past one record without building it. An open file's record is not read, nor hashed: its
    /// frame gives its length and number.
    fn skip_one(cur: &mut Cur) -> Result<(), LogError> {
        let found = match &mut cur.body {
            Body::Sealed { bytes, pos } => {
                let mut src = Src::new(&bytes[*pos..]);
                let before = src.remaining();
                let number = skip_one(&mut src)?;
                *pos += before - src.remaining();
                number
            }
            Body::Open {
                file, size, pos, ..
            } => {
                let frame =
                    frame_at(file, *size, *pos)?.ok_or_else(|| Self::fewer_at(&cur.path))?;
                *pos = frame.end;
                frame.number
            }
        };
        Self::numbered(cur, found)
    }

    fn step(&mut self) -> Result<LoggedBlock, LogError> {
        let n = self.next;
        if self.cur.as_ref().is_none_or(|c| n > c.last || n < c.number) {
            let seg = self.reader.locate(n).ok_or(LogError::Gap { block: n })?;
            self.cur = Some(self.load(seg)?);
        }
        let Some(cur) = self.cur.as_mut() else {
            return Err(LogError::Gap { block: n });
        };
        // The open file may have been sealed since it was listed, and now start after `n`.
        if n < cur.number {
            return Err(crate::damaged(format!(
                "block {n} is not in the segment, which starts at block {}",
                cur.number
            ))
            .at(&cur.path));
        }
        // Records before the first block asked for are walked, not built.
        while cur.number < n {
            Self::skip_one(cur).map_err(|e| e.at(&cur.path))?;
        }
        Self::read_one(cur).map_err(|e| e.at(&cur.path))
    }
}

impl Iterator for Blocks<'_> {
    type Item = Result<LoggedBlock, LogError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.next > self.to {
            return None;
        }
        let item = self.step();
        // After an error the position is unknown: end rather than skip a block.
        match (&item, self.next.checked_add(1)) {
            (Ok(_), Some(next)) => self.next = next,
            _ => self.done = true,
        }
        Some(item)
    }
}
