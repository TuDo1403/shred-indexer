//! The log directory's lock: one way to take it, one text when it is refused.
#![allow(missing_docs, clippy::unwrap_used)]

use rise_log::{LOCK, LogError, OPEN_FILE, SEGMENTS_DIR, is_log, lock, require_log};

#[test]
fn a_held_log_directory_is_refused_by_name_until_the_holder_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let held = lock(&log).unwrap();
    assert!(log.join(LOCK).exists());
    let error = lock(&log).unwrap_err();
    assert!(
        matches!(&error, LogError::Held(dir) if dir == &log),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        format!(
            "log directory {} is held by a live run or another writer ({LOCK}): stop it, or wait for it, \
             before writing to it",
            log.display()
        )
    );
    drop(held);
    lock(&log).unwrap();
}

#[test]
fn a_log_directory_that_cannot_be_locked_says_which_file() {
    let dir = tempfile::tempdir().unwrap();
    // A file where the directory should be: the lock file cannot be made.
    let blocker = dir.path().join("log");
    std::fs::write(&blocker, b"").unwrap();
    let error = lock(&blocker).unwrap_err();
    assert!(matches!(error, LogError::Io(_)), "{error}");
    assert!(error.to_string().contains("LOCK"), "{error}");
}

/// A directory is a log when it holds `segments/` or the open segment, and nothing is made in it to find out.
#[test]
fn a_directory_is_a_log_when_it_holds_segments_or_the_open_segment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    for (name, make) in [(SEGMENTS_DIR, true), (OPEN_FILE, false)] {
        let error = require_log(&log).unwrap_err();
        assert!(
            matches!(&error, LogError::NotALog(at) if at == &log),
            "{error}"
        );
        std::fs::create_dir_all(&log).unwrap();
        assert!(matches!(require_log(&log), Err(LogError::NotALog(_))));
        assert_eq!(std::fs::read_dir(&log).unwrap().count(), 0);
        if make {
            std::fs::create_dir(log.join(name)).unwrap();
        } else {
            std::fs::write(log.join(name), b"").unwrap();
        }
        require_log(&log).unwrap();
        std::fs::remove_dir_all(&log).unwrap();
    }
}

/// A path that cannot be looked at is the disk's error naming it, not "not a log".
#[test]
fn a_path_that_cannot_be_looked_at_is_an_io_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("file");
    std::fs::write(&blocker, b"").unwrap();
    let error = require_log(&blocker.join("log")).unwrap_err();
    assert!(matches!(error, LogError::Io(_)), "{error}");
    assert!(
        error.to_string().contains(&blocker.display().to_string()),
        "{error}"
    );
}

/// `is_log` is the one answer `require_log` refuses on: either mark makes a log (the open segment alone too), nothing
/// found is `false`, and a path that cannot be looked at is the disk's error and never `false`.
#[test]
fn is_log_finds_either_mark_and_does_not_read_a_disk_error_as_no() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path();
    assert!(!is_log(&log.join("missing")).unwrap());
    assert!(!is_log(log).unwrap());
    std::fs::write(log.join(OPEN_FILE), b"").unwrap();
    assert!(is_log(log).unwrap(), "the open segment alone");
    std::fs::remove_file(log.join(OPEN_FILE)).unwrap();
    std::fs::create_dir(log.join(SEGMENTS_DIR)).unwrap();
    assert!(is_log(log).unwrap(), "the segments directory alone");
    let blocker = log.join("file");
    std::fs::write(&blocker, b"").unwrap();
    assert!(matches!(is_log(&blocker.join("log")), Err(LogError::Io(_))));
}

/// `segments` counts as a directory and the open segment as a file: a plain file named `segments`, or a directory
/// named `open.rxl`, makes no log.
#[test]
fn a_file_named_segments_or_a_directory_named_open_is_no_log() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(SEGMENTS_DIR), b"").unwrap();
    assert!(matches!(require_log(dir.path()), Err(LogError::NotALog(_))));
    std::fs::remove_file(dir.path().join(SEGMENTS_DIR)).unwrap();
    std::fs::create_dir(dir.path().join(OPEN_FILE)).unwrap();
    assert!(matches!(require_log(dir.path()), Err(LogError::NotALog(_))));
}
