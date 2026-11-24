//! State exists only where the log's contracts label is the reducer's (`risex_state::CONTRACTS_TAG`).
#![allow(missing_docs, clippy::unwrap_used)]

mod history_common;

use std::path::Path;

use history_common::{CM, INDEXES, block, history, snapshot, start};
use rise_log::{LoggedBlock, Meta, OpenSegment};
use risex_dapp::{Risex, history::open};
use risex_history::{StateRange, add_anchor};
use risex_state::CONTRACTS_TAG;

const OTHER: &str = "v0.1.29";

/// Seals blocks `first..=last` as one segment of the log of `dir`, labelled `label`.
fn log_labelled(dir: &Path, label: &str, first: u64, last: u64) {
    let meta = Meta {
        chain_id: 4153,
        contracts: label.into(),
        tracked: vec![CM],
    };
    let mut open = OpenSegment::open(dir, &meta).unwrap();
    for number in first..=last {
        open.append(&LoggedBlock::from_block(
            &block(number, &INDEXES),
            &meta.tracked,
        ))
        .unwrap();
    }
    open.seal(3).unwrap();
}

#[test]
fn a_log_of_one_label_is_unchanged() {
    let dir = history(101, 160);
    let ranges = open(dir.path()).unwrap().state_ranges();
    assert_eq!(
        ranges,
        [StateRange {
            anchor: 100,
            last: 160
        }]
    );
}

#[test]
fn a_state_range_ends_at_a_segment_of_another_contracts_label() {
    let dir = history(101, 130);
    log_labelled(dir.path(), OTHER, 131, 140);
    log_labelled(dir.path(), CONTRACTS_TAG, 141, 150);
    let history = open(dir.path()).unwrap();
    assert_eq!(
        history.state_ranges(),
        [StateRange {
            anchor: 100,
            last: 130
        }]
    );
    assert!(history.state_at(130, None).is_ok());
    let error = history.state_at(135, None).unwrap_err().to_string();
    for named in ["135", OTHER, CONTRACTS_TAG] {
        assert!(error.contains(named), "{named} is not in: {error}");
    }
}

#[test]
fn an_anchor_inside_another_label_starts_no_range() {
    let dir = history(101, 130);
    log_labelled(dir.path(), OTHER, 131, 140);
    let inside = dir.path().join("inside.snap");
    snapshot(&inside, 135, &start());
    add_anchor::<Risex>(dir.path(), &inside).unwrap();
    let history = open(dir.path()).unwrap();
    assert_eq!(
        history.state_ranges(),
        [StateRange {
            anchor: 100,
            last: 130
        }]
    );
}

#[test]
fn an_anchor_on_the_last_block_of_another_label_starts_a_range_into_the_next() {
    let dir = history(101, 130);
    log_labelled(dir.path(), OTHER, 131, 140);
    log_labelled(dir.path(), CONTRACTS_TAG, 141, 150);
    let boundary = dir.path().join("boundary.snap");
    snapshot(&boundary, 140, &start());
    add_anchor::<Risex>(dir.path(), &boundary).unwrap();
    let history = open(dir.path()).unwrap();
    assert_eq!(
        history.state_ranges(),
        [
            StateRange {
                anchor: 100,
                last: 130
            },
            StateRange {
                anchor: 140,
                last: 150
            }
        ]
    );
}
