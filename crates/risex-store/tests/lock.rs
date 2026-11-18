//! The lock a writer holds on its files: one process at a time, released when it ends.
#![allow(missing_docs, clippy::unwrap_used)]

use risex_store::{FileLock, LockError};

#[test]
fn a_second_lock_on_a_held_file_is_refused_until_the_first_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub/LOCK");
    let first = FileLock::acquire(&path).unwrap();
    assert!(matches!(
        FileLock::acquire(&path),
        Err(LockError::Held(held)) if held == path
    ));
    drop(first);
    // The file stays: the lock is the operating system's, not the file's existence, so a file left by a
    // process that died blocks nobody.
    assert!(path.exists());
    FileLock::acquire(&path).unwrap();
}
