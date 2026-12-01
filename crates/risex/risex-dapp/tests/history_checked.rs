//! `History::fill_snapshots_with`: a replay that calls a check after every block it applies.
#![allow(missing_docs, clippy::unwrap_used)]

mod history_common;

use std::fs;

use history_common::{INDEXES, block, history, log_these, snapshot, start};
use rise_history::{
    CheckVerdict, Coverage, HistoryError, Stop, add_anchor, apply_block, snapshots_dir,
};
use rise_source::Block;
use risex_dapp::{Risex, history::open};
use risex_state::state::State;

fn replayed(first: u64, last: u64) -> State {
    let mut risex = Risex::new(start());
    for number in first..=last {
        assert!(apply_block(&mut risex, &block(number, &INDEXES), None).is_none());
    }
    risex.state
}

/// A log of blocks 101..=200 with two anchors: block 100 and block 150 (the state the first one reaches).
fn two_ranges() -> tempfile::TempDir {
    let dir = history(101, 200);
    let anchor = dir.path().join("second.snap");
    snapshot(&anchor, 150, &replayed(101, 150));
    add_anchor::<Risex>(dir.path(), &anchor).unwrap();
    dir
}

fn snapshot_names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(snapshots_dir(dir))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".snap.zst"))
        .collect();
    names.sort();
    names
}

#[test]
fn the_check_sees_every_replayed_block_in_order() {
    let dir = history(101, 160);
    let mut seen = Vec::new();
    let report = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |risex: &Risex, block: &Block| {
            // The reducer handed over is the one after the block.
            assert_eq!(risex.state.now(), block.timestamp);
            seen.push(block.number);
            CheckVerdict::Ok
        })
        .unwrap();
    assert_eq!(seen, (101..=160).collect::<Vec<_>>());
    assert_eq!((report.written, report.blocks_replayed), (6, 60));
    assert!(report.stops.is_empty());
}

#[test]
fn a_failed_check_records_a_stop_and_writes_nothing_past_it() {
    let dir = two_ranges();
    let report = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, block: &Block| {
            if block.number == 125 {
                CheckVerdict::Stop("market 7 grid".to_owned())
            } else {
                CheckVerdict::Ok
            }
        })
        .unwrap();
    assert_eq!(
        report.stops,
        [Stop {
            block: 125,
            cause: "market 7 grid".into()
        }]
    );
    let reopened = open(dir.path()).unwrap();
    let ranges = reopened.state_ranges();
    assert_eq!((ranges[0].anchor, ranges[0].last), (100, 124));
    assert_eq!(Coverage::load(dir.path()).unwrap().stops(), report.stops);
    // 110 and 120 before the stop; nothing at or past 125 in the first range; the second range is filled.
    assert_eq!(
        snapshot_names(dir.path()),
        [
            "110.snap.zst",
            "120.snap.zst",
            "160.snap.zst",
            "170.snap.zst",
            "180.snap.zst",
            "190.snap.zst",
            "200.snap.zst"
        ]
    );
    assert_eq!(report.written, 7);
}

#[test]
fn an_aborted_check_ends_the_fill_and_records_no_stop() {
    let dir = two_ranges();
    let error = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, block: &Block| {
            if block.number == 125 {
                CheckVerdict::Abort("node down".to_owned())
            } else {
                CheckVerdict::Ok
            }
        })
        .unwrap_err();
    assert!(
        matches!(error, HistoryError::Aborted { block: 125, ref why, .. } if why == "node down"),
        "{error}"
    );
    // No stop: the range still runs to its end, and the second range was not reached. What was written before
    // the abort stays.
    assert!(Coverage::load(dir.path()).unwrap().stops().is_empty());
    assert_eq!(open(dir.path()).unwrap().state_ranges()[0].last, 149);
    assert_eq!(snapshot_names(dir.path()), ["110.snap.zst", "120.snap.zst"]);
    // The next fill, with a check that answers, starts from the snapshot at 120 and checks the aborted block again.
    let mut seen = Vec::new();
    let report = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, block: &Block| {
            seen.push(block.number);
            CheckVerdict::Ok
        })
        .unwrap();
    assert_eq!(
        seen,
        (121..=149).chain(151..=200).collect::<Vec<_>>(),
        "the aborted block 125 is checked again"
    );
    assert_eq!(report.written, 7);
    assert_eq!(snapshot_names(dir.path()).len(), 9);
}

/// A stop recorded in range 1 is not lost when range 2 aborts: it is in the error, and in the coverage file.
#[test]
fn an_abort_carries_the_stops_its_fill_recorded_before_it() {
    let dir = two_ranges();
    let error = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, block: &Block| match block.number {
            125 => CheckVerdict::Stop("market 7 grid".to_owned()),
            175 => CheckVerdict::Abort("node down".to_owned()),
            _ => CheckVerdict::Ok,
        })
        .unwrap_err();
    assert!(
        matches!(error, HistoryError::Aborted { block: 175, .. }),
        "{error}"
    );
    let HistoryError::Aborted { stops, .. } = &error else {
        unreachable!("{error}")
    };
    assert_eq!(
        stops,
        &[Stop {
            block: 125,
            cause: "market 7 grid".into()
        }]
    );
    assert!(error.to_string().contains("market 7 grid"), "{error}");
    assert_eq!(&Coverage::load(dir.path()).unwrap().stops(), stops);
}

#[test]
fn a_reducer_error_does_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let mut blocks: Vec<_> = (101..=140).map(|n| block(n, &INDEXES)).collect();
    blocks[24].txs[1].logs = vec![history_common::deposit(
        alloy::primitives::Address::repeat_byte(0xbb),
        5,
    )]; // block 125
    log_these(dir.path(), &blocks);
    let anchor = dir.path().join("start.snap");
    snapshot(&anchor, 100, &start());
    add_anchor::<Risex>(dir.path(), &anchor).unwrap();
    let report = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, _: &Block| CheckVerdict::Ok)
        .unwrap();
    assert_eq!(report.stops.len(), 1);
    assert_eq!(report.stops[0].block, 125);
    assert_eq!(open(dir.path()).unwrap().state_ranges()[0].last, 124);
    assert_eq!(snapshot_names(dir.path()), ["110.snap.zst", "120.snap.zst"]);
}

#[test]
fn fill_snapshots_is_unchanged() {
    let (a, b) = (history(101, 160), history(101, 160));
    assert_eq!(open(a.path()).unwrap().fill_snapshots(10).unwrap(), 6);
    open(b.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, _: &Block| CheckVerdict::Ok)
        .unwrap();
    // The same snapshot files either way; only the checked fill leaves its marker.
    assert_eq!(snapshot_names(a.path()), snapshot_names(b.path()));
    for name in snapshot_names(a.path()) {
        assert_eq!(
            fs::read(snapshots_dir(a.path()).join(&name)).unwrap(),
            fs::read(snapshots_dir(b.path()).join(&name)).unwrap(),
            "{name}"
        );
    }
    assert!(!snapshots_dir(a.path()).join("checked.json").exists());
    assert!(snapshots_dir(b.path()).join("checked.json").exists());
}

#[test]
fn an_unchecked_snapshot_does_not_shorten_a_checked_fill() {
    let dir = history(101, 160);
    open(dir.path()).unwrap().fill_snapshots(10).unwrap();
    let mut seen = Vec::new();
    let report = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, block: &Block| {
            seen.push(block.number);
            CheckVerdict::Ok
        })
        .unwrap();
    // Every block is checked, though every snapshot is there, and the checked fill writes its own over each.
    assert_eq!(seen, (101..=160).collect::<Vec<_>>());
    assert_eq!((report.written, report.blocks_replayed), (6, 60));
}

#[test]
fn a_checked_fill_resumes_where_it_stopped() {
    let dir = history(101, 160);
    let first = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, block: &Block| {
            if block.number == 137 {
                CheckVerdict::Stop("x".to_owned())
            } else {
                CheckVerdict::Ok
            }
        })
        .unwrap();
    assert_eq!((first.written, first.blocks_replayed), (3, 37));
    // The snapshot at 130 is where the check had reached; the second call starts after it and ends at the
    // block before the stop.
    let mut seen = Vec::new();
    let second = open(dir.path())
        .unwrap()
        .fill_snapshots_with(10, &mut |_: &Risex, block: &Block| {
            seen.push(block.number);
            CheckVerdict::Ok
        })
        .unwrap();
    assert_eq!(seen, (131..=136).collect::<Vec<_>>());
    assert_eq!((second.written, second.blocks_replayed), (0, 6));
}
