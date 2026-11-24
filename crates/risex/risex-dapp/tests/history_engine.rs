//! `History`: the state at a block or after a transaction, from an anchor, snapshots and the log.
#![allow(missing_docs, clippy::unwrap_used)]

mod history_common;

use std::fs;

use history_common::{
    INDEXES, TOKEN, USER, balance_after, block, history, log_blocks, log_these, rewritten_by, start,
};
use rise_log::LogError;
use risex_history::{History, HistoryError, add_anchor, apply_block, record_stop, snapshots_dir};
use risex_state::state::State;

/// The state after blocks `first..=last` applied to the fixture start by hand.
fn replayed(first: u64, last: u64) -> State {
    let mut state = start();
    for number in first..=last {
        assert!(apply_block(&mut state, &block(number, &INDEXES), None).is_empty());
    }
    state
}

#[test]
fn the_state_at_a_block_equals_a_replay_to_it() {
    let dir = history(101, 160);
    let at = History::open(dir.path())
        .unwrap()
        .state_at(130, None)
        .unwrap();
    assert_eq!(at.state, replayed(101, 130));
    assert_eq!(at.state.balance(TOKEN, USER), balance_after(101..131, None));
    let b = block(130, &[]);
    assert_eq!(
        (at.block, at.hash, at.timestamp),
        (130, b.hash, b.timestamp)
    );
    assert_eq!((at.tx_index, at.from, at.replayed), (None, 100, 30));
}

#[test]
fn the_state_at_a_transaction_then_the_rest_equals_the_block() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    let whole = history.state_at(130, None).unwrap().state;
    for upto in [0, 1, 2, 3, 4, 5, 6] {
        let at = history.state_at(130, Some(upto)).unwrap();
        assert_eq!(at.tx_index, Some(upto));
        let applied = INDEXES.iter().copied().filter(|&i| i <= upto).max();
        assert_eq!(
            at.state.balance(TOKEN, USER),
            balance_after(101..130, applied.map(|_| (130, upto))),
            "after transaction {upto}"
        );
        // The block's time is the block's, and the hash and time are the block's, not the one before.
        assert_eq!(at.state.now(), 1_130);
        assert_eq!((at.block, at.hash), (130, block(130, &[]).hash));
        // The rest, by hand and with no second block time, is the whole block.
        let mut rest = at.state;
        for tx in block(130, &INDEXES)
            .txs
            .iter()
            .filter(|tx| tx.tx_index > upto)
        {
            rest.apply_tx(&tx.logs);
        }
        assert_eq!(rest, whole, "the rest after transaction {upto}");
    }
}

#[test]
fn a_transaction_of_the_anchor_block_has_no_state() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    // The anchor is the end of block 100: there is no state before it to apply a part of it to.
    assert!(matches!(
        history.state_at(100, Some(0)),
        Err(HistoryError::NoState { block: 100, .. })
    ));
    let whole = history.state_at(100, None).unwrap();
    assert_eq!((whole.state, whole.from, whole.replayed), (start(), 100, 0));
}

#[test]
fn a_snapshot_shortens_the_replay_and_changes_nothing() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    let without = history.state_at(135, None).unwrap();
    assert_eq!((without.from, without.replayed), (100, 35));
    // 110, 120, 130, 140, 150, 160.
    assert_eq!(history.fill_snapshots(10).unwrap(), 6);
    let with = History::open(dir.path())
        .unwrap()
        .state_at(135, None)
        .unwrap();
    assert_eq!((with.from, with.replayed), (130, 5));
    assert_eq!(with.state, without.state);
    let at_snapshot = History::open(dir.path())
        .unwrap()
        .state_at(140, None)
        .unwrap();
    assert_eq!((at_snapshot.from, at_snapshot.replayed), (140, 0));
    assert_eq!(at_snapshot.state, replayed(101, 140));
    // A transaction is applied to the state before its block: the snapshot of 130 serves block 131, and
    // block 130 itself starts from 120.
    let tx = History::open(dir.path())
        .unwrap()
        .state_at(130, Some(2))
        .unwrap();
    assert_eq!((tx.from, tx.replayed), (120, 10));
    let tx = History::open(dir.path())
        .unwrap()
        .state_at(131, Some(2))
        .unwrap();
    assert_eq!((tx.from, tx.replayed), (130, 1));
}

#[test]
fn a_snapshot_of_another_build_is_skipped() {
    let dir = history(101, 160);
    History::open(dir.path())
        .unwrap()
        .fill_snapshots(10)
        .unwrap();
    // Make the snapshot of 130 one that another reducer release wrote.
    let path = snapshots_dir(dir.path()).join("130.snap.zst");
    let raw = zstd::decode_all(&fs::read(&path).unwrap()[..]).unwrap();
    let scratch = dir.path().join("scratch.snap");
    fs::write(&scratch, raw).unwrap();
    rewritten_by(&scratch, "0.0.1+contracts-v0.1.30+state-3");
    fs::write(
        &path,
        zstd::encode_all(&fs::read(&scratch).unwrap()[..], 3).unwrap(),
    )
    .unwrap();
    let at = History::open(dir.path())
        .unwrap()
        .state_at(135, None)
        .unwrap();
    // The newest one it can read is 120; the answer is the same.
    assert_eq!((at.from, at.replayed), (120, 15));
    assert_eq!(at.state, replayed(101, 135));
}

#[test]
fn a_damaged_snapshot_is_skipped() {
    let dir = history(101, 160);
    History::open(dir.path())
        .unwrap()
        .fill_snapshots(10)
        .unwrap();
    fs::write(snapshots_dir(dir.path()).join("130.snap.zst"), b"not zstd").unwrap();
    fs::write(
        snapshots_dir(dir.path()).join("120.snap.zst"),
        zstd::encode_all(&b"not a snapshot"[..], 3).unwrap(),
    )
    .unwrap();
    let at = History::open(dir.path())
        .unwrap()
        .state_at(135, None)
        .unwrap();
    assert_eq!((at.from, at.replayed), (110, 25));
    assert_eq!(at.state, replayed(101, 135));
}

#[test]
fn a_snapshot_under_another_blocks_name_is_not_trusted() {
    let dir = history(101, 160);
    History::open(dir.path())
        .unwrap()
        .fill_snapshots(10)
        .unwrap();
    let dir_s = snapshots_dir(dir.path());
    // The snapshot of 150 copied over the name of 130: its header says 150.
    fs::copy(dir_s.join("150.snap.zst"), dir_s.join("130.snap.zst")).unwrap();
    let at = History::open(dir.path())
        .unwrap()
        .state_at(135, None)
        .unwrap();
    assert_eq!((at.from, at.replayed), (120, 15));
    assert_eq!(at.state, replayed(101, 135));
}

#[test]
fn a_block_before_the_first_anchor_has_no_state() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    let error = history.state_at(99, None).unwrap_err();
    assert!(
        matches!(error, HistoryError::NoState { block: 99, .. }),
        "{error}"
    );
}

#[test]
fn a_gap_before_the_block_is_an_error_naming_the_first_missing_block() {
    let dir = tempfile::tempdir().unwrap();
    log_these(
        dir.path(),
        &(101..=110).map(|n| block(n, &INDEXES)).collect::<Vec<_>>(),
    );
    log_these(
        dir.path(),
        &(115..=160).map(|n| block(n, &INDEXES)).collect::<Vec<_>>(),
    );
    let anchor = dir.path().join("start.snap");
    history_common::snapshot(&anchor, 100, &start());
    add_anchor(dir.path(), &anchor).unwrap();
    let history = History::open(dir.path()).unwrap();
    // The block is in the log, after the gap: the state still cannot be reached.
    let error = history.state_at(120, None).unwrap_err();
    assert!(
        matches!(error, HistoryError::Log(LogError::Gap { block: 111 })),
        "{error}"
    );
    assert!(history.state_at(110, None).is_ok());
}

#[test]
fn a_block_the_log_has_not_reached_names_the_first_block_it_lacks() {
    let dir = history(101, 160);
    let error = History::open(dir.path())
        .unwrap()
        .state_at(200, None)
        .unwrap_err();
    assert!(
        matches!(error, HistoryError::Log(LogError::Gap { block: 161 })),
        "{error}"
    );
}

#[test]
fn a_block_past_a_stop_has_no_state() {
    let dir = history(101, 160);
    record_stop(dir.path(), 120, "market 7's grid was not confirmed").unwrap();
    let history = History::open(dir.path()).unwrap();
    assert!(history.state_at(119, None).is_ok());
    for block in [120, 121, 160] {
        let error = history.state_at(block, None).unwrap_err();
        assert!(
            matches!(&error, HistoryError::NoState { why, .. } if why.contains("120") && why.contains("grid")),
            "{error}"
        );
    }
    assert!(history.state_at(120, Some(0)).is_err());
}

#[test]
fn a_reducer_error_inside_a_range_is_an_error_not_a_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut blocks: Vec<_> = (101..=110).map(|n| block(n, &INDEXES)).collect();
    // Block 105's second transaction deposits for an account the registry does not know.
    blocks[4].txs[1].logs = vec![history_common::deposit(
        alloy::primitives::Address::repeat_byte(0xbb),
        5,
    )];
    log_these(dir.path(), &blocks);
    let anchor = dir.path().join("start.snap");
    history_common::snapshot(&anchor, 100, &start());
    add_anchor(dir.path(), &anchor).unwrap();
    let history = History::open(dir.path()).unwrap();
    assert!(history.state_at(104, None).is_ok());
    let error = history.state_at(108, None).unwrap_err();
    assert!(
        matches!(
            &error,
            HistoryError::Reducer {
                block: 105,
                tx_index: 2,
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn fill_snapshots_writes_one_per_interval_and_is_idempotent() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    assert_eq!(history.fill_snapshots(25).unwrap(), 2); // 125, 150
    assert_eq!(history.fill_snapshots(25).unwrap(), 0);
    let names: Vec<_> = {
        let mut names: Vec<_> = fs::read_dir(snapshots_dir(dir.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names, ["125.snap.zst", "150.snap.zst"]);
    // A finer interval adds the ones between and keeps the files it finds.
    assert_eq!(history.fill_snapshots(5).unwrap(), 12 - 2);
    // Each equals the replay to its block.
    let at = History::open(dir.path())
        .unwrap()
        .state_at(125, None)
        .unwrap();
    assert_eq!(
        (at.from, at.replayed, at.state),
        (125, 0, replayed(101, 125))
    );
}

#[test]
fn fill_snapshots_replaces_one_of_another_build() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    history.fill_snapshots(10).unwrap();
    let path = snapshots_dir(dir.path()).join("130.snap.zst");
    let scratch = dir.path().join("scratch.snap");
    fs::write(
        &scratch,
        zstd::decode_all(&fs::read(&path).unwrap()[..]).unwrap(),
    )
    .unwrap();
    rewritten_by(&scratch, "0.0.1+contracts-v0.1.30+state-3");
    fs::write(
        &path,
        zstd::encode_all(&fs::read(&scratch).unwrap()[..], 3).unwrap(),
    )
    .unwrap();
    assert_eq!(history.fill_snapshots(10).unwrap(), 1);
    let at = History::open(dir.path())
        .unwrap()
        .state_at(130, None)
        .unwrap();
    assert_eq!((at.from, at.replayed), (130, 0));
}

#[test]
fn fill_snapshots_stops_at_a_reducer_error_and_records_the_stop() {
    let dir = tempfile::tempdir().unwrap();
    let mut blocks: Vec<_> = (101..=140).map(|n| block(n, &INDEXES)).collect();
    blocks[24].txs[1].logs = vec![history_common::deposit(
        alloy::primitives::Address::repeat_byte(0xbb),
        5,
    )]; // block 125
    log_these(dir.path(), &blocks);
    let anchor = dir.path().join("start.snap");
    history_common::snapshot(&anchor, 100, &start());
    add_anchor(dir.path(), &anchor).unwrap();
    let history = History::open(dir.path()).unwrap();
    let error = history.fill_snapshots(10).unwrap_err();
    assert!(
        matches!(
            error,
            HistoryError::Reducer {
                block: 125,
                tx_index: 2,
                ..
            }
        ),
        "{error}"
    );
    // The ones before the error were written; the stop is recorded, so that 125 on has no state.
    let reopened = History::open(dir.path()).unwrap();
    assert!(reopened.state_at(124, None).is_ok());
    assert!(matches!(
        reopened.state_at(125, None),
        Err(HistoryError::NoState { .. })
    ));
    assert_eq!(reopened.state_ranges().last().unwrap().last, 124);
    assert!(snapshots_dir(dir.path()).join("120.snap.zst").exists());
    assert!(!snapshots_dir(dir.path()).join("130.snap.zst").exists());
}

#[test]
fn latest_is_the_end_of_the_last_range() {
    let dir = history(101, 160);
    let latest = History::open(dir.path()).unwrap().latest().unwrap();
    assert_eq!((latest.block, latest.state), (160, replayed(101, 160)));
    // With a stop in the way it is the block before.
    record_stop(dir.path(), 150, "x").unwrap();
    assert_eq!(
        History::open(dir.path()).unwrap().latest().unwrap().block,
        149
    );
}

#[test]
fn latest_without_an_anchor_says_so() {
    let dir = tempfile::tempdir().unwrap();
    log_blocks(dir.path(), 101, 110);
    assert!(matches!(
        History::open(dir.path()).unwrap().latest(),
        Err(HistoryError::NoState { .. })
    ));
}

#[test]
fn a_state_asked_for_twice_is_the_same_and_the_second_starts_from_the_first() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    let first = history.state_at(130, None).unwrap();
    assert_eq!(first.from, 100);
    let second = history.state_at(135, None).unwrap();
    assert_eq!((second.from, second.replayed), (130, 5));
    assert_eq!(second.state, replayed(101, 135));
    // Older than the cache holds: from the anchor again, and still right.
    let before = history.state_at(120, None).unwrap();
    assert_eq!(before.state, replayed(101, 120));
}

#[test]
fn only_eight_states_are_cached() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    for n in 110..=140 {
        history.state_at(n, None).unwrap();
    }
    // 140 is cached; 110 was pushed out, so a query before 133 starts from the anchor or a newer cached one.
    let at = history.state_at(111, None).unwrap();
    assert_eq!(at.from, 100);
    assert_eq!(at.state, replayed(101, 111));
}

#[test]
fn an_offered_state_starts_the_replay_from_its_block() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    let scratch = dir.path().join("offered.snap");
    history_common::snapshot(&scratch, 140, &replayed(101, 140));
    let (header, state) =
        rise_store::read::<State>(&scratch, &risex_state::reducer_version()).unwrap();
    history.offer(&header, &state);
    let at = history.state_at(150, None).unwrap();
    assert_eq!((at.from, at.replayed, at.chain_id), (140, 10, 4153));
    assert_eq!(at.state, replayed(101, 150));
    // A block before the offered one does not start from it.
    assert_eq!(history.state_at(120, None).unwrap().from, 100);
}

#[test]
fn an_offered_state_outside_every_range_is_never_a_start() {
    let dir = history(101, 160);
    let history = History::open(dir.path()).unwrap();
    let scratch = dir.path().join("offered.snap");
    history_common::snapshot(&scratch, 90, &replayed(101, 100));
    let (header, state) =
        rise_store::read::<State>(&scratch, &risex_state::reducer_version()).unwrap();
    history.offer(&header, &state);
    assert_eq!(history.state_at(120, None).unwrap().from, 100);
    assert!(history.state_at(90, None).is_err());
}
