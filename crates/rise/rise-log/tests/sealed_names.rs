//! Listing the sealed segments by file name alone.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{fs, path::Path};

use common::{append, seal, seal_to};
use rise_log::{Misnamed, Reader, sealed_names, warn_misnamed};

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

/// Names that parse as a range but are not the name the writer gives it (`sealed_path`): `Reader::list` opens a
/// segment under the writer's name, so listing one of these would read a file that is not there.
const STRAYS: [&str; 5] = [
    "007-010.rxl",
    "+7-10.rxl",
    "1-05.rxl",
    "01-5.rxl",
    "+1-5.rxl",
];

fn write_strays(dir: &Path) {
    for name in STRAYS {
        fs::write(dir.join("segments").join(name), b"x").unwrap();
    }
}

/// A foreign file, like `notes.txt`: not listed by `sealed_names`, by `open` or by `open_lenient`, and no error.
#[test]
fn a_name_the_writer_does_not_give_is_not_a_sealed_segment() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 1, 5);
    write_strays(dir.path());
    assert_eq!(sealed_names(dir.path()).unwrap(), vec![(1, 5)]);
    assert_eq!(Reader::open(dir.path()).unwrap().sealed(), vec![(1, 5)]);
    let (reader, skipped) = Reader::open_lenient(dir.path()).unwrap();
    assert_eq!(reader.sealed(), vec![(1, 5)]);
    assert!(skipped.is_empty());
}

/// What each of [`STRAYS`] should be called, and whether the listed segments already cover the range it claims: the
/// segment `1-5.rxl` covers 1-5, nothing covers 7-10.
const RIGHT: [(&str, bool); 5] = [
    ("7-10.rxl", false),
    ("7-10.rxl", false),
    ("1-5.rxl", true),
    ("1-5.rxl", true),
    ("1-5.rxl", true),
];

/// A name that reads as a range but is not its name is reported with the name it should have, and whether the listed
/// segments already cover its range (then the file is to be removed; else renamed), by `open` and by `open_lenient`;
/// other files in `segments/` are not.
#[test]
fn a_misnamed_segment_file_is_reported_and_a_foreign_one_is_not() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 1, 5);
    write_strays(dir.path());
    for foreign in ["notes.txt", "x-y.rxl", "1-5.rxl.tmp", "1-5", "-5.rxl"] {
        fs::write(dir.path().join("segments").join(foreign), b"x").unwrap();
    }
    let mut want: Vec<_> = STRAYS
        .iter()
        .zip(RIGHT)
        .map(|(stray, (right, held))| Misnamed {
            path: dir.path().join("segments").join(stray),
            right: right.to_string(),
            held,
        })
        .collect();
    want.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(Reader::open(dir.path()).unwrap().misnamed(), want);
    assert_eq!(Reader::open_lenient(dir.path()).unwrap().0.misnamed(), want);
}

/// "Remove it" is for a stray whose claimed range the listed segments already cover, not only one whose exact right
/// name is listed: `0101-0200.rxl` beside `1-1000.rxl` would, renamed, add an overlapping segment. A range that
/// sticks out of the coverage is not covered, and one spanning two segments that touch is.
#[test]
fn a_misnamed_file_is_held_when_the_listed_segments_cover_its_range() {
    let dir = tempfile::tempdir().unwrap();
    seal_to(dir.path(), 1, 500);
    seal_to(dir.path(), 501, 1000);
    let segments = dir.path().join("segments");
    let held = [
        ("0101-0200.rxl", "101-200.rxl", true),
        ("0400-0600.rxl", "400-600.rxl", true),
        ("0900-1100.rxl", "900-1100.rxl", false),
        ("02001-2002.rxl", "2001-2002.rxl", false),
    ];
    for (stray, _, _) in held {
        fs::write(segments.join(stray), b"x").unwrap();
    }
    let reader = Reader::open(dir.path()).unwrap();
    let got: Vec<_> = reader
        .misnamed()
        .iter()
        .map(|m| (m.path.clone(), m.right.clone(), m.held))
        .collect();
    let mut want: Vec<_> = held
        .iter()
        .map(|&(stray, right, held)| (segments.join(stray), right.to_string(), held))
        .collect();
    want.sort();
    assert_eq!(got, want);
}

/// The open file's blocks are held too: a stray whose range lies inside them is to be removed, not renamed, and one
/// that reaches past the open file's last block is not covered.
#[test]
fn a_misnamed_file_is_held_when_the_open_file_covers_its_range() {
    let dir = tempfile::tempdir().unwrap();
    drop(append(dir.path(), 1, 10));
    let segments = dir.path().join("segments");
    for stray in ["01-05.rxl", "05-12.rxl"] {
        fs::write(segments.join(stray), b"x").unwrap();
    }
    let reader = Reader::open(dir.path()).unwrap();
    let got: Vec<_> = reader
        .misnamed()
        .iter()
        .map(|m| (m.right.clone(), m.held))
        .collect();
    assert_eq!(
        got,
        [
            ("1-5.rxl".to_string(), true),
            ("5-12.rxl".to_string(), false)
        ]
    );
}

/// A log whose files are all named as the writer names them reports none.
#[test]
fn a_log_without_misnamed_files_reports_none() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 1, 5);
    assert!(Reader::open(dir.path()).unwrap().misnamed().is_empty());
}

/// A directory with only such names holds no segment: a gap for the backfill, not an error that stops every reader.
#[test]
fn a_directory_of_only_such_names_lists_nothing() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("segments")).unwrap();
    write_strays(dir.path());
    assert!(sealed_names(dir.path()).unwrap().is_empty());
    assert!(Reader::open(dir.path()).unwrap().sealed().is_empty());
    let (reader, skipped) = Reader::open_lenient(dir.path()).unwrap();
    assert!(reader.sealed().is_empty() && skipped.is_empty());
}

/// A segment file that cannot be read says which one (a dangling link stands for a file that cannot be opened).
#[test]
fn an_unreadable_segment_is_an_error_naming_its_file() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("segments")).unwrap();
    std::os::unix::fs::symlink(
        dir.path().join("nowhere"),
        dir.path().join("segments/1-5.rxl"),
    )
    .unwrap();
    let error = Reader::open(dir.path()).err().unwrap().to_string();
    assert!(error.contains("1-5.rxl"), "{error}");
}

/// The same for a segment that was listed and is gone when its blocks are read.
#[test]
fn a_segment_gone_when_read_is_an_error_naming_its_file() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 1, 5);
    let reader = Reader::open(dir.path()).unwrap();
    fs::remove_file(dir.path().join("segments/1-5.rxl")).unwrap();
    let error = reader
        .blocks(1, 5)
        .next()
        .unwrap()
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("1-5.rxl"), "{error}");
}

/// The names the writer gives are listed, however they look: a one-block segment, block 0, and blocks above 2^53
/// (which a float cannot hold), whose file exists under that name.
#[test]
fn the_names_the_writer_gives_are_listed() {
    let big = (1_u64 << 53) + 1;
    let want = vec![(0, 0), (5, 5), (big, big + 2)];
    let dir = tempfile::tempdir().unwrap();
    for &(first, last) in &want {
        seal(dir.path(), first, last);
    }
    assert_eq!(sealed_names(dir.path()).unwrap(), want);
    assert_eq!(Reader::open(dir.path()).unwrap().sealed(), want);
    assert!(Reader::open(dir.path()).unwrap().misnamed().is_empty());
    for (first, last) in want {
        assert!(rise_log::sealed_path(dir.path(), first, last).exists());
    }
}

/// A stray in `dir` that no listing has met. The memo is process-wide, and `cargo test` runs the tests of a binary
/// in one process: each test passes a directory of its own, so no other test has said its path.
fn nowhere(dir: &Path, held: bool) -> Misnamed {
    Misnamed {
        path: dir.join("segments/007-010.rxl"),
        right: "7-10.rxl".to_string(),
        held,
    }
}

/// `warn_misnamed` says each file once for the life of the process, and returns how many it said just now.
#[test]
fn a_file_is_said_once() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(warn_misnamed("segments", &[nowhere(dir.path(), false)]), 1);
    assert_eq!(warn_misnamed("segments", &[nowhere(dir.path(), false)]), 0);
}

/// "Rename it" is right while the right name is not there. Once it is (a backfill wrote it), renaming the stray
/// would replace that segment, and the advice is to remove the stray: said again, once.
#[test]
fn a_file_is_said_again_when_its_advice_changes() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(warn_misnamed("segments", &[nowhere(dir.path(), false)]), 1);
    assert_eq!(warn_misnamed("segments", &[nowhere(dir.path(), true)]), 1);
    assert_eq!(warn_misnamed("segments", &[nowhere(dir.path(), true)]), 0);
}

/// The listing itself says what is misnamed, whoever lists the log: `open`, `refresh` (the API's every two
/// seconds, the index builder's every pass) and `open_lenient`. A file the listing said is said already, so
/// `warn_misnamed` of it returns 0.
#[test]
fn the_listing_says_each_misnamed_file() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 1, 5);
    write_strays(dir.path());
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(warn_misnamed("segments", reader.misnamed()), 0, "open");
    // A file that was not there at the first listing is said by the listing that finds it.
    fs::write(dir.path().join("segments/02-03.rxl"), b"x").unwrap();
    let refreshed = reader.refresh().unwrap();
    assert_eq!(refreshed.misnamed().len(), STRAYS.len() + 1);
    assert_eq!(
        warn_misnamed("segments", refreshed.misnamed()),
        0,
        "refresh"
    );
    fs::write(dir.path().join("segments/04-05.rxl"), b"x").unwrap();
    let (lenient, _) = Reader::open_lenient(dir.path()).unwrap();
    assert_eq!(
        warn_misnamed("segments", lenient.misnamed()),
        0,
        "open_lenient"
    );
}
