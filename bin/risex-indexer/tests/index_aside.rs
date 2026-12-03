//! The builder beside the run (`serve`) over a log with a range whose anchor this build cannot use: what it counts
//! and what it says.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use common::{ALICE, CM, capture};
use rise_engine::service::Service;
use rise_log::{LoggedBlock, Meta, write_segment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::DepositedCollateral;
use risex_index::{INDEX_DIR, Index, build::build_index_with};
use risex_indexer::companions::spawn_builder;

/// Seals blocks `first..=last`, which log nothing, as a segment of `dir`.
fn seal(dir: &Path, first: u64, last: u64) {
    let meta = Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    };
    let blocks: Vec<_> = (first..=last)
        .map(|number| LoggedBlock {
            number,
            hash: B256::repeat_byte(number as u8),
            timestamp: 1_000 + number,
            txs: Vec::new(),
        })
        .collect();
    write_segment(dir, &meta, &blocks, 3).unwrap();
}

/// A sealed segment of blocks 101 to 110 and an anchor at block 100 that `anchor` writes at the path it is given.
fn log_with_anchor(anchor: impl FnOnce(&Path)) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 101, 110);
    anchor(&rise_history::anchor_path(dir.path(), 100));
    dir
}

/// An anchor of this build: `common::state()` as of block 100.
fn of_this_build(path: &Path) {
    let reducer = risex_state::reducer_version();
    rise_store::write(path, &reducer, 4153, 100, B256::ZERO, 0, &common::state()).unwrap();
}

/// An anchor that is not a snapshot at all: damage.
fn damaged(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"not a snapshot").unwrap();
}

/// An anchor that another state revision wrote.
fn of_another_revision(path: &Path) {
    let other = "0.0.1+contracts-v0.1.30+state-3";
    rise_store::write(path, other, 4153, 100, B256::ZERO, 0, &0u64).unwrap();
}

/// Waits up to ten seconds for `ready`.
fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < until, "{what} did not happen");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// An inexact pass that fails is a failed pass to whoever watches the metrics, though the event index it ran
/// after passed and is what the gauge says: both are counted, at each pass.
#[test]
fn a_failed_inexact_pass_is_counted_and_the_event_index_still_passed() {
    let log = log_with_anchor(damaged);
    let service = Arc::new(Service::default());
    let builder = spawn_builder(
        log.path().to_owned(),
        Duration::from_millis(20),
        Arc::clone(&service),
    )
    .unwrap();
    wait_for("two counted failures", || {
        service.figures().index_failures >= 2
    });
    let figures = service.figures();
    assert_eq!(figures.index_covered_block, 110);
    assert!(figures.index_passes >= 2, "the event index passed");
    builder.stop_within(Duration::from_secs(10));
}

/// A newest anchor that is damaged fails the pass whether or not the inexact pass needed it: here the range holds a
/// snapshot of this build below what `inex` lacks, so the replay starts from that and never reads the anchor, and
/// the anchor's registry is what could not be read. It is counted as the inexact pass's failure is.
#[test]
fn a_damaged_newest_anchor_is_a_failed_pass_though_the_inexact_pass_did_not_need_it() {
    let log = log_with_anchor(of_this_build);
    risex_index::build::build(log.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
    let reducer = risex_state::reducer_version();
    let block = (110, B256::repeat_byte(110), 1_110);
    rise_history::write_snapshot(log.path(), &reducer, 4153, block, &common::state()).unwrap();
    damaged(&rise_history::anchor_path(log.path(), 100));
    seal(log.path(), 111, 120);
    let service = Arc::new(Service::default());
    let builder = spawn_builder(
        log.path().to_owned(),
        Duration::from_millis(20),
        Arc::clone(&service),
    )
    .unwrap();
    wait_for("a counted failure", || {
        service.figures().index_failures >= 1
    });
    assert_eq!(service.figures().index_covered_block, 120);
    builder.stop_within(Duration::from_secs(10));
    let index = Index::open_read_only(&log.path().join(INDEX_DIR)).unwrap();
    // The inexact pass went through: it was not what failed.
    let covered = index.coverage(risex_index::Table::Inex).unwrap();
    assert_eq!(covered, [(101, 120)]);
}

/// A range set aside is the builder working as it should over a log that outlived a release: no failure is counted.
#[test]
fn a_range_set_aside_is_not_a_failed_pass() {
    let log = log_with_anchor(of_another_revision);
    let service = Arc::new(Service::default());
    let builder = spawn_builder(
        log.path().to_owned(),
        Duration::from_millis(20),
        Arc::clone(&service),
    )
    .unwrap();
    wait_for("three passes", || service.figures().index_passes >= 3);
    assert_eq!(service.figures().index_failures, 0);
    builder.stop_within(Duration::from_secs(10));
}

/// The builder of `serve` runs a pass every minute on one handle: the range set aside is said at the first and not
/// at the others.
#[test]
fn a_range_set_aside_is_said_once_by_the_handle_that_keeps_passing() {
    let log = log_with_anchor(of_another_revision);
    let index = Index::open(&log.path().join(INDEX_DIR)).unwrap();
    let (said, _guard) = capture();
    let stop = AtomicBool::new(false);
    for _ in 0..3 {
        let pass = build_index_with(
            &index,
            log.path(),
            true,
            Duration::ZERO,
            &stop,
            &mut None,
            &mut |_| {},
        );
        pass.unwrap();
    }
    let said = said.log();
    assert_eq!(said.matches("is set aside").count(), 1, "{said}");
    // The text a fill says of the same range, which section 17 of the manual quotes.
    assert!(said.contains(rise_history::SET_ASIDE), "{said}");
    assert!(said.contains("anchor=100"), "{said}");
    // The seed meets the newest anchor first, and says what the set-aside costs it: no addresses from that registry.
    assert!(
        said.contains("the addresses of its registry come from events only"),
        "{said}"
    );
    assert!(!said.contains("the inexact pass failed"), "{said}");
}

/// A log that outlived a release: the old builder covered the range while it could read the anchor, the old live run
/// left a history snapshot in it, and the new process sealed the segment after it. The anchor is another revision's
/// now. The range is set aside at the first pass and not looked into again: no pass scans its snapshots for a start
/// (which would say, every pass, that they are another build's), whatever the handle has seen.
#[test]
fn a_set_aside_range_with_snapshots_of_the_old_build_is_said_once_and_not_scanned() {
    let log = log_with_anchor(of_this_build);
    risex_index::build::build(log.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
    let old = "0.0.1+contracts-v0.1.30+state-3";
    rise_history::write_snapshot(
        log.path(),
        old,
        4153,
        (105, B256::ZERO, 0),
        &common::state(),
    )
    .unwrap();
    of_another_revision(&rise_history::anchor_path(log.path(), 100));
    seal(log.path(), 111, 120);
    let index = Index::open(&log.path().join(INDEX_DIR)).unwrap();
    let (said, _guard) = capture();
    let stop = AtomicBool::new(false);
    for _ in 0..3 {
        let pass = build_index_with(
            &index,
            log.path(),
            true,
            Duration::ZERO,
            &stop,
            &mut None,
            &mut |_| {},
        );
        pass.unwrap();
    }
    let said = said.log();
    assert_eq!(said.matches("is set aside").count(), 1, "{said}");
    assert!(
        !said.contains("snapshots of another reducer build skipped"),
        "{said}"
    );
}

/// Blocks 101 to 105 of one segment, the anchor of this build at 100, and in block 103 a deposit of a token the state
/// has no decimals for: a reducer error, which the log and the replay disagree on.
fn log_failing_at_103() -> tempfile::TempDir {
    let log = log_with_anchor(of_this_build);
    std::fs::remove_dir_all(log.path().join("segments")).unwrap();
    let meta = Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    };
    let blocks: Vec<_> = (101..=105)
        .map(|number| {
            let unknown = DepositedCollateral {
                payer: ALICE,
                receiver: ALICE,
                token: Address::repeat_byte(0x71),
                amount: U256::from(5),
            };
            let txs = if number == 103 {
                vec![TxLogs {
                    tx_index: 0,
                    tx_hash: B256::repeat_byte(0x40),
                    from: ALICE,
                    first_log_index: 0,
                    logs: vec![Log {
                        address: CM,
                        data: unknown.encode_log_data(),
                    }],
                }]
            } else {
                Vec::new()
            };
            let block = Block {
                parent_hash: None,
                number,
                hash: B256::repeat_byte(number as u8),
                timestamp: 1_000 + number,
                txs,
            };
            LoggedBlock::from_block(&block, &meta.tracked)
        })
        .collect();
    write_segment(log.path(), &meta, &blocks, 3).unwrap();
    log
}

/// A reducer error in the replay ends the range's index there and is a failed pass, which `serve` counts.
#[test]
fn a_reducer_error_in_the_replay_is_a_failed_pass() {
    let log = log_failing_at_103();
    let service = Arc::new(Service::default());
    let builder = spawn_builder(
        log.path().to_owned(),
        Duration::from_millis(20),
        Arc::clone(&service),
    )
    .unwrap();
    wait_for("a counted failure", || {
        service.figures().index_failures >= 1
    });
    builder.stop_within(Duration::from_secs(10));
    let index = Index::open_read_only(&log.path().join(INDEX_DIR)).unwrap();
    // The error is in block 103: what was covered before it stays.
    let covered = index.coverage(risex_index::Table::Inex).unwrap();
    assert_eq!(covered, [(101, 102)]);
}

/// While another reducer's anchor is the newest, the builder that serves passes every minute over it: the seed of
/// the registry is decided from the anchor's header, as the replay's start is, and says the range set aside once
/// (not "the newest anchor cannot be read" at each pass).
#[test]
fn another_reducers_newest_anchor_is_said_once_by_the_seed_and_not_at_every_pass() {
    let log = log_with_anchor(of_another_revision);
    let index = Index::open(&log.path().join(INDEX_DIR)).unwrap();
    let (said, _guard) = capture();
    let stop = AtomicBool::new(false);
    for _ in 0..3 {
        let pass = build_index_with(
            &index,
            log.path(),
            true,
            Duration::ZERO,
            &stop,
            &mut None,
            &mut |_| {},
        );
        assert!(!pass.unwrap().failed(), "a range set aside is no failure");
    }
    let said = said.log();
    assert_eq!(said.matches("is set aside").count(), 1, "{said}");
    assert!(!said.contains("newest anchor cannot be read"), "{said}");
}
