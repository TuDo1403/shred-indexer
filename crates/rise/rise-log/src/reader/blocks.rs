//! Reading the blocks of a range from a [`Reader`]'s listing, one segment at a time.
//!
//! A sealed segment is read and decompressed whole, after its checksum. The open file is read a record at a time,
//! each checked against its frame, since it can be 150 MB and a read may want one block.

use std::{
    fs::File,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

use alloy::primitives::{Address, keccak256};

use super::{Kind, Reader, Seg, open_head};
use crate::{
    LogError, damaged,
    open::{FRAME, frame_at},
    record::{LoggedBlock, Src, decode_one, skip_one},
    segment::read_sealed,
};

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
