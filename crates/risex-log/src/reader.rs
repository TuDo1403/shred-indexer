//! Reading a log directory: which blocks it holds, and the blocks themselves.

use std::{
    fs,
    path::{Path, PathBuf},
};

use alloy::primitives::Address;

use crate::{
    LogError,
    open::{Scan, scan},
    record::{LoggedBlock, Src, decode_one},
    segment::{parse_sealed_name, read_head, read_sealed},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Sealed,
    Open,
}

/// One segment as listed: the range it holds and where.
#[derive(Debug)]
struct Seg {
    first: u64,
    last: u64,
    path: PathBuf,
    kind: Kind,
    /// The contracts label of the segment's header.
    contracts: String,
}

/// The segments of a log directory. Readers never write: the open segment is read up to its last whole
/// record and is not repaired.
#[derive(Debug)]
pub struct Reader {
    segs: Vec<Seg>,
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
/// which reads every segment's head and the open file. A name that does not parse is not a sealed segment.
/// A log without a `segments` directory has none.
pub fn sealed_names(dir: &Path) -> Result<Vec<(u64, u64)>, LogError> {
    let entries = match fs::read_dir(dir.join(crate::SEGMENTS_DIR)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut names = Vec::new();
    for entry in entries {
        if let Some(named) = entry?.file_name().to_str().and_then(parse_sealed_name) {
            names.push(named);
        }
    }
    names.sort_unstable();
    Ok(names)
}

impl Reader {
    /// Lists the segments of `dir`. A sealed segment whose head does not match its file name is damaged.
    pub fn open(dir: &Path) -> Result<Self, LogError> {
        let mut segs = Vec::new();
        for entry in fs::read_dir(dir.join(crate::SEGMENTS_DIR))? {
            let path = entry?.path();
            let Some(named) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(parse_sealed_name)
            else {
                continue;
            };
            let head = read_head(&path)?;
            if (head.first, head.last) != named {
                return Err(LogError::Damaged {
                    path,
                    why: format!(
                        "holds blocks {}-{}, named for {}-{}",
                        head.first, head.last, named.0, named.1
                    ),
                });
            }
            segs.push(Seg {
                first: head.first,
                last: head.last,
                path,
                kind: Kind::Sealed,
                contracts: head.meta.contracts,
            });
        }
        let open = dir.join(crate::OPEN_FILE);
        if open.exists() {
            let (meta, found) = scan(&fs::read(&open)?).map_err(|e| e.at(&open))?;
            if let Some((first, last)) = found.range() {
                segs.push(Seg {
                    first,
                    last,
                    path: open,
                    kind: Kind::Open,
                    contracts: meta.contracts,
                });
            }
        }
        segs.sort_by_key(|s| (s.first, s.last));
        Ok(Self { segs })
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
        Blocks {
            reader: self,
            next: from,
            to,
            cur: None,
            done: false,
        }
    }

    fn locate(&self, n: u64) -> Option<&Seg> {
        self.segs.iter().find(|s| s.first <= n && n <= s.last)
    }
}

/// A segment being read: its records, and how far along them.
struct Cur {
    last: u64,
    bytes: Vec<u8>,
    /// Records still to read: the sealed body, or the open file's whole records.
    pos: usize,
    spans: Option<std::vec::IntoIter<std::ops::Range<usize>>>,
    /// The number of the record at `pos`.
    number: u64,
    tracked: Vec<Address>,
    path: PathBuf,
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

impl Blocks<'_> {
    fn load(&self, seg: &Seg) -> Result<Cur, LogError> {
        match seg.kind {
            Kind::Sealed => {
                let (head, raw) = read_sealed(&seg.path)?;
                Ok(Cur {
                    last: seg.last,
                    bytes: raw,
                    pos: 0,
                    spans: None,
                    number: head.first,
                    tracked: head.meta.tracked,
                    path: seg.path.clone(),
                })
            }
            Kind::Open => {
                let bytes = fs::read(&seg.path)?;
                let (meta, Scan { records, .. }) = scan(&bytes).map_err(|e| e.at(&seg.path))?;
                let number = records.first().map_or(0, |(n, _)| *n);
                Ok(Cur {
                    last: seg.last,
                    bytes,
                    pos: 0,
                    spans: Some(
                        records
                            .into_iter()
                            .map(|(_, r)| r)
                            .collect::<Vec<_>>()
                            .into_iter(),
                    ),
                    number,
                    tracked: meta.tracked,
                    path: seg.path.clone(),
                })
            }
        }
    }

    fn read_one(cur: &mut Cur) -> Result<LoggedBlock, LogError> {
        let block = match &mut cur.spans {
            None => {
                let mut src = Src::new(&cur.bytes[cur.pos..]);
                let before = src.remaining();
                let block = decode_one(&mut src, &cur.tracked)?;
                cur.pos += before - src.remaining();
                block
            }
            Some(spans) => {
                let span = spans.next().ok_or_else(|| LogError::Damaged {
                    path: cur.path.clone(),
                    why: "fewer records than blocks".into(),
                })?;
                decode_one(&mut Src::new(&cur.bytes[span]), &cur.tracked)?
            }
        };
        if block.number != cur.number {
            return Err(crate::damaged(format!(
                "record is block {}, expected {}",
                block.number, cur.number
            )));
        }
        cur.number += 1;
        Ok(block)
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
        let path = cur.path.clone();
        // Records before the first block asked for are read and dropped.
        loop {
            let block = Self::read_one(cur).map_err(|e| e.at(&path))?;
            if block.number == n {
                return Ok(block);
            }
        }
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
