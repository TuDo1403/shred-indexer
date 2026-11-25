//! The full set: the records a plugin holds for a state as of one block, in the ring's frame format, in a file
//! beside the ring. A reader that starts late (or was lapped) loads it, then follows the
//! ring from the block index ([`crate::Mirror::join`]).
//!
//! The file is little-endian words: the magic `RISEFULL`, the version (1), the run id of the ring it belongs
//! to, the block, the number of frames, the frames (each as the ring carries it, a whole number of words with
//! its own length), and a checksum of every byte before it. It is written under a temporary name, synced,
//! renamed over the old file, and the directory is synced, so a reader sees the file before or the file after,
//! never half of one; and it reads the file only if the magic, the version and the checksum are right, so that
//! a damaged file is an error and no frame of it is applied.

use crate::{
    frame::{self, Frame, MAX_FRAME, decode},
    ring::ReadError,
};
use rise_plugin::{At, Codec, Dapp, Keys, Plugin};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

const MAGIC: [u8; 8] = *b"RISEFULL";
const VERSION: u64 = 1;
/// Magic, version, run, block, frame count.
const HEAD: usize = 40;
const SUM: usize = 8;

/// What a full-set file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullSet<R> {
    /// The run of the ring it was written for; the caller refuses a file of another.
    pub run: u64,
    /// The block of the sealed state it was made from.
    pub block: u64,
    /// The plugin's start, in its order: a reset, the records of [`Plugin::full`], a commit (carrying `block`).
    pub frames: Vec<Frame<R>>,
}

/// Where the full set of the ring at `ring` is.
pub fn full_path(ring: &Path) -> PathBuf {
    let mut name = ring.as_os_str().to_owned();
    name.push(".full");
    PathBuf::from(name)
}

/// A checksum of `bytes` (FNV-1a, 64 bits): a change of any one byte changes it, whatever the bytes are, and it
/// does not depend on a library's version, which a reader built apart from the writer could not know.
fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Writes the records of `plugin` for the part of `state` that `keys` owns, as of `block`, for the ring `run` of
/// `id`, to `path`: whole or not at all. A process that follows one partition of the keys writes its own, the
/// accounts its ring carries; a reader that joined through any more would hold the others frozen at this block.
/// Returns the file's size in bytes. `plugin` is a fresh one, since a full set is what a reader that joins starts
/// from. A record the codec refuses is an error, since a reader that went on without it
/// would miss it.
pub fn write_full<D: Dapp, P: Plugin<D>>(
    path: &Path,
    id: u8,
    run: u64,
    block: u64,
    plugin: &mut P,
    state: &D::State,
    keys: &Keys,
) -> io::Result<u64>
where
    P::Record: Codec,
{
    let mut records = Vec::new();
    plugin.full(state, keys, &mut records);
    let mut bytes = Vec::with_capacity(1 << 21);
    bytes.extend_from_slice(&MAGIC);
    for word in [VERSION, run, block, 0] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    let mut scratch = Box::new([0u8; MAX_FRAME]);
    let commit = Frame::Commit {
        at: At { block, tx: 0 },
        wall_ns: 0,
    };
    let mut count = 0u64;
    let frames = std::iter::once(Frame::Reset)
        .chain(records.into_iter().map(Frame::Record))
        .chain(std::iter::once(commit));
    for frame in frames {
        let len = frame::encode(&frame, id, &mut scratch).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "a record does not fit a frame")
        })?;
        bytes.extend_from_slice(&scratch[..len]);
        count += 1;
    }
    bytes[HEAD - 8..HEAD].copy_from_slice(&count.to_le_bytes());
    let sum = checksum(&bytes);
    bytes.extend_from_slice(&sum.to_le_bytes());

    let mut temporary: OsString = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let mut file = File::create(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(parent)?.sync_all()?;
    Ok(bytes.len() as u64)
}

/// Reads the full-set file at `path`. A file that is short, of another magic or version, whose checksum is wrong
/// or whose frames are not exactly what its header counts is an error and nothing of it is returned.
pub fn read_full<R: Codec>(path: &Path, plugin: u8) -> Result<FullSet<R>, ReadError> {
    let bytes = fs::read(path)?;
    if bytes.len() < HEAD + SUM || !bytes.len().is_multiple_of(8) {
        return Err(ReadError::Malformed);
    }
    let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or([0; 8]));
    if bytes[..8] != MAGIC || word(8) != VERSION {
        return Err(ReadError::Unsupported);
    }
    let body = bytes.len() - SUM;
    if word(body) != checksum(&bytes[..body]) {
        return Err(ReadError::Malformed);
    }
    let (run, block, count) = (word(16), word(24), word(32));
    let mut frames = Vec::new();
    let mut at = HEAD;
    for _ in 0..count {
        if at + 8 > body {
            return Err(ReadError::Malformed);
        }
        let (len, _, _) = frame::split_header(word(at));
        let end = at + len as usize * 8;
        if len == 0 || end > body {
            return Err(ReadError::Malformed);
        }
        frames.push(decode(&bytes[at..end], plugin)?);
        at = end;
    }
    if at != body {
        return Err(ReadError::Malformed);
    }
    Ok(FullSet { run, block, frames })
}
