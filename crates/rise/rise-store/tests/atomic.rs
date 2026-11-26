//! The durable write with several writers, and the directories it makes.
#![allow(clippy::unwrap_used, missing_docs)]

use std::thread;

use rise_store::write_atomic;

/// Writers of one path each replace it whole: none fails because another renamed its temporary file, and the
/// file is one writer's bytes, never a mix.
#[test]
fn concurrent_writers_of_one_path_leave_one_whole_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.json");
    let writers: Vec<_> = (0..8u8)
        .map(|w| {
            let path = path.clone();
            thread::spawn(move || {
                for _ in 0..100 {
                    write_atomic(&path, &vec![w; 50_000]).unwrap();
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len(), 50_000);
    assert!(bytes.iter().all(|b| *b == bytes[0]));
    // Nothing but the file is left behind.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

/// A write into a directory that does not exist yet makes it, with its parents.
#[test]
fn a_write_makes_its_missing_directories() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x/y/a.json");
    write_atomic(&path, b"bytes").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"bytes");
}
