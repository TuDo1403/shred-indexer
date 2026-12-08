//! The lock a writer holds on its files: one process at a time, released when it ends.
#![allow(missing_docs, clippy::unwrap_used)]

use rise_store::{FileLock, LockError, lock_snapshot};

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

#[test]
fn wait_takes_the_lock_once_the_holder_lets_go() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("LOCK");
    let first = FileLock::acquire(&path).unwrap();
    let waiter = std::thread::spawn(move || FileLock::wait(&path).map(drop));
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(!waiter.is_finished());
    drop(first);
    waiter.join().unwrap().unwrap();
}

#[test]
fn a_snapshot_is_locked_by_a_file_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub/state.snap");
    let lock = dir.path().join("sub/state.snap.lock");
    let first = lock_snapshot(&path).unwrap();
    assert!(lock.exists());
    assert!(matches!(lock_snapshot(&path), Err(LockError::Held(held)) if held == lock));
    drop(first);
    lock_snapshot(&path).unwrap();
}
