//! The snapshot file: one reducer [`State`] as of the end of one block.
//!
//! Layout: a `u32` little-endian header length, the bincode [`Header`], the bincode body (the state). The
//! header carries the keccak of itself, encoded with a zero checksum, followed by the body bytes. Not
//! compressed: the mainnet state is small.
//!
//! File I/O and nothing else: the snapshot, the durable write the other files of a data directory use, and the
//! lock a writer holds on them.

use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

mod lock;

pub use lock::{FileLock, LockError};

use alloy::primitives::{B256, Keccak256};
use risex_state::state::State;
use serde::{Deserialize, Serialize};

/// Version of the file layout and of the state's encoding.
pub const SCHEMA_VERSION: u32 = 2;

/// The longest header `read` decodes, bytes. A real one is under 200: the cap keeps a corrupt length from
/// being trusted.
const MAX_HEADER_LEN: usize = 4096;

/// The contracts tag the reducer implements: the newest of [`REDUCED_TAGS`].
pub const CONTRACTS_TAG: &str = "v0.1.31";

/// Every contracts label the reducer reduces, oldest first. v0.1.31 adds events and changes no event v0.1.30
/// emits, so one reducer covers both with no per-block rule switch (`docs/audit/2026-11-release-v0.1.31.md`).
pub const REDUCED_TAGS: [&str; 2] = ["v0.1.30", "v0.1.31"];

/// What a snapshot holds and what wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    /// [`SCHEMA_VERSION`] of the writer.
    pub schema: u32,
    /// [`reducer_version`] of the writer.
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
    #[error("snapshot of reducer {found}, this binary is {}", reducer_version())]
    Reducer {
        /// The file's reducer version.
        found: String,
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

/// The reducer this binary links: the `risex-state` crate version, the contracts tag it implements and the
/// revision of its state.
pub fn reducer_version() -> String {
    format!(
        "{}+contracts-{CONTRACTS_TAG}+state-{}",
        risex_state::VERSION,
        risex_state::STATE_REVISION
    )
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

/// Writes `state` as the snapshot of `block`. The file appears at `path` whole or not at all: it is
/// written to `path` + `.tmp` and renamed.
pub fn write(
    path: &Path,
    chain_id: u64,
    block: u64,
    block_hash: B256,
    timestamp: u64,
    state: &State,
) -> Result<Header, StoreError> {
    let (header, bytes) = encode(chain_id, block, block_hash, timestamp, state)?;
    write_atomic(path, &bytes)?;
    Ok(header)
}

/// Writes `bytes` to `path` whole or not at all, and durably: to `path` + `.tmp`, synced, renamed, and the
/// directory synced, since a rename is not on disk until its directory is.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_steps(path, bytes, &mut |_| {})
}

/// [`write_atomic`], telling `step` what it has done after each step, for a test to see the order.
fn write_steps(path: &Path, bytes: &[u8], step: &mut dyn FnMut(&'static str)) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut file = File::create(&tmp)?;
    step("create");
    file.write_all(bytes)?;
    step("write");
    file.sync_all()?;
    step("sync_file");
    fs::rename(&tmp, path)?;
    step("rename");
    sync_dir(
        path.parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    step("sync_dir");
    Ok(())
}

/// Makes what was created, renamed or removed in `dir` durable.
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// The bytes of the snapshot file of `state` as of `block`, and its header: what [`write()`] puts on disk,
/// for a caller that keeps the file another way (compressed, say). [`decode`] reads it back.
pub fn encode(
    chain_id: u64,
    block: u64,
    block_hash: B256,
    timestamp: u64,
    state: &State,
) -> Result<(Header, Vec<u8>), StoreError> {
    let config = bincode::config::standard();
    let body = bincode::serde::encode_to_vec(state, config)?;
    let mut header = Header {
        schema: SCHEMA_VERSION,
        reducer: reducer_version(),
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

/// Reads a snapshot written by this exact build. Schema, reducer version and checksum are checked, in that
/// order, before the body is decoded. Nothing of the file is trusted before the checksum, so the header is
/// decoded within a size limit: a corrupt length inside it is an error, not an allocation.
pub fn read(path: &Path) -> Result<(Header, State), StoreError> {
    decode_checked(&fs::read(path)?, false)
}

/// [`read`] over bytes already in memory: a snapshot file that was kept compressed and has been
/// decompressed.
pub fn decode(bytes: &[u8]) -> Result<(Header, State), StoreError> {
    decode_checked(bytes, false)
}

/// Reads a snapshot written by any build of the same contracts tag and state revision: the crate version
/// in front of the reducer string may differ, since it changes with releases that leave the encoding and
/// the meaning of the state alone. Everything else is checked as [`read`] does, and the header is returned
/// as written (its `reducer` names the writer).
pub fn read_compatible(path: &Path) -> Result<(Header, State), StoreError> {
    decode_checked(&fs::read(path)?, true)
}

/// What a reducer string says after the crate version: the contracts tag and the state revision.
fn encoding(reducer: &str) -> Option<&str> {
    reducer.split_once('+').map(|(_, rest)| rest)
}

fn decode_checked(bytes: &[u8], compatible: bool) -> Result<(Header, State), StoreError> {
    let config = bincode::config::standard();
    let cut = || StoreError::Decode("file is cut short".to_owned());
    let (len, rest) = bytes.split_first_chunk::<4>().ok_or_else(cut)?;
    let len = u32::from_le_bytes(*len) as usize;
    if len > MAX_HEADER_LEN {
        return Err(StoreError::Decode(format!(
            "header of {len} bytes, at most {MAX_HEADER_LEN}"
        )));
    }
    let (encoded, body) = rest.split_at_checked(len).ok_or_else(cut)?;
    let (mut header, _): (Header, usize) =
        bincode::serde::decode_from_slice(encoded, config.with_limit::<MAX_HEADER_LEN>())?;
    if header.schema != SCHEMA_VERSION {
        return Err(StoreError::Schema {
            found: header.schema,
        });
    }
    let current = reducer_version();
    let same = if compatible {
        encoding(&header.reducer) == encoding(&current)
    } else {
        header.reducer == current
    };
    if !same {
        return Err(StoreError::Reducer {
            found: header.reducer,
        });
    }
    let claimed = std::mem::take(&mut header.checksum);
    if checksum(&header, body)? != claimed {
        return Err(StoreError::Checksum);
    }
    header.checksum = claimed;
    let (state, used): (State, usize) = bincode::serde::decode_from_slice(body, config)?;
    if used != body.len() {
        return Err(StoreError::Decode("bytes left after the state".to_owned()));
    }
    Ok((header, state))
}

#[cfg(test)]
mod tests {
    use super::write_steps;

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
}
