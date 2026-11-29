//! Coverage and reading across segments.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{append, block, meta, seal};
use rise_log::{LogError, Reader};

#[test]
fn coverage_merges_touching_segments_and_the_open_one() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    seal(dir.path(), 10, 19);
    drop(append(dir.path(), 20, 24));
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(0, 24)]);
}

#[test]
fn a_missing_range_is_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    seal(dir.path(), 20, 29);
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage(), [(0, 9), (20, 29)]);
    let items: Vec<_> = reader.blocks(0, 29).collect();
    assert_eq!(items.len(), 11);
    assert!(items[..10].iter().all(Result::is_ok));
    assert!(matches!(items[10], Err(LogError::Gap { block: 10 })));
}

#[test]
fn blocks_span_segments_in_order() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    seal(dir.path(), 10, 19);
    drop(append(dir.path(), 20, 22));
    let got: Vec<_> = Reader::open(dir.path())
        .unwrap()
        .blocks(5, 21)
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(got, (5..=21).map(block).collect::<Vec<_>>());
}

/// A read may start at any block of a segment, sealed or open: the blocks from there are the ones written.
#[test]
fn a_read_starts_at_any_block_of_a_segment() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    drop(append(dir.path(), 10, 19));
    let reader = Reader::open(dir.path()).unwrap();
    for from in 0..=19 {
        let got: Vec<_> = reader.blocks(from, 19).collect::<Result<_, _>>().unwrap();
        assert_eq!(
            got,
            (from..=19).map(block).collect::<Vec<_>>(),
            "from {from}"
        );
    }
}

/// An open file that was sealed after the reader listed it is not the file the listing named: the next open
/// file starts at a later block, which is never returned for an earlier one.
#[test]
fn a_listed_open_file_sealed_since_never_gives_a_later_block_for_an_earlier_one() {
    let dir = tempfile::tempdir().unwrap();
    let open = append(dir.path(), 10, 19);
    let reader = Reader::open(dir.path()).unwrap();
    open.seal(3).unwrap();
    drop(append(dir.path(), 20, 22));
    let first = reader.blocks(15, 19).next().unwrap();
    assert!(
        matches!(first, Err(LogError::Damaged { .. })),
        "{:?}",
        first.map(|b| b.number)
    );
}

/// Two segments that hold the same blocks (the live writer and the backfill met).
#[test]
fn overlapping_segments_give_each_block_once() {
    let dir = tempfile::tempdir().unwrap();
    for (first, last) in [(10, 19), (15, 24)] {
        let blocks: Vec<_> = (first..=last).map(block).collect();
        rise_log::write_segment(dir.path(), &meta(), &blocks, 3).unwrap();
    }
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage(), [(10, 24)]);
    let got: Vec<_> = reader.blocks(10, 24).collect::<Result<_, _>>().unwrap();
    assert_eq!(got, (10..=24).map(block).collect::<Vec<_>>());
}

/// Sealed files are never modified, so a refresh reuses the heads it has: a head ruined after the first
/// listing is not read again (a listing of 19,000 segments opens none), while a new name is.
#[test]
fn a_refresh_reuses_the_heads_of_sealed_segments_it_has_listed() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    let reader = Reader::open(dir.path()).unwrap();
    std::fs::write(dir.path().join("segments/0-9.rxl"), b"ruined").unwrap();
    assert!(Reader::open(dir.path()).is_err());
    seal(dir.path(), 10, 19);
    let again = reader.refresh().unwrap();
    assert_eq!(again.sealed(), [(0, 9), (10, 19)]);
}

/// A file renamed over a listed name (a repair under another label) is a new file: a refresh reads its head.
#[test]
fn a_refresh_reads_the_head_of_a_sealed_file_replaced_under_the_same_name() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage_of(&["other"]), []);
    let other = tempfile::tempdir().unwrap();
    let relabelled = rise_log::Meta {
        contracts: "other".into(),
        ..meta()
    };
    let blocks: Vec<_> = (0..=9).map(block).collect();
    rise_log::write_segment(other.path(), &relabelled, &blocks, 3).unwrap();
    std::fs::rename(
        other.path().join("segments/0-9.rxl"),
        dir.path().join("segments/0-9.rxl"),
    )
    .unwrap();
    assert_eq!(reader.refresh().unwrap().coverage_of(&["other"]), [(0, 9)]);
}

/// The backfill's listing leaves a damaged sealed segment out and names it; every other reader is an error.
#[test]
fn a_lenient_listing_names_the_damaged_sealed_segments_it_leaves_out() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    seal(dir.path(), 10, 19);
    let bad = dir.path().join("segments/0-9.rxl");
    std::fs::write(&bad, b"ruined").unwrap();
    assert!(Reader::open(dir.path()).is_err());
    let (reader, skipped) = Reader::open_lenient(dir.path()).unwrap();
    assert_eq!(reader.sealed(), [(10, 19)]);
    assert_eq!(skipped, [((0, 9), bad)]);
}

/// A lenient refresh lists as a lenient open does (a damaged segment left out and named, again at each refresh until
/// it is replaced, a new segment listed) and reads no head it has: a head ruined in place, which a fresh open fails
/// on, stays listed. A strict refresh fails on the damaged segment.
#[test]
fn a_lenient_refresh_lists_as_a_lenient_open_and_reads_no_head_it_has() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    seal(dir.path(), 10, 19);
    let bad = dir.path().join("segments/0-9.rxl");
    std::fs::write(&bad, b"ruined").unwrap();
    let (reader, skipped) = Reader::open_lenient(dir.path()).unwrap();
    assert_eq!((reader.sealed(), skipped.len()), (vec![(10, 19)], 1));

    std::fs::write(dir.path().join("segments/10-19.rxl"), b"ruined").unwrap();
    seal(dir.path(), 20, 29);
    assert_eq!(
        Reader::open_lenient(dir.path()).unwrap().0.sealed(),
        [(20, 29)]
    );
    assert!(reader.refresh().is_err());
    let (again, skipped) = reader.refresh_lenient().unwrap();
    assert_eq!(again.sealed(), [(10, 19), (20, 29)]);
    assert_eq!(skipped, [((0, 9), bad)]);

    seal(dir.path(), 0, 9);
    let (repaired, skipped) = again.refresh_lenient().unwrap();
    assert_eq!(repaired.sealed(), [(0, 9), (10, 19), (20, 29)]);
    assert!(skipped.is_empty());
}

/// An I/O error of the open file names it, once: a directory in its place stands for a file that cannot be read
/// (a permission error would need a user that is not root).
#[test]
fn an_open_file_that_cannot_be_read_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("open.rxl")).unwrap();
    let error = Reader::open(dir.path()).err().unwrap().to_string();
    assert_eq!(error.matches("open.rxl").count(), 1, "{error}");
}

/// The same for an open file that was listed and is gone when its blocks are read.
#[test]
fn an_open_file_gone_when_read_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    drop(append(dir.path(), 1, 3));
    let reader = Reader::open(dir.path()).unwrap();
    std::fs::remove_file(dir.path().join("open.rxl")).unwrap();
    let error = reader
        .blocks(1, 3)
        .next()
        .unwrap()
        .err()
        .unwrap()
        .to_string();
    assert_eq!(error.matches("open.rxl").count(), 1, "{error}");
}
