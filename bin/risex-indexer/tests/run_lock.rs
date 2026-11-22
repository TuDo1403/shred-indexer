//! A second run on the same files is refused by the lock before it asks the node for anything: with
//! `--import` it would otherwise write the first run's `--out-snapshot` before finding out.
#![allow(clippy::unwrap_used, missing_docs)]

use std::process::Command;

use risex_indexer::run::RunPaths;

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mainnet.toml");
const ROOTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit/roots.toml");
const LAYOUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../audit/layout/layout.json"
);

#[test]
fn a_held_lock_refuses_the_run_before_the_node_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RunPaths {
        out_snapshot: dir.path().join("out.snap"),
        out: dir.path().join("out"),
        log: Some(dir.path().join("log")),
    };
    let _held = paths.lock().unwrap();
    // Nothing listens on port 1: a run that got as far as the node would fail on `eth_chainId`.
    let output = Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
        .args(["run", "--import", "--config", CONFIG])
        .args(["--layout", LAYOUT, "--roots", ROOTS])
        .args(["--rpc", "http://127.0.0.1:1", "--ws", "ws://127.0.0.1:1"])
        .arg("--log")
        .arg(paths.log.as_ref().unwrap())
        .arg("--out-snapshot")
        .arg(&paths.out_snapshot)
        .arg("--out")
        .arg(&paths.out)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("held by another process"), "{stderr}");
    assert!(!stderr.contains("eth_chainId"), "{stderr}");
}
