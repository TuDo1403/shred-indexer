//! Sealed segments.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{append, block, seal};
use risex_log::{LogError, Reader};

#[test]
fn a_sealed_segment_reads_back_the_same_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let path = append(dir.path(), 5, 14).seal(3).unwrap();
    assert_eq!(path, dir.path().join("segments/5-14.rxl"));
    let got: Vec<_> = Reader::open(dir.path())
        .unwrap()
        .blocks(5, 14)
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(got, (5..=14).map(block).collect::<Vec<_>>());
}

#[test]
fn a_flipped_byte_in_a_sealed_segment_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    let path = dir.path().join("segments/0-9.rxl");
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let mut blocks = Reader::open(dir.path())
        .unwrap()
        .blocks(0, 9)
        .collect::<Vec<_>>()
        .into_iter();
    match blocks.next() {
        Some(Err(LogError::Damaged { path: named, .. })) => assert_eq!(named, path),
        other => panic!("{other:?}"),
    }
}

#[test]
fn sealing_leaves_no_open_file_and_no_temporary_file() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 0, 9);
    assert!(!dir.path().join("open.rxl").exists());
    let names: Vec<_> = std::fs::read_dir(dir.path().join("segments"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["0-9.rxl"]);
}
