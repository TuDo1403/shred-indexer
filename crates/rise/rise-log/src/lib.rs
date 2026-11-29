//! The event log: every sealed block's logs of the tracked contracts, append-only, on disk.
//!
//! Layout of a log directory:
//!
//! - `open.rxl` — the open segment. The writer appends one checksummed record per block and syncs it.
//! - `segments/<first>-<last>.rxl` — sealed segments: the same records as one zstd frame with a checksum of
//!   the whole file. Written under a temporary name and renamed into place, never modified afterwards.
//!
//! Logs are stored as the chain gave them. Nothing here decodes an event.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

/// The directory of sealed segments in a log directory.
pub const SEGMENTS_DIR: &str = "segments";
/// The file of the open segment in a log directory.
pub const OPEN_FILE: &str = "open.rxl";

/// Says of each file in `files` (what [`Reader::misnamed`] returns) that it reads as a range but is not named for
/// it, so it is not a segment and its blocks are missing. Every listing of the log calls it with what it found, so
/// no opener has to; each file is said once for the life of the process, however often the log is listed (an API
/// refresh every two seconds, an index builder's pass every minute). Returns how many files it said just now.
pub fn warn_misnamed(files: &[(PathBuf, String)]) -> usize {
    if files.is_empty() {
        return 0;
    }
    static SAID: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
    let mut new = 0;
    for (path, right) in files {
        if said.insert(path.clone()) {
            new += 1;
            tracing::warn!(
                path = %path.display(),
                right,
                "a file of segments/ reads as a range but is not named for it, so it is not a segment and its blocks are missing; rename it to the name shown, or remove it"
            );
        }
    }
    new
}

mod open;
mod reader;
mod record;
mod segment;
mod writer;

pub use open::{OpenSegment, write_segment};
pub use reader::{Blocks, Reader, sealed_names};
pub use record::{LoggedBlock, LoggedLog, LoggedTx, decode, encode};
pub use segment::{Meta, sealed_name};
#[doc(hidden)]
pub use writer::spawn_with;
pub use writer::{DEFAULT_LEVEL, LogHandle, LogStats, WriterConfig, spawn};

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
