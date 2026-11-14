//! The files beside the log: anchors, history snapshots and the stops in `coverage.json`.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use alloy::primitives::B256;
use risex_state::state::State;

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

/// Writes `bytes` to `path` whole or not at all: to a temporary name, synced, then renamed.
fn write_whole(path: &Path, bytes: &[u8]) -> Result<(), HistoryError> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut file = fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Keeps `snapshot`, a state imported from the chain, as the anchor of its block in the log directory
/// `dir`, and returns that block. Any build of the same contracts tag and state revision may have written
/// it; another revision is refused, naming the file and both revisions. A second anchor at a block that
/// has one is refused unless it is the same bytes: an anchor is never rewritten.
pub fn add_anchor(dir: &Path, snapshot: &Path) -> Result<u64, HistoryError> {
    let refused = |why: String| HistoryError::Anchor {
        path: snapshot.to_path_buf(),
        why,
    };
    let bytes = fs::read(snapshot)?;
    let (header, _) = risex_store::read_compatible(snapshot).map_err(|e| refused(e.to_string()))?;
    let kept = anchors_dir(dir).join(format!("{}.snap", header.block));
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
    fs::create_dir_all(anchors_dir(dir))?;
    write_whole(&kept, &bytes)?;
    Ok(header.block)
}

/// zstd level of a history snapshot. Written once an hour off the live loop and read by replays: a middle
/// level keeps both short.
const SNAPSHOT_LEVEL: i32 = 3;

/// Writes `state` as the history snapshot of `block` (number, hash, timestamp): the `risex-store` file,
/// compressed, at `snapshots/<block>.snap.zst`, whole or not at all.
pub fn write_snapshot(
    dir: &Path,
    chain_id: u64,
    (block, hash, timestamp): (u64, B256, u64),
    state: &State,
) -> Result<PathBuf, HistoryError> {
    let snapshots = snapshots_dir(dir);
    fs::create_dir_all(&snapshots)?;
    // The store writes files; the file is read back once and compressed.
    let raw = snapshots.join(format!("{block}.snap.raw"));
    risex_store::write(&raw, chain_id, block, hash, timestamp, state)?;
    let compressed = zstd::encode_all(&fs::read(&raw)?[..], SNAPSHOT_LEVEL)?;
    fs::remove_file(&raw)?;
    let path = snapshots.join(format!("{block}.snap.zst"));
    write_whole(&path, &compressed)?;
    Ok(path)
}

/// Records that state could not be carried through `block`, so that it ends at `block - 1`. The first cause
/// recorded for a block stays. `coverage.json` is replaced whole; one that does not parse is an error and
/// is left as it is.
pub fn record_stop(dir: &Path, block: u64, cause: &str) -> Result<(), HistoryError> {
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

/// The marker a checked fill leaves: for each anchor, the block of the last snapshot it wrote. It is
/// read to say where a checked fill may resume; a marker that is missing or does not parse gives none, and
/// the fill starts again from the anchor, which is slower and never skips a block that was not checked.
pub(crate) fn read_checked(dir: &Path) -> BTreeMap<u64, u64> {
    fs::read(snapshots_dir(dir).join("checked.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Sets the marker of `anchor` to `block`, keeping the others.
pub(crate) fn write_checked(dir: &Path, anchor: u64, block: u64) -> Result<(), HistoryError> {
    let mut marks = read_checked(dir);
    marks.insert(anchor, block);
    let bytes = serde_json::to_vec_pretty(&marks).map_err(|error| HistoryError::Coverage {
        path: snapshots_dir(dir).join("checked.json"),
        why: error.to_string(),
    })?;
    fs::create_dir_all(snapshots_dir(dir))?;
    write_whole(&snapshots_dir(dir).join("checked.json"), &bytes)
}
