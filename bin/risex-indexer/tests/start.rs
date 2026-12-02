//! Choosing where a run starts: the indexer's own snapshot, or what the event log can reach.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{fs, path::Path};

use alloy::{
    primitives::{B256, Log, U256},
    sol_types::SolEvent,
};
use common::{ALICE, CM, TOKEN, state};
use rise_history::{Coverage, add_anchor, apply_block, record_stop};
use rise_log::{LoggedBlock, Meta, OpenSegment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::DepositedCollateral;
use risex_dapp::Risex;
use risex_indexer::{
    import::{Next, start_or_import},
    start::{StartFrom, choose_start, find_start},
};
use risex_state::state::State;

/// Block `number`: one deposit of ALICE, of an amount that depends on the number.
fn block(number: u64) -> Block {
    let event = DepositedCollateral {
        payer: ALICE,
        receiver: ALICE,
        token: TOKEN,
        amount: U256::from(number * 1_000),
    };
    Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: vec![TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(0x40),
            from: ALICE,
            first_log_index: 0,
            logs: vec![Log {
                address: CM,
                data: event.encode_log_data(),
            }],
        }],
    }
}

fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    }
}

/// Seals blocks `first..=last` as a segment of the log in `dir`.
fn log(dir: &Path, first: u64, last: u64) {
    let mut open = OpenSegment::open(dir, &meta()).unwrap();
    for number in first..=last {
        open.append(&LoggedBlock::from_block(&block(number), &meta().tracked))
            .unwrap();
    }
    open.seal(3).unwrap();
}

/// The state after blocks `first..=last` applied to `state()`.
fn replayed(first: u64, last: u64) -> State {
    let mut risex = Risex::new(state());
    for number in first..=last {
        assert!(apply_block(&mut risex, &block(number), None).is_none());
    }
    risex.state
}

/// Writes `state` as the snapshot of `number` at `path`.
fn snapshot(path: &Path, number: u64, state: &State) {
    let b = block(number);
    rise_store::write(
        path,
        &risex_state::reducer_version(),
        4153,
        number,
        b.hash,
        b.timestamp,
        state,
    )
    .unwrap();
}

/// A log directory holding blocks 101 to 120 and the anchor at 100.
fn history() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    log(dir.path(), 101, 120);
    let anchor = dir.path().join("anchor.snap");
    snapshot(&anchor, 100, &state());
    add_anchor::<Risex>(dir.path(), &anchor).unwrap();
    dir
}

/// A log directory holding blocks 101 to 120 in its open segment alone, with the anchor at 100. The writer makes
/// `segments` before the open segment, so no run leaves a log like this one: it was damaged by hand.
fn open_only() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
    for number in 101..=120 {
        open.append(&LoggedBlock::from_block(&block(number), &meta().tracked))
            .unwrap();
    }
    drop(open);
    fs::remove_dir(dir.path().join(rise_log::SEGMENTS_DIR)).unwrap();
    let anchor = dir.path().join("anchor.snap");
    snapshot(&anchor, 100, &state());
    add_anchor::<Risex>(dir.path(), &anchor).unwrap();
    dir
}

fn anchors(dir: &Path) -> Vec<u64> {
    Coverage::load(dir).unwrap().anchors().to_vec()
}

#[test]
fn with_only_an_own_snapshot_it_is_taken_and_becomes_an_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let (own, log) = (dir.path().join("own.snap"), dir.path().join("log"));
    snapshot(&own, 105, &replayed(101, 105));
    let start = choose_start(Some(&own), Some(&log)).unwrap();
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (105, StartFrom::Own, 0)
    );
    assert_eq!(start.state, replayed(101, 105));
    assert_eq!(anchors(&log), [105]);
}

#[test]
fn with_no_log_the_own_snapshot_is_taken_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &replayed(101, 105));
    let start = choose_start(Some(&own), None).unwrap();
    assert_eq!((start.header.block, start.from), (105, StartFrom::Own));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn history_ahead_of_the_own_snapshot_is_taken() {
    let dir = history();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &replayed(101, 105));
    let start = choose_start(Some(&own), Some(dir.path())).unwrap();
    // The replay continues from the own snapshot: 15 blocks, not the 20 since the anchor.
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 15)
    );
    assert_eq!(start.header.block_hash, block(120).hash);
    assert_eq!(start.header.timestamp, block(120).timestamp);
    assert_eq!(start.header.chain_id, 4153);
    assert_eq!(start.state, replayed(101, 120));
    // The own snapshot is inside a range: the log reproduces it, so it is not kept as an anchor.
    assert_eq!(anchors(dir.path()), [100]);
}

#[test]
fn history_alone_starts_from_the_end_of_the_log() {
    let dir = history();
    let start = choose_start(None, Some(dir.path())).unwrap();
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 20)
    );
    assert_eq!(start.state, replayed(101, 120));
}

#[test]
fn an_own_snapshot_at_the_logs_end_is_taken_and_needs_no_anchor() {
    let dir = history();
    let own = dir.path().join("own.snap");
    snapshot(&own, 120, &replayed(101, 120));
    let start = choose_start(Some(&own), Some(dir.path())).unwrap();
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::Own, 0)
    );
    assert_eq!(anchors(dir.path()), [100]);
}

#[test]
fn an_own_snapshot_past_the_logs_end_is_taken_and_becomes_an_anchor() {
    let dir = history();
    let own = dir.path().join("own.snap");
    snapshot(&own, 130, &replayed(101, 130));
    let start = choose_start(Some(&own), Some(dir.path())).unwrap();
    assert_eq!((start.header.block, start.from), (130, StartFrom::Own));
    assert_eq!(anchors(dir.path()), [100, 130]);
}

#[test]
fn an_own_snapshot_after_a_gap_is_taken_and_becomes_an_anchor() {
    let dir = tempfile::tempdir().unwrap();
    log(dir.path(), 101, 110);
    log(dir.path(), 115, 120);
    let anchor = dir.path().join("anchor.snap");
    snapshot(&anchor, 100, &state());
    add_anchor::<Risex>(dir.path(), &anchor).unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 118, &replayed(101, 118));
    let start = choose_start(Some(&own), Some(dir.path())).unwrap();
    assert_eq!((start.header.block, start.from), (118, StartFrom::Own));
    assert_eq!(anchors(dir.path()), [100, 118]);
}

#[test]
fn an_own_snapshot_older_than_history_and_outside_every_range_is_not_used() {
    let dir = history();
    let own = dir.path().join("own.snap");
    snapshot(&own, 50, &state());
    let start = choose_start(Some(&own), Some(dir.path())).unwrap();
    assert_eq!((start.header.block, start.from), (120, StartFrom::History));
    assert_eq!(anchors(dir.path()), [100]);
}

#[test]
fn nothing_to_start_from_says_to_import() {
    let dir = tempfile::tempdir().unwrap();
    let error = choose_start(None, None).unwrap_err().to_string();
    assert!(error.contains("risex-audit bootstrap"), "{error}");
    // Nor does a log with no anchor, or an own snapshot that is not there.
    log(dir.path(), 101, 110);
    let error = choose_start(Some(&dir.path().join("none.snap")), Some(dir.path()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("risex-audit bootstrap"), "{error}");
}

/// A snapshot of another reducer is whole, and a build that means something else by a state cannot use it: the start
/// fails naming both reducers, as an error `serve` tells from damage (`Unusable`) and imports again on. A
/// snapshot that is only damaged is not that, and neither is an old one beside a log that cannot be read.
#[test]
fn a_snapshot_of_another_reducer_is_refused_naming_both_and_is_not_damage() {
    use rise_engine::start::Unusable;
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    let other = "0.1.0+contracts-v0.1.31+state-5";
    let b = block(100);
    rise_store::write(&own, other, 4153, 100, b.hash, b.timestamp, &state()).unwrap();
    let error = choose_start(Some(&own), None).unwrap_err();
    let named = error.downcast_ref::<Unusable>().unwrap();
    assert!(matches!(named, Unusable::Reducer { found, .. } if found == other));
    let message = error.to_string();
    assert!(
        message.contains("state-5")
            && message.contains(&format!("state-{}", risex_state::STATE_REVISION))
            && message.contains("risex-audit bootstrap"),
        "{message}"
    );
    // `find_start` still says there is none, so `run --import` imports over it as it did.
    assert!(find_start(Some(&own), None).unwrap().is_none());
    assert!(
        find_start(Some(&dir.path().join("none.snap")), None)
            .unwrap()
            .is_none()
    );

    fs::write(&own, b"junk").unwrap();
    let error = choose_start(Some(&own), None).unwrap_err();
    assert!(error.downcast_ref::<Unusable>().is_none(), "{error}");

    // Beside a log that is damaged the old snapshot is not what stops the start: the log is.
    let log = history();
    let segment = fs::read_dir(log.path().join("segments"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(segment, b"damaged").unwrap();
    rise_store::write(&own, other, 4153, 100, b.hash, b.timestamp, &state()).unwrap();
    let error = choose_start(Some(&own), Some(log.path())).unwrap_err();
    assert!(error.downcast_ref::<Unusable>().is_none(), "{error}");
}

#[test]
fn an_own_snapshot_that_does_not_read_is_set_aside_when_history_reaches() {
    let dir = history();
    let own = dir.path().join("own.snap");
    fs::write(&own, b"junk").unwrap();
    let start = choose_start(Some(&own), Some(dir.path())).unwrap();
    assert_eq!((start.header.block, start.from), (120, StartFrom::History));
}

#[test]
fn a_stop_is_not_replayed_through() {
    let dir = history();
    record_stop(dir.path(), 112, "a reducer error").unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &replayed(101, 105));
    let start = choose_start(Some(&own), Some(dir.path())).unwrap();
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (111, StartFrom::History, 6)
    );
    assert_eq!(start.state, replayed(101, 111));
}

#[test]
fn a_damaged_log_does_not_keep_an_own_snapshot_from_starting() {
    let dir = history();
    // A sealed segment that is not what its name says.
    let segments = dir.path().join("segments");
    let name = fs::read_dir(&segments)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(&name, b"damaged").unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &replayed(101, 105));
    let start = choose_start(Some(&own), Some(dir.path())).unwrap();
    assert_eq!((start.header.block, start.from), (105, StartFrom::Own));
}

#[test]
fn find_start_with_nothing_on_disk_is_none() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        risex_indexer::start::find_start(None, None)
            .unwrap()
            .is_none()
    );
    // Nor does a log with no anchor, or an own snapshot that is not there.
    log(dir.path(), 101, 110);
    let found =
        risex_indexer::start::find_start(Some(&dir.path().join("none.snap")), Some(dir.path()));
    assert!(found.unwrap().is_none());
}

/// A directory is a log once the writer has opened it, by its `segments` directory or its open segment
/// (`rise_log::is_log`): the start reads one that holds only the open segment, and `--import` does not import over it.
#[test]
fn a_log_holding_only_its_open_segment_is_not_a_new_log() {
    let dir = open_only();
    let found = find_start(None, Some(dir.path())).unwrap();
    let Next::Start(start) = start_or_import(found, true) else {
        panic!("`--import` imports over a log whose open segment the start can read");
    };
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 20)
    );
    assert_eq!(start.state, replayed(101, 120));
}

/// A log directory that cannot be looked at is the disk's error, and is not a new log that a start may import over.
#[test]
fn a_log_directory_that_cannot_be_looked_at_is_an_error_and_not_a_new_log() {
    let dir = tempfile::tempdir().unwrap();
    let segments = rise_log::SEGMENTS_DIR;
    // A link to itself: looking at `segments` fails with ELOOP, which is not "not found".
    std::os::unix::fs::symlink(segments, dir.path().join(segments)).unwrap();
    let error = find_start(None, Some(dir.path())).unwrap_err().to_string();
    assert!(error.contains("nothing to start from"), "{error}");
    assert!(
        error.contains("the log:") && error.contains(segments),
        "{error}"
    );
}

#[test]
fn find_start_with_a_broken_log_and_no_snapshot_is_an_error() {
    let dir = history();
    let segments = dir.path().join("segments");
    let name = fs::read_dir(&segments)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(&name, b"damaged").unwrap();
    let error = risex_indexer::start::find_start(None, Some(dir.path()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("nothing to start from"), "{error}");
    assert!(error.contains("the log:"), "{error}");
}
