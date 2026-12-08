//! The engine on a toy reducer: what a fill leaves, and which start a query takes.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::collections::BTreeMap;

use common::{RELEASE, anchor, anchor_of_another_reducer, history, log_dir};
use rise_history::{CheckVerdict, History, HistoryError, StateRange, snapshot_blocks};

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

/// A caller that asked `range_for` first hands the range on: the answer is `state_at`'s. A range that does not answer
/// the query is refused, whichever way it is wrong: a block past its end or before its anchor, or a transaction of its
/// anchor.
#[test]
fn a_query_in_the_range_the_caller_asked_for_answers_as_state_at_does() {
    let dir = log_dir(100, 250);
    let history = history(dir.path());
    let range = history.range_for(240, None).unwrap();
    // The first replays from the anchor, and keeps the state it reached: the second finds it.
    let handed = history.state_at_in(range, 240, None).unwrap();
    assert_eq!((handed.state, handed.from, handed.block), (140, 100, 240));
    let asked = history.state_at(240, None).unwrap();
    assert_eq!((asked.state, asked.block), (handed.state, handed.block));
    for (block, tx_index) in [(251, None), (99, None), (100, Some(0))] {
        let refused = history.state_at_in(range, block, tx_index).unwrap_err();
        assert!(
            matches!(refused, HistoryError::NoState { .. }),
            "{block} {tx_index:?}: {refused}"
        );
    }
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

/// The ranges of anchors 100 and 200 over blocks 101..=250: the first's anchor is of another reducer, the second's is
/// this build's.
fn old_range_then_new() -> tempfile::TempDir {
    let dir = log_dir(100, 250);
    anchor_of_another_reducer(dir.path(), 100);
    anchor(dir.path(), 200);
    dir
}

/// A range whose anchor another reducer wrote has no state for this build, and no fill can change that: it is set
/// aside, and the ranges after it are filled.
#[test]
fn a_fill_sets_aside_a_range_whose_anchor_another_reducer_wrote_and_fills_the_next() {
    let dir = old_range_then_new();
    assert_eq!(history(dir.path()).fill_snapshots(50).unwrap(), 1);
    assert_eq!(snapshot_blocks(dir.path()), [250]);
}

#[test]
fn a_checked_fill_sets_aside_a_range_whose_anchor_another_reducer_wrote_and_checks_the_next() {
    let dir = old_range_then_new();
    let report = history(dir.path())
        .fill_snapshots_with(50, &mut |_, _| CheckVerdict::Ok)
        .unwrap();
    assert_eq!((report.written, report.blocks_replayed), (1, 50));
    assert_eq!(snapshot_blocks(dir.path()), [250]);
}

/// A damaged anchor is an error, but it is the fill's last word: the ranges after it are filled first.
#[test]
fn a_fill_returns_a_damaged_anchors_error_after_it_has_filled_the_ranges_after_it() {
    for checked in [false, true] {
        let dir = log_dir(100, 250);
        std::fs::write(dir.path().join("anchors/100.snap"), b"junk").unwrap();
        anchor(dir.path(), 200);
        let history = history(dir.path());
        let error = if checked {
            history
                .fill_snapshots_with(50, &mut |_, _| CheckVerdict::Ok)
                .unwrap_err()
        } else {
            history.fill_snapshots(50).unwrap_err()
        };
        assert!(matches!(error, HistoryError::Anchor { .. }), "{error}");
        assert_eq!(snapshot_blocks(dir.path()), [250], "checked: {checked}");
    }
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

/// The split asks the header alone: another reducer's anchor is not read, and what is damaged or missing is
/// still held, for the read to say why not.
#[test]
fn an_anchor_is_read_by_this_build_unless_its_header_says_another_reducer_wrote_it() {
    let dir = old_range_then_new();
    std::fs::write(dir.path().join("anchors/300.snap"), b"junk").unwrap();
    std::fs::write(dir.path().join("anchors/400.snap"), b"junk").unwrap();
    let history = history(dir.path());
    std::fs::remove_file(dir.path().join("anchors/400.snap")).unwrap();
    let (held, set_aside) = history.held_and_set_aside();
    let anchors = |ranges: Vec<StateRange>| ranges.iter().map(|r| r.anchor).collect::<Vec<_>>();
    assert_eq!(anchors(set_aside), [100], "another reducer's");
    assert_eq!(
        anchors(held),
        [200, 300, 400],
        "this build's, damaged (the read says so) and missing"
    );
}

/// The ranges are split by their anchors' headers: another reducer's is set aside, and one that is damaged is held, for
/// a query in it to say why it cannot be read.
#[test]
fn the_ranges_this_build_has_state_in_are_told_from_those_it_sets_aside() {
    let dir = old_range_then_new();
    std::fs::write(dir.path().join("anchors/300.snap"), b"junk").unwrap();
    let (held, set_aside) = history(dir.path()).held_and_set_aside();
    let range = |anchor, last| StateRange { anchor, last };
    assert_eq!(set_aside, [range(100, 199)]);
    assert_eq!(held, [range(200, 250), range(300, 300)]);
}

/// A copy of another reducer's anchor under another block's name is damage in the listing as in a query: it is
/// listed, and the query says why it is refused.
#[test]
fn a_misnamed_anchor_is_damage_in_the_listing_and_the_query_alike() {
    let dir = log_dir(100, 250);
    anchor_of_another_reducer(dir.path(), 100);
    std::fs::copy(
        dir.path().join("anchors/100.snap"),
        dir.path().join("anchors/150.snap"),
    )
    .unwrap();
    let history = history(dir.path());
    let (held, set_aside) = history.held_and_set_aside();
    let anchors = |ranges: Vec<StateRange>| ranges.iter().map(|r| r.anchor).collect::<Vec<_>>();
    assert_eq!(anchors(set_aside), [100], "another reducer's");
    assert_eq!(anchors(held), [150], "misnamed: damage, which is listed");
    let error = history.state_at(160, Some(0)).unwrap_err();
    assert!(error.other_reducer().is_none(), "{error}");
}

/// A state handed in is this build's: it serves inside a range whose anchor another reducer wrote, where nothing else
/// does (the start's own snapshot is offered so).
#[test]
fn an_offered_state_serves_in_a_range_whose_anchor_another_reducer_wrote() {
    let dir = old_range_then_new();
    let history = history(dir.path());
    let header = rise_store::Header {
        schema: rise_store::SCHEMA_VERSION,
        reducer: "0.1.0+toy".to_owned(),
        chain_id: 1,
        block: 120,
        block_hash: Default::default(),
        timestamp: 0,
        checksum: Default::default(),
    };
    assert!(history.state_at(130, None).is_err());
    history.offer(&header, &20u64);
    let at = history.state_at(130, None).unwrap();
    assert_eq!((at.from, at.replayed, at.state), (120, 10, 30));
}

/// A checked fill that goes on past a damaged anchor records the stops of the ranges after it, which no report carries
/// once it returns the error: the error names them, as `Aborted` does.
#[test]
fn a_checked_fill_that_fails_on_an_anchor_names_the_stops_it_recorded_after_it() {
    let dir = log_dir(100, 250);
    std::fs::write(dir.path().join("anchors/100.snap"), b"junk").unwrap();
    anchor(dir.path(), 200);
    let error = history(dir.path())
        .fill_snapshots_with(50, &mut |_, block| {
            if block.number == 230 {
                CheckVerdict::Stop("the check said so".to_owned())
            } else {
                CheckVerdict::Ok
            }
        })
        .unwrap_err();
    let text = error.to_string();
    assert!(text.contains("anchors/100.snap"), "{text}");
    assert!(
        text.contains("stops this fill recorded: block 230: the check said so"),
        "{text}"
    );
}
