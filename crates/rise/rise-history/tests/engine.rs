//! The engine on a toy reducer: what a fill leaves, and which start a query takes.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::collections::BTreeMap;

use common::{RELEASE, anchor, anchor_of_another_reducer, history, log_dir};
use rise_history::{CheckVerdict, History, HistoryError};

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

/// What `state_at` says of block 150 over the anchor at 100, which `spoil` has made as it likes.
fn why_not(spoil: impl FnOnce(&std::path::Path)) -> HistoryError {
    let dir = log_dir(100, 250);
    spoil(dir.path());
    history(dir.path()).state_at(150, None).unwrap_err()
}

/// Another reducer's anchor is told from damage by the store's own refusal, which the error carries: a walker that
/// sets the range aside must not set aside a range whose anchor is damaged.
#[test]
fn only_an_anchor_another_reducer_wrote_is_another_reducers() {
    let other = why_not(|dir| anchor_of_another_reducer(dir, 100));
    assert!(other.other_reducer().is_some(), "{other}");

    for what in [
        "a checksum",
        "a file cut short",
        "not a snapshot",
        "a disk error",
    ] {
        let error = why_not(|dir| {
            let path = dir.join("anchors/100.snap");
            let mut bytes = std::fs::read(&path).unwrap();
            match what {
                "a checksum" => *bytes.last_mut().unwrap() ^= 0xff,
                "a file cut short" => bytes.truncate(8),
                "not a snapshot" => bytes = b"junk".to_vec(),
                _ => {
                    std::fs::remove_file(&path).unwrap();
                    std::fs::create_dir(&path).unwrap();
                }
            }
            if path.is_file() {
                std::fs::write(&path, bytes).unwrap();
            }
        });
        assert!(
            matches!(error, HistoryError::Anchor { .. }),
            "{what}: {error}"
        );
        assert!(error.other_reducer().is_none(), "{what}: {error}");
    }

    // A header of another block is the log's refusal, not the store's, whoever wrote the file.
    let dir = log_dir(100, 250);
    std::fs::copy(
        dir.path().join("anchors/100.snap"),
        dir.path().join("anchors/150.snap"),
    )
    .unwrap();
    let copied = history(dir.path()).state_at(160, Some(0)).unwrap_err();
    assert!(copied.other_reducer().is_none(), "{copied}");

    // Nothing but the store's refusal of a reducer is one, wherever it surfaces.
    let refused = rise_store::StoreError::Reducer {
        found: "a".to_owned(),
        expected: "b".to_owned(),
    };
    assert!(HistoryError::Store(refused).other_reducer().is_some());
    assert!(
        HistoryError::Store(rise_store::StoreError::Checksum)
            .other_reducer()
            .is_none()
    );
}

/// The header names the block before the state is read: a copy under another block's name, with its state
/// damaged, is refused for its block and not for a checksum it fails after all of it was read.
#[test]
fn an_anchor_whose_header_is_of_another_block_is_refused_before_its_state_is_read() {
    let dir = log_dir(100, 250);
    let copy = dir.path().join("anchors/150.snap");
    std::fs::copy(dir.path().join("anchors/100.snap"), &copy).unwrap();
    let mut bytes = std::fs::read(&copy).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&copy, bytes).unwrap();
    let error = history(dir.path()).state_at(160, Some(0)).unwrap_err();
    assert!(
        error.to_string().contains("its header is of block 100"),
        "{error}"
    );
}
