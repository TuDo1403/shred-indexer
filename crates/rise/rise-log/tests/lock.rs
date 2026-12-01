//! The log directory's lock: one way to take it, one text when it is refused.
#![allow(missing_docs, clippy::unwrap_used)]

use rise_log::{LOCK, LogError, lock};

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
