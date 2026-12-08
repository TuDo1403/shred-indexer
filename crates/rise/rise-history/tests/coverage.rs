//! Coverage: which blocks have state, given the anchors, the stops and what the log holds.
#![allow(missing_docs, clippy::unwrap_used)]

mod common;

use std::{fs, path::Path};

use common::{history, write_blocks};
use rise_history::{Coverage, StateRange, record_stop};
use rise_log::{Misnamed, warn_misnamed};

/// A log directory with empty files standing for the anchors: only their names are read.
fn dir_with_anchors(anchors: &[u64]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("anchors")).unwrap();
    for block in anchors {
        fs::write(dir.path().join(format!("anchors/{block}.snap")), b"").unwrap();
    }
    dir
}

/// The state ranges the engine gives over `dir` once the log holds `log`.
fn ranges(dir: &Path, log: &[(u64, u64)]) -> Vec<(u64, u64)> {
    for &(first, last) in log {
        write_blocks(dir, first, last);
    }
    history(dir)
        .state_ranges()
        .into_iter()
        .map(|StateRange { anchor, last }| (anchor, last))
        .collect()
}

#[test]
fn a_range_runs_from_its_anchor_to_the_end_of_contiguous_log() {
    let dir = dir_with_anchors(&[99]);
    assert_eq!(ranges(dir.path(), &[(100, 250)]), [(99, 250)]);
}

#[test]
fn a_gap_in_the_log_ends_the_range() {
    let dir = dir_with_anchors(&[99]);
    assert_eq!(ranges(dir.path(), &[(100, 150), (200, 250)]), [(99, 150)]);
}

#[test]
fn a_stop_ends_the_range_at_the_block_before() {
    let dir = dir_with_anchors(&[99]);
    record_stop(dir.path(), 180, "a reducer error").unwrap();
    assert_eq!(ranges(dir.path(), &[(100, 250)]), [(99, 179)]);
}

#[test]
fn a_second_anchor_starts_a_second_range() {
    let dir = dir_with_anchors(&[99, 199]);
    record_stop(dir.path(), 180, "a reducer error").unwrap();
    assert_eq!(ranges(dir.path(), &[(100, 250)]), [(99, 179), (199, 250)]);
}

#[test]
fn an_anchor_the_log_does_not_follow_is_a_range_of_one_block() {
    let dir = dir_with_anchors(&[99]);
    assert_eq!(ranges(dir.path(), &[(200, 250)]), [(99, 99)]);
    assert_eq!(ranges(dir.path(), &[]), [(99, 99)]);
}

#[test]
fn the_next_anchor_cuts_a_range_that_has_no_stop() {
    let dir = dir_with_anchors(&[99, 199]);
    assert_eq!(ranges(dir.path(), &[(100, 250)]), [(99, 198), (199, 250)]);
}

#[test]
fn a_stop_right_after_the_anchor_leaves_the_anchor_alone() {
    let dir = dir_with_anchors(&[99]);
    record_stop(dir.path(), 100, "the first block fails").unwrap();
    assert_eq!(ranges(dir.path(), &[(100, 250)]), [(99, 99)]);
}

#[test]
fn a_stop_before_an_anchor_does_not_touch_it() {
    let dir = dir_with_anchors(&[99, 199]);
    record_stop(dir.path(), 150, "x").unwrap();
    // The stop cuts the first range; the second anchor starts anew and the stop is behind it.
    assert_eq!(ranges(dir.path(), &[(100, 250)]), [(99, 149), (199, 250)]);
}

#[test]
fn a_missing_coverage_file_is_rebuilt_from_the_anchors_with_no_stops() {
    let dir = dir_with_anchors(&[99, 199]);
    assert!(!dir.path().join("coverage.json").exists());
    let coverage = Coverage::load(dir.path()).unwrap();
    assert_eq!(coverage.anchors(), [99, 199]);
    assert!(coverage.stops().is_empty());
}

#[test]
fn a_directory_without_anchors_has_no_range() {
    let dir = tempfile::tempdir().unwrap();
    assert!(ranges(dir.path(), &[(1, 10)]).is_empty());
}

#[test]
fn a_damaged_coverage_file_is_an_error_and_is_left_alone() {
    let dir = dir_with_anchors(&[99]);
    fs::write(dir.path().join("coverage.json"), b"{ not json").unwrap();
    assert!(Coverage::load(dir.path()).is_err());
    assert!(record_stop(dir.path(), 180, "x").is_err());
    assert_eq!(
        fs::read(dir.path().join("coverage.json")).unwrap(),
        b"{ not json"
    );
}

#[test]
fn stops_are_kept_across_loads_in_order_and_once_per_block() {
    let dir = dir_with_anchors(&[99]);
    record_stop(dir.path(), 180, "first cause").unwrap();
    record_stop(dir.path(), 150, "earlier block").unwrap();
    record_stop(dir.path(), 180, "same block again").unwrap();
    let coverage = Coverage::load(dir.path()).unwrap();
    let stops: Vec<_> = coverage
        .stops()
        .iter()
        .map(|s| (s.block, s.cause.as_str()))
        .collect();
    assert_eq!(stops, [(150, "earlier block"), (180, "first cause")]);
}

/// A `coverage.json` as a hand or an older writer left it: the stops in any order.
fn with_stops(dir: &Path, stops: &[(u64, &str)]) {
    let stops: Vec<_> = stops
        .iter()
        .map(|(block, cause)| serde_json::json!({ "block": block, "cause": cause }))
        .collect();
    fs::write(
        dir.join("coverage.json"),
        serde_json::to_vec(&serde_json::json!({ "stops": stops })).unwrap(),
    )
    .unwrap();
}

#[test]
fn stops_out_of_order_are_read_sorted_and_the_earliest_ends_the_range() {
    let dir = dir_with_anchors(&[99]);
    with_stops(dir.path(), &[(200, "later"), (150, "earlier")]);
    let coverage = Coverage::load(dir.path()).unwrap();
    let blocks: Vec<_> = coverage.stops().iter().map(|s| s.block).collect();
    assert_eq!(blocks, [150, 200]);
    assert_eq!(ranges(dir.path(), &[(100, 250)]), [(99, 149)]);
}

#[test]
fn two_stops_for_one_block_are_an_error() {
    let dir = dir_with_anchors(&[99]);
    with_stops(dir.path(), &[(150, "one"), (150, "two")]);
    assert!(Coverage::load(dir.path()).is_err());
}

/// Writers that load, add a stop and rewrite at once lose none of them, and leave a file that parses.
#[test]
fn concurrent_stops_are_all_kept() {
    let dir = dir_with_anchors(&[100]);
    let writers: Vec<_> = (0..4u64)
        .map(|w| {
            let path = dir.path().to_path_buf();
            std::thread::spawn(move || {
                for i in 0..25 {
                    record_stop(&path, 200 + w * 25 + i, "x").unwrap();
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    assert_eq!(Coverage::load(dir.path()).unwrap().stops().len(), 100);
}

/// A block above 2^53, which an `f64` cannot hold: its name must still round-trip as an integer.
const BEYOND_2_53: u64 = 9_007_199_254_740_993;

/// One rule for both kinds of file: an anchor or a snapshot is listed under the one name `anchor_path` or
/// `snapshot_path` gives it. `007.snap` and `+7.snap` parse as 7 but are not block 7's anchor, so a caller that
/// sizes or reads what is listed never looks for a file that is not there.
#[test]
fn a_stray_anchor_name_that_parses_as_a_block_is_not_listed() {
    let dir = dir_with_anchors(&[0, 7, 150, BEYOND_2_53]);
    for name in [
        "007.snap",
        "+7.snap",
        "x.snap",
        "150.snap.tmp",
        "150.snap.zst",
    ] {
        fs::write(dir.path().join("anchors").join(name), b"").unwrap();
    }
    let listed = Coverage::load(dir.path()).unwrap().anchors().to_vec();
    assert_eq!(listed, [0, 7, 150, BEYOND_2_53]);
    for block in listed {
        assert!(rise_history::anchor_path(dir.path(), block).exists());
    }
    let only_stray = tempfile::tempdir().unwrap();
    fs::create_dir(only_stray.path().join("anchors")).unwrap();
    fs::write(only_stray.path().join("anchors/0027065178.snap"), b"").unwrap();
    let coverage = Coverage::load(only_stray.path()).unwrap();
    assert!(coverage.anchors().is_empty());
    assert!(ranges(only_stray.path(), &[(27_065_179, 27_065_200)]).is_empty());
}

/// An anchor under a padded name is said, as a misnamed segment is, by the one place that lists the anchors, once
/// per process (`Coverage::load` runs on every API refresh and every history opening). A said file is said already,
/// so `warn_misnamed` of it returns 0; the advice is part of what was said: `007.snap` has block 7's anchor beside
/// it, `+9.snap` has none.
#[test]
fn a_padded_anchor_is_said_by_the_load() {
    let dir = dir_with_anchors(&[7]);
    let said = |name: &str, right: &str, held: bool| Misnamed {
        path: dir.path().join("anchors").join(name),
        right: right.to_string(),
        held,
    };
    for name in ["007.snap", "+9.snap"] {
        fs::write(dir.path().join("anchors").join(name), b"").unwrap();
    }
    Coverage::load(dir.path()).unwrap();
    let both = [
        said("007.snap", "7.snap", true),
        said("+9.snap", "9.snap", false),
    ];
    assert_eq!(warn_misnamed("anchors", &both), 0);
    // The other advice was not said.
    assert_eq!(
        warn_misnamed("anchors", &[said("007.snap", "7.snap", false)]),
        1
    );
    // Said once however often it is loaded: nothing new for a second load.
    Coverage::load(dir.path()).unwrap();
    assert_eq!(warn_misnamed("anchors", &both), 0);
}

/// The snapshot half of the rule above.
#[test]
fn a_stray_snapshot_name_that_parses_as_a_block_is_not_listed() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("snapshots")).unwrap();
    for name in [
        "150.snap.zst",
        "7.snap.zst",
        "007.snap.zst",
        "+7.snap.zst",
        "x.snap.zst",
        "150.snap.zst.tmp",
        "checked.json",
    ] {
        fs::write(dir.path().join("snapshots").join(name), b"").unwrap();
    }
    let listed = rise_history::snapshot_blocks(dir.path());
    assert_eq!(listed, [7, 150]);
    for block in listed {
        assert!(rise_history::snapshot_path(dir.path(), block).exists());
    }
    let only_stray = tempfile::tempdir().unwrap();
    fs::create_dir(only_stray.path().join("snapshots")).unwrap();
    fs::write(only_stray.path().join("snapshots/007.snap.zst"), b"").unwrap();
    assert!(rise_history::snapshot_blocks(only_stray.path()).is_empty());
}
