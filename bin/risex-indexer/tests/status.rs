//! The status a run leaves for its readers: the tick, and the status line that must not change.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{future::pending, ops::ControlFlow, sync::Arc, time::Duration};

use alloy::primitives::B256;
use common::{
    SNAPSHOT_HASH, START, VecSource, blocks, capture, options, own_snapshot, paths, state,
    with_snapshot_block,
};
use risex_indexer::{
    drive::{Step, drive, drive_steps},
    run::BookConfigs,
    run::run_with_status,
    start::choose_start,
    status::Status,
};
use risex_source::shred::StreamStats;
use tokio::sync::mpsc;

struct NoBook;

impl BookConfigs for NoBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        pending().await
    }
}

const POLL: Duration = Duration::from_millis(10);

/// The text of the "following" lines of `log`, without the timestamp each starts with.
fn status_lines(log: &str) -> Vec<String> {
    log.lines()
        .filter(|line| line.contains("following"))
        .map(|line| line.split_once(' ').unwrap().1.to_owned())
        .collect()
}

/// A loop with no shreds and no blocks, stopped after 130 s of paused time.
async fn quiet_run(ticks: bool) -> (Vec<String>, u32) {
    let (captured, _guard) = capture();
    let (_keep, shreds) = mpsc::channel(1);
    let source = VecSource {
        blocks: Vec::new(),
        latency: Duration::ZERO,
    };
    let handle = tokio::runtime::Handle::current();
    let stop = tokio::time::sleep(Duration::from_secs(130));
    let mut ticked = 0;
    if ticks {
        let steps = async |step: Step<'_>| {
            if matches!(step, Step::Tick(_)) {
                ticked += 1;
            }
            ControlFlow::Continue(())
        };
        drive_steps(
            100,
            shreds,
            source,
            POLL,
            &handle,
            stop,
            pending(),
            String::new,
            true,
            steps,
        )
        .await
        .unwrap();
    } else {
        let on_item = async |_: &_, _: Option<_>, _: bool| ControlFlow::Continue(());
        drive(
            100,
            shreds,
            source,
            POLL,
            &handle,
            stop,
            pending(),
            String::new,
            on_item,
        )
        .await
        .unwrap();
    }
    (status_lines(&captured.log()), ticked)
}

/// With ticks the loop hands its caller a copy every five seconds and says its line every sixtieth, the
/// line the loop without ticks says: the same fields in the same order.
#[tokio::test(start_paused = true)]
async fn the_status_line_is_the_same_with_ticks_and_comes_every_minute() {
    let (without, none) = quiet_run(false).await;
    let (with, ticked) = quiet_run(true).await;
    assert_eq!(none, 0);
    assert_eq!(ticked, 25, "a tick every 5 s until the stop at 130 s");
    assert_eq!(without.len(), 2, "{without:?}");
    assert_eq!(with, without);
}

/// One run from a snapshot over two blocks that come from their receipts, stopped after 12 s of paused
/// time; with `status`, the run's figures are left there.
async fn two_blocks(status: Option<Arc<Status>>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = own_snapshot(dir.path());
    risex_store::write(&snapshot, 4153, START - 1, SNAPSHOT_HASH, 999, &state()).unwrap();
    let start = choose_start(Some(&snapshot), None).unwrap();
    let source = VecSource {
        blocks: with_snapshot_block(blocks(2)),
        latency: Duration::ZERO,
    };
    let (_keep, shreds) = mpsc::channel(1);
    let report = Box::pin(run_with_status(
        &paths(dir.path()),
        &options(),
        start,
        shreds,
        source,
        &NoBook,
        tokio::time::sleep(Duration::from_secs(12)),
        pending(),
        None,
        status,
    ))
    .await
    .unwrap();
    // Timings differ from one run to the next; every count is the report.
    let mut report = serde_json::to_value(&report).unwrap();
    report.as_object_mut().unwrap().remove("latency");
    report.to_string()
}

/// A run that is given a status leaves its figures there, and its report is the report of one that is not.
#[tokio::test(start_paused = true)]
async fn a_run_leaves_its_figures_in_the_status_and_its_report_is_unchanged() {
    let status = Arc::new(Status::new(Arc::new(StreamStats::default())));
    let with = two_blocks(Some(Arc::clone(&status))).await;
    let without = two_blocks(None).await;
    assert_eq!(with, without);
    let read = status.read();
    let ticked = read.ticked.expect("two ticks passed in 12 s");
    assert_eq!(ticked.drive.blocks, 2);
    assert_eq!(ticked.drive.orderer.seals_from_receipts, 2);
    assert_eq!(read.cleared, START + 1);
    assert_eq!((read.stopped, read.condemned), (None, None));
}
