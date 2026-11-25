//! Listing the sealed segments by file name alone.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{append, seal};
use risex_log::{Reader, sealed_names};

/// Same list, same order as the reader, though no file is opened: a backfill's newest-first segments come out
/// ascending.
#[test]
fn sealed_names_lists_what_the_reader_lists() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 201, 300);
    seal(dir.path(), 101, 200);
    seal(dir.path(), 301, 310);
    drop(append(dir.path(), 311, 311));
    let want = vec![(101, 200), (201, 300), (301, 310)];
    assert_eq!(sealed_names(dir.path()).unwrap(), want);
    assert_eq!(Reader::open(dir.path()).unwrap().sealed(), want);
}

#[test]
fn sealed_names_of_a_log_without_segments_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    assert!(sealed_names(dir.path()).unwrap().is_empty());
}

#[test]
fn sealed_names_ignores_other_files() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 1, 5);
    std::fs::write(dir.path().join("segments").join("notes.txt"), b"x").unwrap();
    assert_eq!(sealed_names(dir.path()).unwrap(), vec![(1, 5)]);
}
