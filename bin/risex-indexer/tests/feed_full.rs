//! The sealed side's full set: with a feed, every `feed_full_every` sealed blocks the sealed state's records are
//! written beside the ring for the ring's run, as of the block; none is written once the run is condemned, and
//! with no feed there is none.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{future::pending, path::Path, time::Duration};

use alloy::primitives::Address;
use common::{
    POLL, RunReport, START, VecSource, blocks, deposit, glue, monitor_options, paths, shreds,
    start_from, with_snapshot_block,
};
use rise_engine::run::{OnError, RunOptions};
use rise_feed::{
    Reader,
    frame::Frame,
    full::{full_path, read_full},
};
use rise_plugin::At;
use rise_source::Block;
use risex_indexer::glue::NodeReads;
use risex_indexer::monitor::MonitorOptions;
use risex_risk::{RING_ID, RiskItem};

struct NoGrids;

impl NodeReads for NoGrids {
    async fn book_config(&self, _: u16, _: alloy::primitives::B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no market was opened"))
    }
}

async fn run_over(
    dir: &Path,
    blocks: Vec<Block>,
    on_error: OnError,
    feed: bool,
    every: u64,
) -> RunReport {
    let snapshot = dir.join("in.snap");
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        START - 1,
        common::SNAPSHOT_HASH,
        999,
        &common::state(),
    )
    .unwrap();
    let monitor = MonitorOptions {
        queue: 64,
        shard_queue: 1_024,
        feed: feed.then(|| (dir.join("updates.ring"), 1 << 20)),
        ..monitor_options()
    };
    let options = RunOptions {
        on_error,
        feed_full_every: every,
        ..common::options()
    };
    common::run_started(
        &paths(dir),
        start_from(Some(&snapshot), None),
        VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: POLL,
        },
        shreds(&blocks),
        &options,
        glue(NoGrids).with_monitor(Some(monitor)),
        tokio::time::sleep(Duration::from_secs(5)),
        pending(),
        None,
    )
    .await
    .unwrap()
}

#[test]
fn the_full_set_is_of_the_last_multiple_and_holds_the_sealed_records_of_that_block() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let ring = dir.path().join("updates.ring");
        let report = run_over(dir.path(), blocks(7), OnError::Continue, true, 7).await;
        assert!(report.states_equal);
        let set = read_full::<RiskItem>(&full_path(&ring), RING_ID).unwrap();
        assert_eq!(set.block, START + 6, "the seventh sealed block");
        assert_eq!(
            set.run,
            Reader::attach(&ring, RING_ID).unwrap().run_id(),
            "the ring's run"
        );
        // The run ended at that block, so the sealed state it wrote is the state the full set is of.
        let (_, ended) = rise_store::read::<risex_state::state::State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        let (_, items) = risex_testkit::publish::started(&ended);
        let commit = Frame::Commit {
            at: At {
                block: START + 6,
                tx: 0,
            },
            wall_ns: 0,
        };
        let expected: Vec<Frame<RiskItem>> = std::iter::once(Frame::Reset)
            .chain(items.into_iter().map(Frame::Record))
            .chain(std::iter::once(commit))
            .collect();
        assert_eq!(set.frames, expected);
    });
}

#[test]
fn a_condemned_run_writes_no_full_set_from_the_cause_on() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(5);
        // A deposit to an address nobody registered: the sealed side counts a cause in block START + 2 and, with
        // `Continue`, goes on past it.
        blocks[2].txs = vec![deposit(0x33, Address::repeat_byte(0xbb))];
        run_over(dir.path(), blocks, OnError::Continue, true, 1).await;
        let set =
            read_full::<RiskItem>(&full_path(&dir.path().join("updates.ring")), RING_ID).unwrap();
        assert!(
            set.block < START + 2,
            "a full set of block {} was written at or after the cause",
            set.block
        );
    });
}

#[test]
fn without_a_feed_there_is_no_full_set() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        run_over(dir.path(), blocks(4), OnError::Continue, false, 1).await;
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(|name| !name.contains(".full")),
            "{names:?}"
        );
    });
}

/// `--feed-full-every` is for the full set beside the feed's ring: without `--feed` it is refused at the start.
#[test]
fn the_full_set_flag_needs_the_feed() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
        .args(["run", "--monitor", "--feed-full-every", "5"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr).unwrap().contains("--feed"));
}
