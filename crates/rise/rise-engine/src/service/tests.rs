#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn index_progress_moves_the_covered_block_and_counts_no_pass() {
    let service = Service::default();
    service.index_progressed(42);
    service.index_progressed(41);
    let f = service.figures();
    assert_eq!((f.index_covered_block, f.index_passes), (42, 0));
}

#[test]
fn a_reducer_string_makes_a_file_name_that_holds() {
    assert_eq!(
        file_safe("0.1.0+contracts-v0.1.31+state-5"),
        "0.1.0+contracts-v0.1.31+state-5"
    );
    assert_eq!(file_safe("../a/b c"), ".._a_b_c");
    assert_eq!(file_safe(&"x".repeat(300)).len(), 64);
}

/// A snapshot or a kept copy that cannot be looked at is the disk's error: the snapshot is not taken for "nothing
/// to keep" before an import replaces it, and a kept copy is not taken for "not kept yet" and written over.
#[cfg(unix)]
#[test]
fn a_path_that_cannot_be_looked_at_is_an_error_and_not_nothing_to_keep() {
    let dir = tempfile::tempdir().unwrap();
    let data = DataDir(dir.path().to_path_buf());
    // A link to itself: looking at it fails with ELOOP, which is not "not found".
    std::os::unix::fs::symlink(data.snapshot(), data.snapshot()).unwrap();
    let error = data.keep_aside_as("kept").unwrap_err();
    assert_ne!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(error.to_string().contains("state.snap"), "{error}");
    std::fs::remove_file(data.snapshot()).unwrap();
    std::fs::write(data.snapshot(), b"state").unwrap();
    let to = dir.path().join("state.snap.kept");
    std::os::unix::fs::symlink(&to, &to).unwrap();
    data.keep_aside_as("kept").unwrap_err();
    assert!(
        to.symlink_metadata().unwrap().is_symlink(),
        "left as it was"
    );
}

/// A dangling symlink at the kept name is not there (`try_exists` follows it) and `hard_link` fails, so the copy
/// runs.
#[cfg(unix)]
#[test]
fn a_snapshot_is_copied_whole_where_a_link_cannot_be_made() {
    let dir = tempfile::tempdir().unwrap();
    let data = DataDir(dir.path().to_path_buf());
    std::fs::write(data.snapshot(), b"state").unwrap();
    let to = dir.path().join("state.snap.kept");
    std::os::unix::fs::symlink(dir.path().join("nowhere"), &to).unwrap();
    data.keep_aside_as("kept").unwrap();
    assert!(!to.symlink_metadata().unwrap().is_symlink());
    assert_eq!(std::fs::read(&to).unwrap(), b"state");
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["state.snap", "state.snap.kept"]);
}
