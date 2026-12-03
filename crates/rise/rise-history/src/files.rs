//! The files beside the log: anchors, history snapshots and the stops in `coverage.json`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use alloy::primitives::B256;
use rise_log::Misnamed;
use rise_plugin::Dapp;
use rise_store::StoreError;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{
    HistoryError,
    coverage::{Coverage, Stop, write_stops},
};

/// The directory of anchors in a log directory.
pub(crate) const ANCHORS: &str = "anchors";

/// Where the anchors of the log in `dir` are kept.
pub fn anchors_dir(dir: &Path) -> PathBuf {
    dir.join(ANCHORS)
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

/// The block a snapshot's file name is of, given the name without its suffix: only the number [`snapshot_path`]
/// writes. `007` and `+7` parse as 7 but are not the name of block 7's file, so a caller that sizes or reads what is
/// listed never looks for a file that is not there.
fn canonical_block(stem: &str) -> Option<u64> {
    let block: u64 = stem.parse().ok()?;
    (stem == block.to_string()).then_some(block)
}

/// The block a `.snap` name reads as however its number is written (`007.snap` reads as 7), and whether the name is
/// the one [`anchor_name`] gives: only then is it that block's anchor. `None` for any other name (a temporary file, a
/// foreign one).
pub(crate) fn anchor_file(name: &str) -> Option<(u64, bool)> {
    let block: u64 = name.strip_suffix(".snap")?.parse().ok()?;
    Some((block, anchor_name(block) == name))
}

/// The blocks of the anchors in `dir`, ascending, listed from `anchors/` and nothing else: the files are the truth. An
/// anchor is only a file named as [`anchor_path`] names it: `007.snap` is not block 7's, and is said of by
/// [`rise_log::warn_misnamed`] (once per process). No directory is no anchor.
///
/// # Errors
/// The directory or an entry of it cannot be read.
pub fn anchor_blocks(dir: &Path) -> Result<Vec<u64>, HistoryError> {
    let (mut anchors, mut strays) = (Vec::new(), Vec::new());
    match fs::read_dir(anchors_dir(dir)) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                match anchor_file(name) {
                    Some((block, true)) => anchors.push(block),
                    Some((block, false)) => strays.push((block, entry.path())),
                    // Temporary files and anything else foreign are not anchors, and not said.
                    None => {}
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    anchors.sort_unstable();
    // A file named for a block another way than the writer does is no anchor and is not read. If the anchor of that
    // block is listed too, the stray is not needed; if not, the ranges that start at that block have no start. Said by
    // the process once, however often the anchors are listed.
    let misnamed: Vec<_> = strays
        .into_iter()
        .map(|(block, path)| Misnamed {
            path,
            right: anchor_name(block),
            held: anchors.binary_search(&block).is_ok(),
        })
        .collect();
    rise_log::warn_misnamed(ANCHORS, &misnamed);
    Ok(anchors)
}

/// The history snapshot of `block` in the log directory `dir`. Every reader and writer of one names the file here.
pub fn snapshot_path(dir: &Path, block: u64) -> PathBuf {
    snapshots_dir(dir).join(format!("{block}.snap.zst"))
}

/// Whether `path` has not been said of yet in this process. `snapshot_blocks` runs in every `state_at`, so a
/// directory that stays unreadable is said once, not once per query.
fn first_say(path: &Path) -> bool {
    static SAID: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
    said.insert(path.to_path_buf())
}

/// The blocks that have a history snapshot file in `dir`, ascending: the files are counted by name, not read. Only
/// the name [`snapshot_path`] gives a block counts. A snapshot only shortens a replay, so a directory or an entry that
/// cannot be read is said (once per directory for the life of the process) and the rest listed, not an error; no
/// directory is no snapshot, and not said.
pub fn snapshot_blocks(dir: &Path) -> Vec<u64> {
    let path = snapshots_dir(dir);
    let entries = match fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound && first_say(&path) {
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
            Err(error) if first_say(&path) => {
                warn!(path = %path.display(), %error, "a history snapshot entry cannot be read");
            }
            Err(_) => {}
        }
    }
    blocks.sort_unstable();
    blocks
}

/// The lock around a load and a rewrite of `coverage.json` or `checked.json`. The live run, a replay and an audit
/// fill each hold the log directory's `LOCK` for their whole run, so no two of them write at once; this lock keeps
/// callers in one process apart (the pub [`record_stop`] from several threads), whose rewrite from a stale load
/// would drop the other's stop or marker. Held for the rewrite only, so a writer waits for milliseconds.
fn lock(dir: &Path) -> Result<rise_store::FileLock, HistoryError> {
    rise_store::FileLock::wait(&dir.join("history.lock"))
        .map_err(|e| HistoryError::Io(std::io::Error::other(e)))
}

/// Writes `bytes` to `path` whole or not at all, durably (see [`rise_store::write_atomic`], which also makes the
/// directory).
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> Result<(), HistoryError> {
    Ok(rise_store::write_atomic(path, bytes)?)
}

/// Keeps `snapshot`, a state imported from the chain, as the anchor of its block in the log directory
/// `dir`, and returns that block. Any build of the same contracts tag and state revision may have written
/// it; another revision is refused, naming the file and both revisions. A second anchor at a block that
/// has one is refused unless it is the same bytes: an anchor is never rewritten. The whole state is decoded
/// though only the header is kept, which is what finds bytes left after the state.
pub fn add_anchor<D: Dapp>(dir: &Path, snapshot: &Path) -> Result<u64, HistoryError> {
    let refused = |why: String, store| HistoryError::Anchor {
        path: snapshot.to_path_buf(),
        why,
        store,
    };
    let bytes = fs::read(snapshot)?;
    let (header, _) = rise_store::read_compatible::<D::State>(snapshot, &D::reducer_version())
        .map_err(|e| refused(String::new(), Some(e)))?;
    let kept = anchor_path(dir, header.block);
    match fs::read(&kept) {
        Ok(existing) if existing == bytes => return Ok(header.block),
        Ok(_) => {
            return Err(refused(
                format!(
                    "block {} already has a different anchor, {}",
                    header.block,
                    kept.display()
                ),
                None,
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    write_whole(&kept, &bytes)?;
    Ok(header.block)
}

/// zstd level of a history snapshot. Written off the live loop and read by replays: a middle level keeps both
/// short.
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

/// Where the marker of the log in `dir` is kept: the one place `checked.json` is named, as `coverage_path` names
/// `coverage.json`.
fn checked_path(dir: &Path) -> PathBuf {
    snapshots_dir(dir).join("checked.json")
}

fn read_marks(dir: &Path) -> BTreeMap<u64, Mark> {
    let path = checked_path(dir);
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
        path: checked_path(dir),
        why: error.to_string(),
    })?;
    write_whole(&checked_path(dir), &bytes)
}

/// The header at the front of `source`, from its first [`rise_store::HEADER_PREFIX`] bytes alone; `None` if it has
/// none, or the read failed, which loses nothing: a caller that reads the rest of the file says why it cannot be read,
/// and the fill rewrites a snapshot whose header it cannot read ([`crate::History::snapshot_is_current`]).
pub(crate) fn header_of(source: impl Read) -> Option<rise_store::Header> {
    let mut prefix = Vec::new();
    source
        .take(rise_store::HEADER_PREFIX as u64)
        .read_to_end(&mut prefix)
        .ok()?;
    rise_store::peek_header(&prefix).ok()
}

/// What the header of the anchor of block `anchor` in the log directory `dir` says is wrong with it, if it says: that
/// it is of another block (damage, whoever wrote the file), or that another reducer wrote it. A file that is missing or
/// has no header says nothing: the read of the whole file says why not. At most [`rise_store::HEADER_PREFIX`] bytes are
/// read.
pub(crate) fn refused_by_header<D: Dapp>(dir: &Path, anchor: u64) -> Option<HistoryError> {
    let path = anchor_path(dir, anchor);
    let header = fs::File::open(&path).ok().and_then(header_of)?;
    if header.block != anchor {
        return Some(HistoryError::Anchor {
            path,
            why: format!("its header is of block {}", header.block),
            store: None,
        });
    }
    let expected = D::reducer_version();
    if rise_store::is_compatible(&header.reducer, &expected) {
        return None;
    }
    let refusal = StoreError::Reducer {
        found: header.reducer,
        expected,
    };
    Some(HistoryError::Anchor {
        path,
        why: String::new(),
        store: Some(refusal),
    })
}

/// The refusal of the anchor of block `anchor` in `dir` when its header says another reducer wrote it, which no read
/// changes: its range has no state for this build, and nothing is looked into to find out (not the range's history
/// snapshots, and not the anchor's whole file). `None` for any other state of the anchor, damage included. The one
/// decision, asked on every route that reads a range's state, which is named by the route and not by its readers:
/// [`crate::History`]'s queries (the start of a state, the fills, the inexact pass, the state queries of the API and
/// of the audit tool, and the `replay` command, which opens a `History`), its listing
/// ([`crate::History::held_and_set_aside`]), and a dependent's own read of the newest anchor's registry (an index
/// builder's seed, and an audit of an index's address table).
pub fn other_reducers_refusal<D: Dapp>(dir: &Path, anchor: u64) -> Option<HistoryError> {
    refusal_or_damage(refused_by_header::<D>(dir, anchor)).ok()
}

/// What a header says of an anchor, told by who is refused: `Ok` with the refusal when another reducer wrote it, else
/// `Err` with what it says of damage, if anything, for a caller that goes on to read the anchor. The one place that
/// tells the two apart for headers.
pub(crate) fn refusal_or_damage(
    refusal: Option<HistoryError>,
) -> Result<HistoryError, Option<HistoryError>> {
    match refusal {
        Some(error) if error.other_reducer().is_some() => Ok(error),
        says => Err(says),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory that cannot be listed is said by the first `snapshot_blocks` and by no later one: after a call,
    /// `first_say` of it is false, and of a directory no call has met true once and then false.
    #[test]
    fn an_unreadable_snapshots_directory_is_said_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A file where the directory should be: `read_dir` fails with something other than not-found.
        fs::write(snapshots_dir(dir.path()), b"x").expect("write");
        assert!(snapshot_blocks(dir.path()).is_empty());
        assert!(snapshot_blocks(dir.path()).is_empty());
        assert!(!first_say(&snapshots_dir(dir.path())), "the call said it");
        let other = tempfile::tempdir().expect("tempdir");
        assert!(first_say(&snapshots_dir(other.path())));
        assert!(!first_say(&snapshots_dir(other.path())));
        // No directory at all is no snapshot and is not said: the first `first_say` of it is still true.
        let none = tempfile::tempdir().expect("tempdir");
        assert!(snapshot_blocks(none.path()).is_empty());
        assert!(first_say(&snapshots_dir(none.path())));
    }
}
