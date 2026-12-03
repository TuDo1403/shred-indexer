//! What an operator sees of a run that goes wrong: the dead shard in the log, the report in `--out`.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    sync::{Arc, Mutex},
    time::Duration,
};

use alloy::primitives::B256;
use common::{
    VecSource, blocks, capture, glue, monitor_options, options, run_from_logged, shreds,
    with_snapshot_block,
};
use rise_engine::run::write_report_file;
use risex_indexer::glue::NodeReads;
use risex_indexer::monitor::MonitorOptions;

struct NoBook;

impl NodeReads for NoBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        pending().await
    }
}

/// A lock a thread panicked holding: the shard that is held by it panics at its next message.
fn poisoned() -> Arc<Mutex<()>> {
    let lock = Arc::new(Mutex::new(()));
    let held = Arc::clone(&lock);
    let _ = std::thread::spawn(move || {
        let _guard = held.lock().unwrap();
        panic!("poisoning the hold");
    })
    .join();
    lock
}

/// A shard thread that dies is named in the log where the run finds out, at `error`, and the run ends with it.
#[test]
fn a_dead_shard_is_logged_where_it_is_found() {
    common::real_time_test(|| async {
        let (captured, _guard) = capture();
        let dir = tempfile::tempdir().unwrap();
        let monitor = MonitorOptions {
            shards: 2,
            shard_hold: Some((poisoned(), None)),
            ..monitor_options()
        };
        let blocks = with_snapshot_block(blocks(30));
        let ended = run_from_logged(
            dir.path(),
            VecSource {
                blocks: blocks.clone(),
                latency: Duration::from_millis(20),
            },
            shreds(&blocks[1..]),
            &options(),
            glue(NoBook).with_monitor(Some(monitor)),
            tokio::time::sleep(Duration::from_secs(3)),
            pending(),
            None,
        )
        .await;
        let log = captured.log();
        assert!(
            log.lines().any(|l| l.contains("ERROR")
                && l.contains("of a critical plugin")
                && l.contains("ended: its output stopped")),
            "{log}"
        );
        assert!(
            ended
                .unwrap_err()
                .to_string()
                .contains("ended: its output stopped")
        );
    });
}

#[test]
fn the_report_file_is_written_into_a_directory_that_does_not_exist_yet() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("a/b");
    write_report_file(&out, "{\"error\": \"x\"}");
    assert_eq!(
        std::fs::read_to_string(out.join("report.json")).unwrap(),
        "{\"error\": \"x\"}"
    );
}

/// A report that cannot be written is a warning, not a panic: the run's exit code does not depend on it.
#[test]
fn an_unwritable_report_is_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a_file");
    std::fs::write(&file, "x").unwrap();
    write_report_file(&file.join("under"), "{}");
}

/// The monitor opens its output under `--out` before the run writes anything there: taking the run's locks
/// makes the directory, so a first start in an empty volume does not fail on it (found running the image).
#[test]
fn taking_the_locks_makes_the_out_directory() {
    let dir = tempfile::tempdir().unwrap();
    let paths = rise_engine::run::RunPaths {
        out_snapshot: dir.path().join("state.snap"),
        out: dir.path().join("out"),
        log: None,
    };
    let _held = paths.lock().unwrap();
    assert!(dir.path().join("out").is_dir());
}
