//! The event log: every sealed block's logs of the tracked contracts, append-only, on disk.
//!
//! Layout of a log directory:
//!
//! - `open.rxl` — the open segment. The writer appends one checksummed record per block and syncs it.
//! - `segments/<first>-<last>.rxl` — sealed segments: the same records as one zstd frame with a checksum of
//!   the whole file. Written under a temporary name and renamed into place, never modified afterwards. Only that
//!   exact name is a segment: a file that reads as a range under another (`007-010.rxl`) is not read ([`Misnamed`]).
//!
//! Logs are stored as the chain gave them. Nothing here decodes an event.

use std::path::{Path, PathBuf};

use rise_store::{FileLock, LockError};

/// The directory of sealed segments in a log directory.
pub const SEGMENTS_DIR: &str = "segments";
/// The file of the open segment in a log directory.
pub const OPEN_FILE: &str = "open.rxl";
/// The file whose lock (`rise_store::FileLock`) the log directory's writer holds. A lock excludes only the
/// processes that name the same file, so every one that writes the files the live run writes (the open segment, the
/// history files) takes it with [`lock`]. The backfill's fetch writes sealed segments of ranges the live run does not
/// hold, and runs beside it under a lock of its own.
pub const LOCK: &str = "LOCK";

/// Takes the log directory's [`LOCK`], never waiting: refused while a live run or another writer holds it. The live
/// run holds it for its life; the commands that write files it writes too (history files, the open segment) take it
/// so that they are not a second writer of one directory.
pub fn lock(log: &Path) -> Result<FileLock, LogError> {
    FileLock::acquire(&log.join(LOCK)).map_err(|error| match error {
        LockError::Held(_) => LogError::Held(log.to_path_buf()),
        error @ LockError::Io { .. } => LogError::Io(std::io::Error::other(error)),
    })
}

/// Whether `log` holds a log the writer has opened: [`SEGMENTS_DIR`] as a directory, or [`OPEN_FILE`] as a file (the
/// writer makes `segments` before the open segment, so either one says it). The one answer every reader of a log
/// directory takes, so that none of them calls a log "new" that another reads. `Ok(false)` when nothing is found
/// there; any other error of looking is the disk's, naming the path, and is never read as "no log".
pub fn is_log(log: &Path) -> Result<bool, LogError> {
    for (name, directory) in [(SEGMENTS_DIR, true), (OPEN_FILE, false)] {
        let path = log.join(name);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() == directory => return Ok(true),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(LogError::Io(error).at(&path)),
        }
    }
    Ok(false)
}

/// Refuses a directory that [`is_log`] does not find a log in: one that does not exist, or holds neither
/// [`SEGMENTS_DIR`] as a directory nor [`OPEN_FILE`] as a file. A command that reads a log calls it before [`lock`],
/// which makes the directory, so that a mistyped path is an error and not an empty log. A path that is not found is
/// [`LogError::NotALog`]; any other error of looking at it is the disk's, naming the path.
pub fn require_log(log: &Path) -> Result<(), LogError> {
    if is_log(log)? {
        Ok(())
    } else {
        Err(LogError::NotALog(log.to_path_buf()))
    }
}

mod misnamed;
mod open;
mod reader;
mod record;
mod segment;
mod writer;

pub use misnamed::{Misnamed, warn_misnamed};
pub use open::{OpenSegment, write_segment};
pub use reader::{Blocks, Reader, sealed_names};
pub use record::{LoggedBlock, LoggedLog, LoggedTx, decode, encode};
pub use segment::{Meta, sealed_path};
#[doc(hidden)]
pub use writer::spawn_with;
pub use writer::{
    DEFAULT_LEVEL, DEFAULT_QUEUE_BLOCKS, DEFAULT_SEGMENT_BLOCKS, LogHandle, LogStats, WriterConfig,
    level_range, spawn,
};

/// Why the log could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// The disk failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// The log holds no segment covering this block.
    #[error("block {block} is not in the log")]
    Gap {
        /// The first block asked for that no segment holds.
        block: u64,
    },
    /// An append that does not continue the open segment.
    #[error("block {got} cannot be appended, {expected} is next")]
    OutOfOrder {
        /// The block the open segment is waiting for.
        expected: u64,
        /// The block it was given.
        got: u64,
    },
    /// Bytes that do not parse or do not match their checksum. Never returned as shorter or empty data.
    #[error("{}: damaged: {why}", path.display())]
    Damaged {
        /// The file; empty when the bytes did not come from a file.
        path: PathBuf,
        /// What was wrong.
        why: String,
    },
    /// A file written for another chain, another tracked list, or a header that cannot be used.
    #[error("{}: {why}", path.display())]
    Meta {
        /// The file or directory.
        path: PathBuf,
        /// What did not match.
        why: String,
    },
    /// The open segment has a record that is not whole with a whole one after it: that is damage, not a torn
    /// tail, and cutting there would drop synced blocks. Nothing was cut.
    #[error(
        "{}: damaged at byte {at} with a whole record at byte {whole_after}: nothing was cut",
        path.display()
    )]
    DamagedOpen {
        /// The open segment.
        path: PathBuf,
        /// Where the first record that is not whole starts.
        at: u64,
        /// Where the first whole record after it starts.
        whole_after: u64,
    },
    /// A block the layout cannot hold.
    #[error("block cannot be encoded: {0}")]
    Unencodable(String),
    /// A directory that is no log: see [`require_log`].
    #[error(
        "{}: not a log: no such directory, or it holds neither {} nor {}",
        .0.display(),
        SEGMENTS_DIR,
        OPEN_FILE
    )]
    NotALog(PathBuf),
    /// The directory's [`LOCK`] is held: see [`lock`].
    #[error(
        "log directory {} is held by a live run or another writer ({}): stop it, or wait for it, before writing to it",
        .0.display(),
        LOCK
    )]
    Held(PathBuf),
}

impl LogError {
    /// Names the file a bare [`LogError::Damaged`] or [`LogError::Io`] came from, once: apply it where the file
    /// is known and the error has not been named yet.
    fn at(self, file: &std::path::Path) -> Self {
        match self {
            Self::Damaged { path, why } if path.as_os_str().is_empty() => Self::Damaged {
                path: file.to_path_buf(),
                why,
            },
            Self::Io(e) => Self::Io(std::io::Error::new(
                e.kind(),
                format!("{}: {e}", file.display()),
            )),
            other => other,
        }
    }
}

/// A [`LogError::Damaged`] with no file yet.
fn damaged(why: impl Into<String>) -> LogError {
    LogError::Damaged {
        path: PathBuf::new(),
        why: why.into(),
    }
}
