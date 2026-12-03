//! The snapshot file: one reducer state as of the end of one block.
//!
//! Layout: a `u32` little-endian header length, the bincode [`Header`], the bincode body (the state). The
//! header carries the keccak of itself, encoded with a zero checksum, followed by the body bytes. Not
//! compressed: the mainnet state is small.
//!
//! File I/O and nothing else: the snapshot, the durable write the other files of a data directory use, and the
//! lock a writer holds on them. The state is any serde type: the caller names the reducer that wrote it with a
//! string, which a reader must equal (or, for [`read_compatible`], equal after the first `+`), so a state
//! written by one reducer is not read as another's.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

mod lock;

pub use lock::{FileLock, LockError, lock_snapshot};

use alloy::primitives::{B256, Keccak256};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Version of the file layout and of the state's encoding.
pub const SCHEMA_VERSION: u32 = 2;

/// The longest header `read` decodes, bytes. A real one is under 200: the cap keeps a corrupt length from
/// being trusted.
const MAX_HEADER_LEN: usize = 4096;

/// What a snapshot holds and what wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    /// [`SCHEMA_VERSION`] of the writer.
    pub schema: u32,
    /// The reducer string of the writer.
    pub reducer: String,
    /// Chain the state belongs to.
    pub chain_id: u64,
    /// The state is as of the end of this block.
    pub block: u64,
    /// Hash of that block.
    pub block_hash: B256,
    /// Timestamp of that block, seconds.
    pub timestamp: u64,
    /// Keccak of this header encoded with a zero checksum, followed by the body bytes.
    pub checksum: B256,
}

/// Why a snapshot could not be written or read.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The file could not be read, written or renamed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The state could not be encoded.
    #[error(transparent)]
    Encode(#[from] bincode::error::EncodeError),
    /// The file is cut short, or its header or body is not what this schema encodes.
    #[error("snapshot does not decode: {0}")]
    Decode(String),
    /// Written with another file layout.
    #[error("snapshot schema {found}, this binary reads {SCHEMA_VERSION}")]
    Schema {
        /// The file's schema version.
        found: u32,
    },
    /// Written by another reducer version: its state may mean something else. Re-bootstrap.
    #[error("snapshot of reducer {found}, this binary is {expected}")]
    Reducer {
        /// The file's reducer version.
        found: String,
        /// The reducer version the caller reads.
        expected: String,
    },
    /// The header or the body is not what was written.
    #[error("snapshot does not match its checksum")]
    Checksum,
}

impl From<bincode::error::DecodeError> for StoreError {
    fn from(error: bincode::error::DecodeError) -> Self {
        Self::Decode(error.to_string())
    }
}

/// The checksum of a snapshot: keccak of `header`, which must hold a zero checksum, and `body`.
fn checksum(header: &Header, body: &[u8]) -> Result<B256, bincode::error::EncodeError> {
    let mut hasher = Keccak256::new();
    hasher.update(bincode::serde::encode_to_vec(
        header,
        bincode::config::standard(),
    )?);
    hasher.update(body);
    Ok(hasher.finalize())
}

/// Writes `state`, which `reducer` produced, as the snapshot of `block`. The file appears at `path` whole or
/// not at all, and durably: see [`write_atomic`].
pub fn write<S: Serialize>(
    path: &Path,
    reducer: &str,
    chain_id: u64,
    block: u64,
    block_hash: B256,
    timestamp: u64,
    state: &S,
) -> Result<Header, StoreError> {
    let (header, bytes) = encode(reducer, chain_id, block, block_hash, timestamp, state)?;
    write_atomic(path, &bytes)?;
    Ok(header)
}

/// Writes `bytes` to `path` whole or not at all, and durably: to a temporary file beside it, synced, renamed,
/// and the directory synced, since a rename is not on disk until its directory is. A directory that does
/// not exist is made first, durably (see [`create_dir_all`]).
///
/// The temporary name is the writer's own: process and a count, created new and retried with the next count if
/// it exists. Two containers of one volume can both be process 1 with the same count, so the name alone is not
/// enough. Two writers of one path each rename a whole file: the later rename wins, and neither writes into
/// the other's bytes.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_steps(path, bytes, &mut |_| {})
}

/// Makes the temporary names of this process's writes differ.
static TMP_COUNT: AtomicU64 = AtomicU64::new(0);

/// [`write_atomic`], telling `step` what it has done after each step, for a test to see the order.
fn write_steps(path: &Path, bytes: &[u8], step: &mut dyn FnMut(&'static str)) -> io::Result<()> {
    let dir = parent_of(path);
    create_dir_all(dir)?;
    let (file, tmp) = loop {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(
            ".{}-{}.tmp",
            std::process::id(),
            TMP_COUNT.fetch_add(1, Relaxed)
        ));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (file, tmp),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    };
    step("create");
    if let Err(e) = fill(file, Path::new(&tmp), path, bytes, step) {
        // Nothing else removes it, and a writer that retries at every interval would leave one file a try, on the
        // very disk that is failing.
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(dir)?;
    step("sync_dir");
    Ok(())
}

/// What [`write_steps`] does to the temporary file `tmp` it made: the bytes, synced, renamed to `path`.
fn fill(
    mut file: File,
    tmp: &Path,
    path: &Path,
    bytes: &[u8],
    step: &mut dyn FnMut(&'static str),
) -> io::Result<()> {
    file.write_all(bytes)?;
    step("write");
    file.sync_all()?;
    step("sync_file");
    fs::rename(tmp, path)?;
    step("rename");
    Ok(())
}

/// The directory a file is in: `.` for a bare file name.
fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Makes what was created, renamed or removed in `dir` durable.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// [`fs::create_dir_all`], and each directory it made is made durable in its own parent: a directory
/// entry is not on disk until its parent is synced, so the files in a new directory are lost with it.
pub fn create_dir_all(dir: &Path) -> io::Result<()> {
    let missing: Vec<&Path> = dir
        .ancestors()
        .take_while(|d| !d.as_os_str().is_empty() && !d.exists())
        .collect();
    fs::create_dir_all(dir)?;
    // Another process may have made one of them first: syncing its parent is harmless.
    missing
        .into_iter()
        .try_for_each(|made| sync_dir(parent_of(made)))
}

/// The bytes of the snapshot file of `state` as of `block`, and its header: what [`write()`] puts on disk,
/// for a caller that keeps the file another way (compressed, say). [`decode`] reads it back.
pub fn encode<S: Serialize>(
    reducer: &str,
    chain_id: u64,
    block: u64,
    block_hash: B256,
    timestamp: u64,
    state: &S,
) -> Result<(Header, Vec<u8>), StoreError> {
    let config = bincode::config::standard();
    let body = bincode::serde::encode_to_vec(state, config)?;
    let mut header = Header {
        schema: SCHEMA_VERSION,
        reducer: reducer.to_owned(),
        chain_id,
        block,
        block_hash,
        timestamp,
        checksum: B256::ZERO,
    };
    header.checksum = checksum(&header, &body)?;
    let encoded = bincode::serde::encode_to_vec(&header, config)?;
    let mut bytes = Vec::with_capacity(4 + encoded.len() + body.len());
    bytes.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&encoded);
    bytes.extend_from_slice(&body);
    Ok((header, bytes))
}

/// Reads a snapshot written by `reducer`. Schema, reducer version and checksum are checked, in that
/// order, before the body is decoded. Nothing of the file is trusted before the checksum, so the header is
/// decoded within a size limit: a corrupt length inside it is an error, not an allocation.
pub fn read<S: DeserializeOwned>(path: &Path, reducer: &str) -> Result<(Header, S), StoreError> {
    decode_checked(&fs::read(path)?, reducer, false)
}

/// [`read`] over bytes already in memory: a snapshot file that was kept compressed and has been
/// decompressed.
pub fn decode<S: DeserializeOwned>(bytes: &[u8], reducer: &str) -> Result<(Header, S), StoreError> {
    decode_checked(bytes, reducer, false)
}

/// Reads a snapshot written by any build of the same reducer but for the part of its string before the first
/// `+` (the crate version; whatever tags the dapp adds follow it): that part changes
/// with releases that leave the encoding and the meaning of the state alone. A string with no `+` has no
/// such part and is compatible with nothing. Everything else is checked as [`read`] does, and the header is
/// returned as written (its `reducer` names the writer).
pub fn read_compatible<S: DeserializeOwned>(
    path: &Path,
    reducer: &str,
) -> Result<(Header, S), StoreError> {
    decode_checked(&fs::read(path)?, reducer, true)
}

/// [`read_compatible`] over bytes already in memory, as [`decode`] is [`read`] over them.
pub fn decode_compatible<S: DeserializeOwned>(
    bytes: &[u8],
    reducer: &str,
) -> Result<(Header, S), StoreError> {
    decode_checked(bytes, reducer, true)
}

/// What a reducer string says after its first `+`.
fn encoding(reducer: &str) -> Option<&str> {
    reducer.split_once('+').map(|(_, rest)| rest)
}

/// Whether [`read_compatible`] reads a snapshot written by `found` when it is asked for `reducer`, which a header
/// alone can tell: both strings have the same part after the first `+`, and have one.
#[must_use]
pub fn is_compatible(found: &str, reducer: &str) -> bool {
    encoding(found).is_some() && encoding(found) == encoding(reducer)
}

/// How many bytes from the start of a snapshot hold its header: what [`peek_header`] needs.
pub const HEADER_PREFIX: usize = 4 + MAX_HEADER_LEN;

/// The header at the front of `bytes`, which may be only a prefix of the file (at least the header's bytes,
/// at most [`HEADER_PREFIX`] of them are read), and the bytes after it. Nothing is checked but that the
/// header decodes and has this schema.
fn split(bytes: &[u8]) -> Result<(Header, &[u8]), StoreError> {
    let cut = || StoreError::Decode("file is cut short".to_owned());
    let (len, rest) = bytes.split_first_chunk::<4>().ok_or_else(cut)?;
    let len = u32::from_le_bytes(*len) as usize;
    if len > MAX_HEADER_LEN {
        return Err(StoreError::Decode(format!(
            "header of {len} bytes, at most {MAX_HEADER_LEN}"
        )));
    }
    let (encoded, body) = rest.split_at_checked(len).ok_or_else(cut)?;
    let (header, _): (Header, usize) = bincode::serde::decode_from_slice(
        encoded,
        bincode::config::standard().with_limit::<MAX_HEADER_LEN>(),
    )?;
    if header.schema != SCHEMA_VERSION {
        return Err(StoreError::Schema {
            found: header.schema,
        });
    }
    Ok((header, body))
}

/// The header of a snapshot from the first [`HEADER_PREFIX`] bytes of its file (or fewer, if the file is
/// shorter), with the schema checked and nothing else: not the checksum, which covers the body. For a caller
/// that wants to know whose snapshot it is before it reads the rest, or whether it exists at all.
pub fn peek_header(prefix: &[u8]) -> Result<Header, StoreError> {
    Ok(split(prefix)?.0)
}

fn decode_checked<S: DeserializeOwned>(
    bytes: &[u8],
    reducer: &str,
    compatible: bool,
) -> Result<(Header, S), StoreError> {
    let config = bincode::config::standard();
    let (mut header, body) = split(bytes)?;
    let same = if compatible {
        is_compatible(&header.reducer, reducer)
    } else {
        header.reducer == reducer
    };
    if !same {
        return Err(StoreError::Reducer {
            found: header.reducer,
            expected: reducer.to_owned(),
        });
    }
    let claimed = std::mem::take(&mut header.checksum);
    if checksum(&header, body)? != claimed {
        return Err(StoreError::Checksum);
    }
    header.checksum = claimed;
    let (state, used): (S, usize) = bincode::serde::decode_from_slice(body, config)?;
    if used != body.len() {
        return Err(StoreError::Decode("bytes left after the state".to_owned()));
    }
    Ok((header, state))
}

#[cfg(test)]
mod tests {
    use super::{
        HEADER_PREFIX, StoreError, decode, decode_compatible, encode, peek_header, read,
        read_compatible, write, write_steps,
    };

    /// A reducer string with no `+` has no crate-version part to ignore: `read_compatible` does not read
    /// such a file under any other string, whether that has a `+` or not.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn read_compatible_needs_a_plus_in_both_strings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.snap");
        write(&path, "a", 1, 2, Default::default(), 3, &[7u32, 8]).unwrap();
        assert_eq!(read::<[u32; 2]>(&path, "a").unwrap().1, [7, 8]);
        for other in ["b", "a+x"] {
            let error = read_compatible::<[u32; 2]>(&path, other).unwrap_err();
            assert!(
                matches!(&error, StoreError::Reducer { found, expected } if found == "a" && expected == other),
                "{error}"
            );
        }
    }

    /// The bytes twin applies the rule of `read_compatible`, and `decode` the exact one.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn decode_compatible_reads_another_crate_version_of_the_same_encoding() {
        let (_, bytes) = encode("0.1.0+x", 1, 2, Default::default(), 3, &[7u32, 8]).unwrap();
        assert_eq!(
            decode_compatible::<[u32; 2]>(&bytes, "0.2.0+x").unwrap().1,
            [7, 8]
        );
        for refused in [
            decode_compatible::<[u32; 2]>(&bytes, "0.1.0+y"),
            decode::<[u32; 2]>(&bytes, "0.2.0+x"),
        ] {
            assert!(matches!(refused, Err(StoreError::Reducer { .. })));
        }
    }

    /// The rule `read_compatible` applies is one function, which a header read can ask without the file's body.
    #[test]
    fn is_compatible_is_the_rule_read_compatible_applies() {
        assert!(super::is_compatible("0.1.0+x+y", "0.2.0+x+y"));
        assert!(!super::is_compatible("0.1.0+x", "0.1.0+y"));
        assert!(
            !super::is_compatible("a", "a"),
            "no `+`, no part to compare"
        );
        assert!(!super::is_compatible("a+x", "a"));
    }

    /// The header is read from the front of the bytes alone: a file cut after it, or the first
    /// `HEADER_PREFIX` bytes of a longer one, names its writer without its body.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_header_is_read_from_a_prefix_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.snap");
        let header = write(
            &path,
            "r+x",
            1,
            2,
            Default::default(),
            3,
            &vec![7u8; 10_000],
        )
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(
            peek_header(&bytes[..bytes.len().min(HEADER_PREFIX)]).unwrap(),
            header
        );
        assert!(matches!(
            peek_header(&bytes[..10]),
            Err(StoreError::Decode(_))
        ));
    }

    /// A rename is not durable until its directory is synced: the file is made whole and synced first, the
    /// rename comes next and the directory sync is the last step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_write_syncs_the_file_then_renames_then_syncs_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut steps = Vec::new();
        write_steps(&dir.path().join("a.snap"), b"bytes", &mut |step| {
            steps.push(step);
        })
        .unwrap();
        assert_eq!(
            steps,
            ["create", "write", "sync_file", "rename", "sync_dir"]
        );
        assert_eq!(std::fs::read(dir.path().join("a.snap")).unwrap(), b"bytes");
    }

    /// Another container's process 1 left, or is writing, a temporary file of the name this one would take:
    /// the write takes the next name and leaves that file as it is.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_write_does_not_use_a_temporary_file_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.snap");
        let from = super::TMP_COUNT.load(super::Relaxed);
        let taken: Vec<_> = (from..from + 50)
            .map(|n| {
                dir.path()
                    .join(format!("a.snap.{}-{n}.tmp", std::process::id()))
            })
            .collect();
        for t in &taken {
            std::fs::write(t, b"theirs").unwrap();
        }
        crate::write_atomic(&path, b"mine").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
        assert!(taken.iter().all(|t| std::fs::read(t).unwrap() == b"theirs"));
    }
}
