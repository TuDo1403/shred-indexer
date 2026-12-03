//! The builder beside the run (`serve`) over a log with a range whose anchor this build cannot use: what it counts
//! and what it says.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use alloy::primitives::B256;
use common::{CM, capture};
use rise_engine::service::Service;
use rise_log::{LoggedBlock, Meta, write_segment};
use risex_index::{INDEX_DIR, Index, build::build_index_with};
use risex_indexer::companions::spawn_builder;

/// A sealed segment of blocks 101 to 110 and an anchor at block 100 that `anchor` writes at the path it is given.
fn log_with_anchor(anchor: impl FnOnce(&Path)) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let meta = Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    };
    let blocks: Vec<_> = (101..=110)
        .map(|number| LoggedBlock {
            number,
            hash: B256::repeat_byte(number as u8),
            timestamp: 1_000 + number,
            txs: Vec::new(),
        })
        .collect();
    write_segment(dir.path(), &meta, &blocks, 3).unwrap();
    anchor(&rise_history::anchor_path(dir.path(), 100));
    dir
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
    assert!(said.contains("anchor=100"), "{said}");
    assert!(!said.contains("the inexact pass failed"), "{said}");
}
