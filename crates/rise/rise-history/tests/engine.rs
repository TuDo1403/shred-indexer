//! The engine on a toy reducer: what a fill leaves, and which start a query takes.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::collections::BTreeMap;

use common::{RELEASE, anchor, history, log_dir};
use rise_history::{CheckVerdict, History};

/// Anchor to the block of its marker, whichever build wrote it.
fn checked_marks(dir: &std::path::Path) -> BTreeMap<u64, u64> {
    let marks: BTreeMap<u64, serde_json::Value> =
        serde_json::from_slice(&std::fs::read(dir.join("snapshots/checked.json")).unwrap())
            .unwrap();
    marks
        .into_iter()
        .map(|(anchor, mark)| (anchor, mark["block"].as_u64().unwrap()))
        .collect()
}

/// The live run writes a snapshot at every multiple, so a checked fill finds them all there. It still checked
/// the blocks and replaced them, and its marker is where it ended: the next one starts there.
#[test]
fn a_checked_fill_over_existing_snapshots_moves_its_marker_to_the_last_multiple() {
    let dir = log_dir(100, 250);
    history(dir.path()).fill_snapshots(50).unwrap();
    let report = history(dir.path())
        .fill_snapshots_with(50, &mut |_, _| CheckVerdict::Ok)
        .unwrap();
    assert_eq!(report.blocks_replayed, 150);
    assert_eq!(checked_marks(dir.path()), BTreeMap::from([(100, 250)]));
    // The next one has nothing left to replay.
    let report = history(dir.path())
        .fill_snapshots_with(50, &mut |_, _| CheckVerdict::Ok)
        .unwrap();
    assert_eq!(report.blocks_replayed, 0);
}

/// A release changes the build, and the unchecked fill the operator runs after it rewrites the snapshot the
/// old marker names. The marker is of the old build, so the next checked fill checks again from the anchor.
#[test]
fn a_marker_of_another_build_is_not_resumed_from() {
    let dir = log_dir(100, 250);
    history(dir.path()).fill_snapshots(50).unwrap();
    history(dir.path())
        .fill_snapshots_with(50, &mut |_, _| CheckVerdict::Ok)
        .unwrap();
    RELEASE.set(2);
    anchor(dir.path(), 100);
    history(dir.path()).fill_snapshots(50).unwrap();
    let report = history(dir.path())
        .fill_snapshots_with(50, &mut |_, _| CheckVerdict::Ok)
        .unwrap();
    assert_eq!(report.blocks_replayed, 150);
    // It marks its own work, and the next one resumes.
    let report = history(dir.path())
        .fill_snapshots_with(50, &mut |_, _| CheckVerdict::Ok)
        .unwrap();
    assert_eq!(report.blocks_replayed, 0);
}

/// An anchor file whose header is of another block than its name is not the start for the range its name
/// gives: the state would be that of the other block.
#[test]
fn an_anchor_whose_header_is_of_another_block_is_refused() {
    let dir = log_dir(100, 250);
    std::fs::copy(
        dir.path().join("anchors/100.snap"),
        dir.path().join("anchors/150.snap"),
    )
    .unwrap();
    let error = history(dir.path()).state_at(160, Some(0)).unwrap_err();
    assert!(error.to_string().contains("150"), "{error}");
}

/// A fill takes a snapshot that is there for current without decoding it: only its header is read.
#[test]
fn a_fill_does_not_decode_the_snapshots_it_finds() {
    let dir = log_dir(100, 250);
    history(dir.path()).fill_snapshots(50).unwrap();
    let path = dir.path().join("snapshots/150.snap.zst");
    let mut bytes = std::fs::read(&path).unwrap();
    // The body of the frame is damaged, its header is not: a decode fails, a header read does not.
    let at = bytes.len() - 6;
    bytes[at] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(history(dir.path()).fill_snapshots(50).unwrap(), 0);
}

/// After a release the snapshots on disk name the old build: a query does not use them, and is right.
#[test]
fn a_query_after_a_release_replays_from_the_anchor() {
    let dir = log_dir(100, 250);
    history(dir.path()).fill_snapshots(50).unwrap();
    RELEASE.set(2);
    anchor(dir.path(), 100);
    let at = history(dir.path()).state_at(240, None).unwrap();
    assert_eq!((at.state, at.from), (140, 100));
}

/// A query with a transaction keeps the state before its block, so the next one in the block replays one block.
#[test]
fn a_transaction_query_keeps_the_state_before_its_block() {
    let dir = log_dir(100, 250);
    let history = history(dir.path());
    let first = history.state_at(240, Some(0)).unwrap();
    assert_eq!((first.state, first.from, first.replayed), (140, 100, 140));
    let second = history.state_at(240, Some(0)).unwrap();
    assert_eq!((second.state, second.from, second.replayed), (140, 239, 1));
}

#[test]
fn a_history_made_from_a_reader_is_the_one_open_makes() {
    let dir = log_dir(100, 250);
    let made = History::<common::Toy>::with_reader(
        dir.path(),
        rise_log::Reader::open(dir.path()).unwrap(),
        &[common::LABEL],
    )
    .unwrap();
    assert_eq!(made.state_ranges(), history(dir.path()).state_ranges());
    assert_eq!(made.state_at(240, None).unwrap().state, 140);
}

/// The history exposes the misnamed files of the log it opened, for the caller that opens once to warn of; a
/// standing loop that opens it every pass (the index builder) says each file once.
#[test]
fn the_history_exposes_the_misnamed_files_and_a_loop_that_reopens_says_each_once() {
    let dir = log_dir(100, 250);
    assert!(history(dir.path()).misnamed().is_empty());
    let stray = dir.path().join("segments/0101-0200.rxl");
    std::fs::copy(dir.path().join("segments/101-200.rxl"), &stray).unwrap();
    let misnamed = history(dir.path()).misnamed().to_vec();
    assert_eq!(misnamed, [(stray, "101-200.rxl".to_string())]);
    let warned: usize = (0..3)
        .map(|_| rise_log::warn_misnamed(history(dir.path()).misnamed()))
        .sum();
    assert_eq!(warned, 1);
}
