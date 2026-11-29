//! The files beside the log: anchors, history snapshots and the stops in `coverage.json`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use alloy::primitives::B256;
use rise_plugin::Dapp;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{
    HistoryError,
    coverage::{Coverage, Stop, write_stops},
};

/// Where the anchors of the log in `dir` are kept.
pub fn anchors_dir(dir: &Path) -> PathBuf {
    dir.join("anchors")
}

/// Where the history snapshots of the log in `dir` are kept.
pub fn snapshots_dir(dir: &Path) -> PathBuf {
    dir.join("snapshots")
}

/// The file name of the anchor of `block`.
pub(crate) fn anchor_name(block: u64) -> String {
    format!("{block}.snap")
}

/// The anchor of `block` in the log directory `dir`. Every reader and writer of an anchor names the file here.
pub fn anchor_path(dir: &Path, block: u64) -> PathBuf {
    anchors_dir(dir).join(anchor_name(block))
}

/// The block a file name is of, given the name without its suffix: only the number [`anchor_path`] and
/// [`snapshot_path`] write. `007` and `+7` parse as 7 but are not the name of block 7's file, so a caller that
/// sizes or reads what is listed never looks for a file that is not there.
fn canonical_block(stem: &str) -> Option<u64> {
    let block: u64 = stem.parse().ok()?;
    (stem == block.to_string()).then_some(block)
}

/// The block an anchor's file name is of, `None` for any other name (a temporary file, a foreign one, a
/// number written another way than [`anchor_path`] does).
pub(crate) fn anchor_block(name: &str) -> Option<u64> {
    canonical_block(name.strip_suffix(".snap")?)
}

/// The block a `.snap` name reads as however its number is written (`007.snap` reads as 7): a file someone meant
/// as that block's anchor, which is not one unless the name is [`anchor_name`]'s.
pub(crate) fn claimed_anchor(name: &str) -> Option<u64> {
    name.strip_suffix(".snap")?.parse().ok()
}

/// The history snapshot of `block` in the log directory `dir`. Every reader and writer of one names the file here.
pub fn snapshot_path(dir: &Path, block: u64) -> PathBuf {
    snapshots_dir(dir).join(format!("{block}.snap.zst"))
}

/// The blocks that have a history snapshot file in `dir`, ascending: the files are counted by name, not read. Only
/// the name [`snapshot_path`] gives a block counts. A snapshot only shortens a replay, so a directory or an entry that
/// cannot be read is said and the rest listed, not an error; no directory is no snapshot, and not said.
pub fn snapshot_blocks(dir: &Path) -> Vec<u64> {
    let path = snapshots_dir(dir);
    let entries = match fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn!(path = %path.display(), %error, "the history snapshots cannot be listed");
            }
            return Vec::new();
        }
    };
    let mut blocks = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => blocks.extend(
                entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_suffix(".snap.zst"))
                    .and_then(canonical_block),
            ),
            Err(error) => {
                warn!(path = %path.display(), %error, "a history snapshot entry cannot be read");
            }
        }
    }
    blocks.sort_unstable();
    blocks
}

/// The lock around a load and a rewrite of `coverage.json` or `checked.json`: the live run, a replay and an
/// audit fill may each write them, and a rewrite from a stale load would drop the other's stop or marker.
/// Held for the rewrite only, so a writer waits for milliseconds.
fn lock(dir: &Path) -> Result<rise_store::FileLock, HistoryError> {
    rise_store::FileLock::wait(&dir.join("history.lock"))
        .map_err(|e| HistoryError::Io(std::io::Error::other(e)))
}

/// Writes `bytes` to `path` whole or not at all, durably (see [`rise_store::write_atomic`], which also makes the directory).
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> Result<(), HistoryError> {
    Ok(rise_store::write_atomic(path, bytes)?)
}

/// Keeps `snapshot`, a state imported from the chain, as the anchor of its block in the log directory
/// `dir`, and returns that block. Any build of the same contracts tag and state revision may have written
/// it; another revision is refused, naming the file and both revisions. A second anchor at a block that
/// has one is refused unless it is the same bytes: an anchor is never rewritten. The whole state is decoded
/// though only the header is kept, which is what finds bytes left after the state.
pub fn add_anchor<D: Dapp>(dir: &Path, snapshot: &Path) -> Result<u64, HistoryError> {
    let refused = |why: String| HistoryError::Anchor {
        path: snapshot.to_path_buf(),
        why,
    };
    let bytes = fs::read(snapshot)?;
    let (header, _) = rise_store::read_compatible::<D::State>(snapshot, &D::reducer_version())
        .map_err(|e| refused(e.to_string()))?;
    let kept = anchor_path(dir, header.block);
    match fs::read(&kept) {
        Ok(existing) if existing == bytes => return Ok(header.block),
        Ok(_) => {
            return Err(refused(format!(
                "block {} already has a different anchor, {}",
                header.block,
                kept.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    write_whole(&kept, &bytes)?;
    Ok(header.block)
}

/// zstd level of a history snapshot. Written once an hour off the live loop and read by replays: a middle
/// level keeps both short.
const SNAPSHOT_LEVEL: i32 = 3;

/// Writes `state` as the history snapshot of `block` (number, hash, timestamp), written by the reducer
/// build `reducer`: the `rise-store` file, compressed, at `snapshots/<block>.snap.zst`, whole or not at all.
pub fn write_snapshot<S: Serialize>(
    dir: &Path,
    reducer: &str,
    chain_id: u64,
    (block, hash, timestamp): (u64, B256, u64),
    state: &S,
) -> Result<PathBuf, HistoryError> {
    let (_, bytes) = rise_store::encode(reducer, chain_id, block, hash, timestamp, state)?;
    let path = snapshot_path(dir, block);
    write_whole(&path, &zstd::encode_all(&bytes[..], SNAPSHOT_LEVEL)?)?;
    Ok(path)
}

/// Records that state could not be carried through `block`, so that it ends at `block - 1`. The first cause
/// recorded for a block stays. `coverage.json` is replaced whole; one that does not parse is an error and
/// is left as it is.
pub fn record_stop(dir: &Path, block: u64, cause: &str) -> Result<(), HistoryError> {
    let _held = lock(dir)?;
    let coverage = Coverage::load(dir)?;
    if coverage.has_stop(block) {
        return Ok(());
    }
    write_stops(
        dir,
        &coverage.with_stop(Stop {
            block,
            cause: cause.to_owned(),
        }),
    )
}

/// What the marker of one anchor says: the checked fill of `reducer` wrote its snapshot at `block` last.
#[derive(Serialize, Deserialize)]
struct Mark {
    block: u64,
    reducer: String,
}

fn read_marks(dir: &Path) -> BTreeMap<u64, Mark> {
    let path = snapshots_dir(dir).join("checked.json");
    // No file (or none readable) is no marker, as before any checked fill; one that is there and does not
    // parse is said, since it restarts a long fill.
    let Ok(bytes) = fs::read(&path) else {
        return BTreeMap::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        warn!(path = %path.display(), %error, "the checked-fill marker does not parse: starting from the anchor");
        BTreeMap::new()
    })
}

/// The marker a checked fill leaves: for each anchor, the block of the last snapshot it wrote. It is
/// read to say where a checked fill may resume, so only marks of the build `reducer` count: the unchecked
/// fill after a release rewrites the snapshot an older build's mark names, and resuming there would never
/// check the blocks before it under this build. A marker that is missing, does not parse or is of another
/// build gives none, and the fill starts again from the anchor, which is slower and never skips a block that
/// was not checked.
pub(crate) fn read_checked(dir: &Path, reducer: &str) -> BTreeMap<u64, u64> {
    read_marks(dir)
        .into_iter()
        .filter(|(_, mark)| mark.reducer == reducer)
        .map(|(anchor, mark)| (anchor, mark.block))
        .collect()
}

/// Sets the marker of `anchor` to `block`, written by `reducer`, keeping the others.
pub(crate) fn write_checked(
    dir: &Path,
    anchor: u64,
    reducer: &str,
    block: u64,
) -> Result<(), HistoryError> {
    let _held = lock(dir)?;
    let mut marks = read_marks(dir);
    marks.insert(
        anchor,
        Mark {
            block,
            reducer: reducer.to_owned(),
        },
    );
    let bytes = serde_json::to_vec_pretty(&marks).map_err(|error| HistoryError::Coverage {
        path: snapshots_dir(dir).join("checked.json"),
        why: error.to_string(),
    })?;
    write_whole(&snapshots_dir(dir).join("checked.json"), &bytes)
}
