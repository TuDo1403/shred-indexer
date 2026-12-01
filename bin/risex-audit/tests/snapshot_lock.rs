//! Every command that writes a snapshot path the operator names takes `<path>.lock` first, as the live run does for
//! its `--out-snapshot`: with the lock held it is refused, before it reads, asks the node or writes anything.
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::{Path, PathBuf};

use rise_store::FileLock;
use risex_audit::{
    bootstrap::{self, BootstrapArgs},
    ctx::ChainArgs,
    dropbooks::{self, DropBooksArgs},
    history::{self, StateAtArgs},
    shadow::{self, ShadowArgs},
    shreds::{self, CheckArgs},
};

/// Holds the lock the live run holds on a snapshot at `dir/out.snap`; returns the snapshot's path with the lock.
/// Every other path the commands are given does not exist: a command that read one would fail on it, not on the lock.
fn held(dir: &Path) -> (PathBuf, FileLock) {
    let lock = FileLock::acquire(&dir.join("out.snap.lock")).unwrap();
    (dir.join("out.snap"), lock)
}

/// The error is the lock's, naming the lock file.
fn assert_refused(error: &eyre::Report) {
    let text = format!("{error:#}");
    assert!(
        text.contains("out.snap.lock is held by another process"),
        "{text}"
    );
}

#[tokio::test]
async fn bootstrap_is_refused_while_its_out_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _held) = held(dir.path());
    let none = PathBuf::from("none");
    let error = bootstrap::run(BootstrapArgs {
        chain: ChainArgs {
            config: none.clone(),
            roots: none.clone(),
            layout: none.clone(),
            rpc: "http://127.0.0.1:1".parse().unwrap(),
        },
        block: 1,
        relayers: None,
        versions: none,
        out,
        http_batches: false,
    })
    .await
    .unwrap_err();
    assert_refused(&error);
}

#[test]
fn drop_books_is_refused_while_its_out_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _held) = held(dir.path());
    let error = dropbooks::run(&DropBooksArgs {
        snapshot: "none".into(),
        largest: 1,
        out,
    })
    .unwrap_err();
    assert_refused(&error);
}

#[test]
fn history_state_at_is_refused_while_its_out_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let (out_snapshot, _held) = held(dir.path());
    let error = history::state_at(&StateAtArgs {
        log: "none".into(),
        block: 1,
        tx: None,
        out_snapshot,
    })
    .unwrap_err();
    assert_refused(&error);
}

#[tokio::test]
async fn shadow_is_refused_while_its_out_snapshot_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let (out_snapshot, _held) = held(dir.path());
    let error = shadow::run(ShadowArgs {
        snapshot: "none".into(),
        dir: Some("none".into()),
        log: None,
        config: None,
        from: 1,
        to: 1,
        out_snapshot,
        out: dir.path().join("out"),
    })
    .await
    .unwrap_err();
    assert_refused(&error);
}

#[test]
fn shreds_check_is_refused_while_its_out_snapshot_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let (out_snapshot, _held) = held(dir.path());
    let none = PathBuf::from("none");
    let error = shreds::check(&CheckArgs {
        config: none.clone(),
        roots: none.clone(),
        layout: none.clone(),
        snapshot: none.clone(),
        frames: none,
        out: dir.path().join("out"),
        patch: false,
        out_snapshot: Some(out_snapshot),
        out_hash: None,
    })
    .unwrap_err();
    assert_refused(&error);
}
