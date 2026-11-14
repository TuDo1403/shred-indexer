//! Anchors and history snapshots on disk.
#![allow(missing_docs, clippy::unwrap_used)]

mod common;

use std::fs;

use alloy::primitives::B256;
use common::{block, snapshot, start};
use risex_history::{HistoryError, add_anchor, anchors_dir, snapshots_dir, write_snapshot};

#[test]
fn an_anchor_is_copied_under_its_block() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.snap");
    snapshot(&src, 100, &start());
    let log = dir.path().join("log");
    assert_eq!(add_anchor(&log, &src).unwrap(), 100);
    let kept = anchors_dir(&log).join("100.snap");
    assert_eq!(fs::read(&kept).unwrap(), fs::read(&src).unwrap());
    // Adding it again is a no-op; nothing else is in the directory.
    assert_eq!(add_anchor(&log, &src).unwrap(), 100);
    assert_eq!(fs::read_dir(anchors_dir(&log)).unwrap().count(), 1);
}

#[test]
fn a_second_anchor_at_the_same_block_with_other_content_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = (dir.path().join("a.snap"), dir.path().join("b.snap"));
    snapshot(&first, 100, &start());
    let mut other = start();
    other.begin_block(5);
    snapshot(&second, 100, &other);
    let log = dir.path().join("log");
    add_anchor(&log, &first).unwrap();
    let error = add_anchor(&log, &second).unwrap_err();
    assert!(matches!(error, HistoryError::Anchor { .. }), "{error}");
    // The first stays as it was.
    assert_eq!(
        fs::read(anchors_dir(&log).join("100.snap")).unwrap(),
        fs::read(&first).unwrap()
    );
}

/// The snapshot at `path` as another reducer build would have written it: `reducer` in the header and the
/// checksum made over that header, as the store makes it.
fn rewritten_by(path: &std::path::Path, reducer: &str) {
    let config = bincode::config::standard();
    let bytes = fs::read(path).unwrap();
    let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    let (mut header, _): (risex_store::Header, usize) =
        bincode::serde::decode_from_slice(&bytes[4..4 + len], config).unwrap();
    let body = &bytes[4 + len..];
    header.reducer = reducer.to_owned();
    header.checksum = B256::ZERO;
    let mut hashed = bincode::serde::encode_to_vec(&header, config).unwrap();
    hashed.extend(body);
    header.checksum = alloy::primitives::keccak256(&hashed);
    let header = bincode::serde::encode_to_vec(&header, config).unwrap();
    fs::write(
        path,
        [&(header.len() as u32).to_le_bytes(), &header[..], body].concat(),
    )
    .unwrap();
}

#[test]
fn an_anchor_of_another_state_revision_is_refused_naming_the_file_and_both_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("old.snap");
    snapshot(&src, 100, &start());
    rewritten_by(&src, "0.1.0+contracts-v0.1.30+state-3");
    let log = dir.path().join("log");
    let error = add_anchor(&log, &src).unwrap_err();
    let HistoryError::Anchor { path, why } = &error else {
        panic!("{error}")
    };
    assert_eq!(path, &src);
    assert!(why.contains("state-3") && why.contains("+state-4"), "{why}");
    assert!(!anchors_dir(&log).join("100.snap").exists());
}

#[test]
fn an_anchor_of_another_crate_version_of_the_same_revision_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("older.snap");
    snapshot(&src, 100, &start());
    let current = risex_store::reducer_version();
    let (_, encoding) = current.split_once('+').unwrap();
    rewritten_by(&src, &format!("0.0.1+{encoding}"));
    let log = dir.path().join("log");
    assert_eq!(add_anchor(&log, &src).unwrap(), 100);
}

#[test]
fn a_file_that_is_not_a_snapshot_is_not_an_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("junk.snap");
    fs::write(&src, b"junk").unwrap();
    let log = dir.path().join("log");
    assert!(matches!(
        add_anchor(&log, &src),
        Err(HistoryError::Anchor { .. })
    ));
}

#[test]
fn a_history_snapshot_is_written_whole_under_its_block_and_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let b = block(120, &[]);
    let path = write_snapshot(dir.path(), 4153, (120, b.hash, b.timestamp), &start()).unwrap();
    assert_eq!(path, snapshots_dir(dir.path()).join("120.snap.zst"));
    let names: Vec<_> = fs::read_dir(snapshots_dir(dir.path()))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["120.snap.zst"]);
    let raw = zstd::decode_all(&fs::read(&path).unwrap()[..]).unwrap();
    let (header, state) = risex_store::decode(&raw).unwrap();
    assert_eq!((header.block, header.block_hash), (120, b.hash));
    assert_eq!(state, start());
}
