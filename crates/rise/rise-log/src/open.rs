//! The open segment: `<dir>/open.rxl`, the file the writer appends to.
//!
//! The segment header (see `segment.rs`), then records, each `len u32`, `check [4]` (the first four bytes of
//! the keccak256 of the record), the record. A record is whole when its length fits the file and its check
//! matches: a crash can leave only the last one torn, so what is cut off on opening is the tail from the
//! first record that is not whole, if no whole record follows it. One that does is damage, and opening fails.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    ops::Range,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

use alloy::primitives::keccak256;
use rise_store::{create_dir_all, sync_dir};
use tracing::warn;

use crate::{
    LogError, damaged,
    record::{LoggedBlock, Src, encode},
    segment::{Meta, OPEN_MAGIC, sealed_path, write_sealed},
};

/// A record's length and check.
pub(crate) const FRAME: usize = 8;

/// A record's frame in an open file, read without the record.
pub(crate) struct Frame {
    /// Where the record ends, which is where the next frame starts.
    pub(crate) end: u64,
    /// The first four bytes of the keccak256 of the record.
    pub(crate) check: [u8; 4],
    /// The record's block number, which is its first eight bytes.
    pub(crate) number: u64,
}

/// The frame at `pos` of `file`, which holds `size` bytes. `None` where the file holds no whole frame: it ends
/// there, the record's length runs past its end, or it is under 8 bytes, too short to hold a block
/// number.
pub(crate) fn frame_at(file: &File, size: u64, pos: u64) -> Result<Option<Frame>, LogError> {
    if pos + (FRAME as u64) + 8 > size {
        return Ok(None);
    }
    let mut frame = [0u8; FRAME + 8];
    file.read_exact_at(&mut frame, pos)?;
    let len = u64::from(u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]));
    let end = pos + FRAME as u64 + len;
    if len < 8 || end > size {
        return Ok(None);
    }
    Ok(Some(Frame {
        end,
        check: [frame[4], frame[5], frame[6], frame[7]],
        number: u64::from_le_bytes([
            frame[8], frame[9], frame[10], frame[11], frame[12], frame[13], frame[14], frame[15],
        ]),
    }))
}

/// The whole records of an open segment's bytes.
pub(crate) struct Scan {
    /// Where the whole records end; anything after is a torn or damaged tail.
    pub(crate) end: usize,
    /// Each whole record's block number and the span of its record (without length and check).
    pub(crate) records: Vec<(u64, Range<usize>)>,
}

impl Scan {
    pub(crate) fn range(&self) -> Option<(u64, u64)> {
        Some((self.records.first()?.0, self.records.last()?.0))
    }
}

/// Reads the header and the whole records of `bytes`, which are the content of an open segment.
pub(crate) fn scan(bytes: &[u8]) -> Result<(Meta, Scan), LogError> {
    let mut src = Src::new(bytes);
    let meta = Meta::parse(OPEN_MAGIC, &mut src)?;
    let mut pos = bytes.len() - src.remaining();
    let mut records: Vec<(u64, Range<usize>)> = Vec::new();
    while let Some(frame) = bytes.get(pos..pos + FRAME) {
        let len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
        let Some(record) = bytes.get(pos + FRAME..pos + FRAME + len) else {
            break;
        };
        if keccak256(record)[..4] != frame[4..] {
            break;
        }
        // A record whose check matches was written whole, so what is wrong with it is not a torn write.
        let number = record
            .get(..8)
            .map(|n| u64::from_le_bytes([n[0], n[1], n[2], n[3], n[4], n[5], n[6], n[7]]))
            .ok_or_else(|| damaged("a record is shorter than a block number"))?;
        // A block with no successor: the writer refuses it, and what counts from it would overflow.
        if number == u64::MAX {
            return Err(damaged("a record is block u64::MAX"));
        }
        if let Some((last, _)) = records.last()
            && number != last + 1
        {
            return Err(damaged(format!("block {number} follows block {last}")));
        }
        records.push((number, pos + FRAME..pos + FRAME + len));
        pos += FRAME + len;
    }
    Ok((meta, Scan { end: pos, records }))
}

/// The block number a record at `at` (the start of its frame) begins with, if the file holds it.
fn number_at(bytes: &[u8], at: usize) -> Option<u64> {
    let n = bytes.get(at + FRAME..at + FRAME + 8)?;
    Some(u64::from_le_bytes([
        n[0], n[1], n[2], n[3], n[4], n[5], n[6], n[7],
    ]))
}

/// Where the first whole record that starts after `from` begins, if one does.
///
/// Every byte after `from` is tried as the start of a record, but a record is hashed only where it also looks
/// like one in a chain: its length fits the file, and the record that would follow it, if the file holds the
/// start of one, has the next block number. Bytes of ABI data that happen to read as a length of megabytes
/// fail that second test at once, so the cost is a few reads per byte of the tail and the hash of the
/// records that are there. (Hashing at every length that fits is quadratic: seconds for a few megabytes of
/// tail and days for a full segment.) A whole record followed by one whose number is damaged is not found,
/// but the whole ones after it are; a chance match of the check of four bytes and of that number is one in 2^96.
pub(crate) fn whole_record_after(bytes: &[u8], from: usize) -> Option<usize> {
    (from + 1..bytes.len().saturating_sub(FRAME - 1)).find(|&at| {
        let frame = &bytes[at..at + FRAME];
        let len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
        let Some(number) = number_at(bytes, at).filter(|_| len >= 8) else {
            return false;
        };
        let next = at + FRAME + len;
        let chained = number
            .checked_add(1)
            .is_some_and(|after| number_at(bytes, next).is_none_or(|n| n == after));
        chained
            && bytes
                .get(at + FRAME..next)
                .is_some_and(|record| keccak256(record)[..4] == frame[4..])
    })
}

/// The open segment of a log directory.
#[derive(Debug)]
pub struct OpenSegment {
    file: File,
    dir: PathBuf,
    meta: Meta,
    range: Option<(u64, u64)>,
    buf: Vec<u8>,
}

impl OpenSegment {
    /// Opens or creates it. Whole records are kept; a torn or damaged tail is cut off. A file written for
    /// another chain, contracts label or tracked list is refused.
    pub fn open(dir: &Path, meta: &Meta) -> Result<Self, LogError> {
        meta.check().map_err(|why| LogError::Meta {
            path: dir.to_path_buf(),
            why,
        })?;
        create_dir_all(&dir.join(crate::SEGMENTS_DIR))?;
        let path = dir.join(crate::OPEN_FILE);
        let header = meta.header(OPEN_MAGIC);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;

        let range = if header.starts_with(&bytes) && bytes.len() < header.len() {
            // New, or cut short while it was being created: there are no records to keep.
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&header)?;
            file.sync_all()?;
            sync_dir(dir)?;
            None
        } else {
            let (found, scan) = scan(&bytes).map_err(|e| e.at(&path))?;
            if found != *meta {
                return Err(LogError::Meta {
                    path,
                    why: format!("written for {found:?}, this run is {meta:?}"),
                });
            }
            let range = scan.range();
            // A seal that crashed after the rename and before the removal left both: the sealed segment
            // holds exactly these records, so the open file is stale and starting over loses nothing. A sealed name
            // that cannot be looked at is the disk's error, not "no sealed segment": the file is kept as it is.
            if let Some((first, last)) = range {
                let sealed = sealed_path(dir, first, last);
                if sealed
                    .try_exists()
                    .map_err(|e| LogError::Io(e).at(&sealed))?
                {
                    drop(file);
                    fs::remove_file(&path)?;
                    sync_dir(dir)?;
                    return Self::open(dir, meta);
                }
            }
            if scan.end < bytes.len() {
                if let Some(after) = whole_record_after(&bytes, scan.end) {
                    return Err(LogError::DamagedOpen {
                        path,
                        at: scan.end as u64,
                        whole_after: after as u64,
                    });
                }
                warn!(
                    at = scan.end,
                    cut = bytes.len() - scan.end,
                    "the open segment ends in a torn record: cut"
                );
                file.set_len(scan.end as u64)?;
                file.sync_all()?;
            }
            file.seek(SeekFrom::Start(scan.end as u64))?;
            range
        };
        Ok(Self {
            file,
            dir: dir.to_path_buf(),
            meta: meta.clone(),
            range,
            buf: Vec::new(),
        })
    }

    /// The first and last block held, if any.
    pub const fn range(&self) -> Option<(u64, u64)> {
        self.range
    }

    /// Appends `block`, which must be `last + 1` (or anything when empty), and syncs the data to disk.
    pub fn append(&mut self, block: &LoggedBlock) -> Result<(), LogError> {
        if let Some((_, last)) = self.range
            && block.number != last + 1
        {
            return Err(LogError::OutOfOrder {
                expected: last + 1,
                got: block.number,
            });
        }
        self.buf.clear();
        self.buf.extend_from_slice(&[0; FRAME]);
        encode(block, &self.meta.tracked, &mut self.buf)?;
        let len = u32::try_from(self.buf.len() - FRAME)
            .map_err(|_| LogError::Unencodable("a block of more than 4 GiB".into()))?;
        let check = keccak256(&self.buf[FRAME..]);
        self.buf[..4].copy_from_slice(&len.to_le_bytes());
        self.buf[4..FRAME].copy_from_slice(&check[..4]);
        self.file.write_all(&self.buf)?;
        self.file.sync_data()?;
        self.range = Some((
            self.range.map_or(block.number, |(first, _)| first),
            block.number,
        ));
        Ok(())
    }

    /// Writes `<dir>/segments/<first>-<last>.rxl` from the records, compressed at `level`, and removes the
    /// open file.
    pub fn seal(mut self, level: i32) -> Result<PathBuf, LogError> {
        let Some(range) = self.range else {
            return Err(
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "nothing to seal").into(),
            );
        };
        let mut bytes = Vec::new();
        self.file.seek(SeekFrom::Start(0))?;
        self.file.read_to_end(&mut bytes)?;
        let open_path = self.dir.join(crate::OPEN_FILE);
        let (_, scan) = scan(&bytes).map_err(|e| e.at(&open_path))?;
        // What the file holds now must be what was appended: the open file is removed once it is sealed.
        if scan.range() != Some(range) || scan.end != bytes.len() {
            return Err(damaged(format!(
                "holds {:?} up to byte {} of {}, not the blocks {range:?} that were appended",
                scan.range(),
                scan.end,
                bytes.len()
            ))
            .at(&open_path));
        }
        let raw_len: usize = scan.records.iter().map(|(_, r)| r.len()).sum();

        let body = compress(
            scan.records.iter().map(|(_, r)| &bytes[r.clone()]),
            raw_len,
            level,
        )?;

        let path = write_sealed(&self.dir, &self.meta, range, raw_len as u64, &body)?;
        fs::remove_file(open_path)?;
        sync_dir(&self.dir)?;
        Ok(path)
    }
}

/// The body of a sealed segment: the records as one zstd frame. `seal` and [`write_segment`] share it, so a
/// segment holds the same bytes whichever wrote it.
fn compress<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    raw_len: usize,
    level: i32,
) -> Result<Vec<u8>, LogError> {
    let mut encoder = zstd::Encoder::new(Vec::new(), level)?;
    encoder.set_pledged_src_size(Some(raw_len as u64))?;
    for record in records {
        encoder.write_all(record)?;
    }
    Ok(encoder.finish()?)
}

/// Writes `blocks` (consecutive, in order, not empty) as one sealed segment, the way
/// [`OpenSegment::seal`] does, without an open file. Nothing is written if they are not consecutive.
pub fn write_segment(
    dir: &Path,
    meta: &Meta,
    blocks: &[LoggedBlock],
    level: i32,
) -> Result<PathBuf, LogError> {
    meta.check().map_err(|why| LogError::Meta {
        path: dir.to_path_buf(),
        why,
    })?;
    let (Some(first), Some(last)) = (blocks.first(), blocks.last()) else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "no blocks").into());
    };
    for pair in blocks.windows(2) {
        if pair[0].number.checked_add(1) != Some(pair[1].number) {
            return Err(LogError::OutOfOrder {
                expected: pair[0].number.saturating_add(1),
                got: pair[1].number,
            });
        }
    }
    let records = blocks
        .iter()
        .map(|b| {
            let mut record = Vec::new();
            encode(b, &meta.tracked, &mut record).map(|()| record)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let raw_len: usize = records.iter().map(Vec::len).sum();
    let body = compress(records.iter().map(Vec::as_slice), raw_len, level)?;
    write_sealed(
        dir,
        meta,
        (first.number, last.number),
        raw_len as u64,
        &body,
    )
}
