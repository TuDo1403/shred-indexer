//! The builder beside the run (`serve`) over a log with a range whose anchor this build cannot use: what it counts
//! and what it says.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

use alloy::primitives::B256;
use common::{CM, capture};
use rise_log::{LoggedBlock, Meta, write_segment};
use risex_index::{INDEX_DIR, Index, build::build_index_with};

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

/// An anchor that another state revision wrote.
fn of_another_revision(path: &Path) {
    let other = "0.0.1+contracts-v0.1.30+state-3";
    rise_store::write(path, other, 4153, 100, B256::ZERO, 0, &0u64).unwrap();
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
