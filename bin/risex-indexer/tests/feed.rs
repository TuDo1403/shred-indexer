//! The feed inside the run: a mirror over the ring holds the units the run ended with, the report and the
//! status line carry the feed's counts only when there is a feed, and without one nothing changes.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{future::pending, path::Path, time::Duration};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use common::{
    ALICE, CM, POLL, RunReport, SNAPSHOT_HASH, START, TOKEN, VecSource, deposit, glue,
    monitor_options, paths, risk, shreds, start_from, with_snapshot_block,
};
use rise_engine::live::Live;
use rise_engine::run::{OnError, RunOptions};
use rise_feed::{Mirror, Step};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::WithdrawnCollateral;
use risex_indexer::glue::NodeReads;
use risex_indexer::monitor::MonitorOptions;
use risex_risk::{RING_ID, mirror_worker};
use risex_state::state::State;

const BOB: Address = Address::repeat_byte(0xbb);

/// Alice (user 9) and Bob (user 10), and a token with 6 decimals.
fn state() -> State {
    let mut state = common::state();
    state.register(BOB, 10);
    state
}

/// Bob withdraws more than he has: his Cross balance is negative with no margin to cover it.
fn withdrawal(seed: u8, sender: Address) -> TxLogs {
    let event = WithdrawnCollateral {
        sender,
        to: sender,
        token: TOKEN,
        amount: U256::from(3_000_000),
    };
    TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(seed),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log {
            address: CM,
            data: event.encode_log_data(),
        }],
    }
}

/// Block 100 deposits to Alice; each later block withdraws from a user that has nothing.
fn blocks(count: u8) -> Vec<Block> {
    (0..count)
        .map(|i| Block {
            parent_hash: None,
            number: START + u64::from(i),
            hash: B256::repeat_byte(i + 1),
            timestamp: 1_000 + u64::from(i),
            txs: vec![if i == 0 {
                deposit(1, ALICE)
            } else {
                withdrawal(i + 1, if i % 2 == 1 { BOB } else { ALICE })
            }],
        })
        .collect()
}

struct NoGrids;

impl NodeReads for NoGrids {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no market was opened"))
    }
}

async fn run_over(dir: &Path, monitor: MonitorOptions) -> RunReport {
    let blocks = blocks(3);
    let snapshot = dir.join("in.snap");
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        START - 1,
        SNAPSHOT_HASH,
        999,
        &state(),
    )
    .unwrap();
    let options = RunOptions {
        on_error: OnError::Continue,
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
fn a_mirror_over_the_ring_of_a_run_holds_the_units_the_run_ended_with() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let ring = dir.path().join("updates.ring");
        let report = run_over(
            dir.path(),
            MonitorOptions {
                queue: 64,
                shard_queue: 1_024,
                feed: Some((ring.clone(), 1 << 20)),
                ..monitor_options()
            },
        )
        .await;
        let monitor = report.host.unwrap();
        assert!(report.states_equal);
        assert_eq!(risk(&monitor).units_now, 1, "Bob is in closeout");
        assert!(monitor.feed_frames > 3 && monitor.feed_words > monitor.feed_frames);
        assert_eq!(monitor.feed_lost, 0);
        let mut mirror = Mirror::open(&ring, RING_ID, mirror_worker(true)).unwrap();
        let mut commits = 0;
        loop {
            match mirror.step().unwrap() {
                Step::Idle => break,
                Step::Committed { .. } => commits += 1,
                Step::Applied => {}
            }
        }
        assert!(
            commits >= 3,
            "the opening set's commit and a commit per transaction"
        );
        assert_eq!(
            mirror.worker().shard().units().len() as u64,
            risk(&monitor).units_now
        );
        let (_, ended) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(
            mirror.worker().shard().units(),
            risex_testkit::reference_units(&ended, true)
        );
    });
}

#[test]
fn without_a_feed_the_report_and_the_status_line_say_nothing_of_one() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let report = run_over(
            dir.path(),
            MonitorOptions {
                queue: 64,
                shard_queue: 1_024,
                ..monitor_options()
            },
        )
        .await;
        let json = serde_json::to_string(&report.host.unwrap()).unwrap();
        assert!(!json.contains("feed"), "{json}");
        assert_eq!(
            Live::default().to_string(),
            "queue_overflows=0 shard_overflows=0 shard_resets=0 suspect_periods=0"
        );
        let on = Live {
            feed: true,
            ..Live::default()
        };
        assert_eq!(
            on.to_string(),
            "queue_overflows=0 shard_overflows=0 shard_resets=0 suspect_periods=0 \
         feed_frames=0 feed_words=0 feed_lost=0"
        );
    });
}

/// `--feed` is for risk's updates: without `--monitor` or `--plugin risk` it is refused before anything starts, and
/// so is `--feed-size` without `--feed`.
#[test]
fn the_feed_flags_need_risk_and_each_other() {
    let run = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
            .arg("run")
            .args([
                "--config=/nonexistent/c.toml",
                "--ws=ws://127.0.0.1:1",
                "--rpc=http://127.0.0.1:1",
                "--snapshot=/nonexistent/s",
                "--out-snapshot=/nonexistent/o",
                "--out=/nonexistent/out",
            ])
            .args(args)
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    // In a directory of its own: a regression that makes the ring is cleaned up with it, and fails no later run.
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("never-created.ring");
    let (code, stderr) = run(&["--feed", ring.to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(
        stderr.contains("--monitor") && stderr.contains("--plugin risk"),
        "{stderr}"
    );
    let (code, stderr) = run(&["--monitor", "--feed-size", "1024"]);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("--feed"), "{stderr}");
    assert!(!ring.exists());
}
