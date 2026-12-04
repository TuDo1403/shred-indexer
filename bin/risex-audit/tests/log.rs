//! Packing recorded blocks into an event log, inspecting it, and replaying from it.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::B256;
use common::{CM, TOKEN, shadow_fixture};
use risex_audit::{
    log::{PackArgs, StatArgs, pack, stat},
    shadow::{ShadowArgs, run},
    statediff::diff_states,
};

#[tokio::test]
async fn a_replay_from_a_packed_log_ends_in_the_state_of_a_replay_from_the_recordings() {
    let dir = tempfile::tempdir().unwrap();
    let from_files = shadow_fixture(dir.path());
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!("chain_id = 4153\n[emitters]\ncollateral_manager = \"{CM}\"\n"),
    )
    .unwrap();
    let log = dir.path().join("log");
    let packed = pack(PackArgs {
        config,
        versions: "../../config/versions.toml".into(),
        dir: from_files.dir.clone().unwrap(),
        from: 101,
        to: 102,
        log: log.clone(),
        level: 3,
        segment_blocks: 1_000,
    })
    .await
    .unwrap();
    assert_eq!((packed.blocks, packed.txs, packed.logs), (2, 2, 2));

    let report = stat(&StatArgs { log: log.clone() }).unwrap();
    assert_eq!(report.coverage, [(101, 102)]);
    assert!(report.gaps.is_empty());
    assert_eq!((report.blocks, report.txs, report.logs), (2, 2, 2));

    let snapshot = from_files.snapshot.clone();
    let config = from_files.config.clone();
    let files = run(ShadowArgs {
        out_snapshot: dir.path().join("files.snap"),
        out: dir.path().join("files"),
        ..from_files
    })
    .await
    .unwrap();
    let logged = run(ShadowArgs {
        snapshot,
        dir: None,
        log: Some(log),
        config,
        from: 101,
        to: 102,
        out_snapshot: dir.path().join("log.snap"),
        out: dir.path().join("logged"),
    })
    .await
    .unwrap();
    assert_eq!(
        (logged.blocks, logged.txs, logged.errors),
        (files.blocks, files.txs, files.errors)
    );

    let (_, left) = rise_store::read::<risex_state::state::State>(
        &dir.path().join("files.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap();
    let (header, right) = rise_store::read::<risex_state::state::State>(
        &dir.path().join("log.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap();
    assert_eq!(
        (header.block, header.block_hash),
        (102, B256::repeat_byte(102))
    );
    let (diffs, _) = diff_states(&left, &right, &[]);
    assert!(diffs.is_empty(), "{diffs:?}");
    assert_eq!(left, right);
    assert_ne!(left.balance(TOKEN, 9), Default::default());
}

/// `stat` of a `--log` that is no log (a typo, an empty directory) is refused as `history snapshots` refuses it, not
/// reported as a log of zeros, and makes nothing.
#[test]
fn log_stat_refuses_a_directory_that_is_no_log_and_makes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let error = stat(&StatArgs {
        log: dir.path().to_path_buf(),
    })
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "{}: not a log: no such directory, or it holds neither segments nor open.rxl",
            dir.path().display()
        )
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let typo = dir.path().join("typo");
    assert!(stat(&StatArgs { log: typo.clone() }).is_err());
    assert!(!typo.exists());
}

/// `segments` counts the sealed segments the reader lists: a padded copy of a segment's file is not one, though
/// its name ends in `.rxl`.
#[test]
fn log_stat_does_not_count_a_name_the_writer_does_not_give() {
    let dir = tempfile::tempdir().unwrap();
    let segments = dir.path().join("segments");
    std::fs::create_dir(&segments).unwrap();
    let kept = "../../fixtures/replay/segments/26946853-26946952.rxl";
    std::fs::copy(kept, segments.join("26946853-26946952.rxl")).unwrap();
    std::fs::copy(kept, segments.join("026946853-26946952.rxl")).unwrap();
    let report = stat(&StatArgs {
        log: dir.path().to_path_buf(),
    })
    .unwrap();
    assert_eq!(report.coverage, [(26_946_853, 26_946_952)]);
    assert_eq!((report.segments, report.blocks), (1, 100));
    assert_eq!(report.misnamed, [segments.join("026946853-26946952.rxl")]);
    let size = std::fs::metadata(kept).unwrap().len();
    assert_eq!((report.bytes, report.bytes_per_block), (size, size / 100));
}

/// A padded copy alone is no segment: `segments`, `blocks` and `bytes` are all 0, not the copy's size.
#[test]
fn log_stat_of_a_stray_name_alone_counts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let segments = dir.path().join("segments");
    std::fs::create_dir(&segments).unwrap();
    let kept = "../../fixtures/replay/segments/26946853-26946952.rxl";
    std::fs::copy(kept, segments.join("026946853-26946952.rxl")).unwrap();
    let report = stat(&StatArgs {
        log: dir.path().to_path_buf(),
    })
    .unwrap();
    assert_eq!(
        (
            report.segments,
            report.blocks,
            report.bytes,
            report.bytes_per_block
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(report.misnamed, [segments.join("026946853-26946952.rxl")]);
}

/// `log stat` answers an open segment it cannot look at with an error naming `open.rxl`, whichever look catches it
/// (`Reader::open`'s first, here; `stat`'s own after it). A guard, not a RED of `stat`'s own look: it passes at BASE.
#[test]
fn log_stat_of_an_open_segment_that_cannot_be_looked_at_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("segments")).unwrap();
    let open = dir.path().join("open.rxl");
    // A link to itself: looking at it fails with ELOOP, which is not "not found".
    std::os::unix::fs::symlink(&open, &open).unwrap();
    let error = stat(&StatArgs {
        log: dir.path().to_path_buf(),
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains("open.rxl"), "{error:#}");
}

/// A log with an open file and no `segments` directory has no sealed segment, as `Reader::open` reads it.
#[test]
fn log_stat_of_a_log_without_a_segments_directory_counts_the_open_file() {
    let dir = tempfile::tempdir().unwrap();
    let meta = rise_log::Meta {
        chain_id: 1,
        contracts: "v".into(),
        tracked: Vec::new(),
    };
    let mut open = rise_log::OpenSegment::open(dir.path(), &meta).unwrap();
    open.append(&rise_log::LoggedBlock {
        number: 7,
        hash: B256::ZERO,
        timestamp: 0,
        txs: Vec::new(),
    })
    .unwrap();
    drop(open);
    // `OpenSegment::open` makes the directory; a log copied without it has none.
    let _ = std::fs::remove_dir(dir.path().join("segments"));
    let report = stat(&StatArgs {
        log: dir.path().to_path_buf(),
    })
    .unwrap();
    let size = std::fs::metadata(dir.path().join("open.rxl"))
        .unwrap()
        .len();
    assert_eq!(
        (
            report.segments,
            report.open_segment,
            report.blocks,
            report.bytes
        ),
        (0, true, 1, size)
    );
    assert!(report.misnamed.is_empty());
}

/// A hole between two sealed segments is the one gap `log stat` lists, which is how the read layer's `gaps` lists it.
#[test]
fn log_stat_lists_the_hole_between_two_segments_as_its_gap() {
    let dir = tempfile::tempdir().unwrap();
    let meta = rise_log::Meta {
        chain_id: 1,
        contracts: "v".into(),
        tracked: Vec::new(),
    };
    let blocks = |from, to| -> Vec<rise_log::LoggedBlock> {
        (from..=to)
            .map(|number| rise_log::LoggedBlock {
                number,
                hash: B256::ZERO,
                timestamp: 0,
                txs: Vec::new(),
            })
            .collect()
    };
    rise_log::write_segment(dir.path(), &meta, &blocks(101, 103), 3).unwrap();
    rise_log::write_segment(dir.path(), &meta, &blocks(201, 203), 3).unwrap();
    let report = stat(&StatArgs {
        log: dir.path().to_path_buf(),
    })
    .unwrap();
    assert_eq!(report.coverage, [(101, 103), (201, 203)]);
    assert_eq!(report.gaps, [(104, 200)]);
}
