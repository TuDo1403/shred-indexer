//! Coverage and reading across segments.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{append, block, meta, seal};
use risex_log::{LogError, Reader};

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

/// Review focus 1: two segments that hold the same blocks (the live writer and the backfill met).
#[test]
fn overlapping_segments_give_each_block_once() {
    let dir = tempfile::tempdir().unwrap();
    for (first, last) in [(10, 19), (15, 24)] {
        let blocks: Vec<_> = (first..=last).map(block).collect();
        risex_log::write_segment(dir.path(), &meta(), &blocks, 3).unwrap();
    }
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage(), [(10, 24)]);
    let got: Vec<_> = reader.blocks(10, 24).collect::<Result<_, _>>().unwrap();
    assert_eq!(got, (10..=24).map(block).collect::<Vec<_>>());
}
