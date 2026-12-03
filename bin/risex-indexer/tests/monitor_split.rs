//! What the monitor tells its consumer when the sealed side runs behind the pending side, or stops: the state
//! is not said to be settled before the sealed side passed the block that made it suspect, and a run the
//! sealed side ended on a cause ends with the consumer told the state is suspect.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use common::{
    ALICE, CM, GatedSource, SNAPSHOT_HASH, START, SlowBook, blocks, blocks_opening_a_market,
    deposit, glue, lines, monitor_options, options, own_snapshot, paths, run_from_logged, shreds,
    start_from, state, with_snapshot_block,
};
use rise_engine::run::{OnError, RunOptions, run};
use rise_source::{Block, TxLogs, shred::StreamItem};
use risex_abi::RisexEvents::WithdrawnCollateral;
use risex_indexer::glue::NodeReads;
use risex_indexer::monitor::MonitorOptions;
use tokio::sync::mpsc;

/// An order book that disagrees with the grid every market opens on.
struct OtherGrid;

impl NodeReads for OtherGrid {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Ok((7, 8))
    }
}

/// Alice withdraws 6 tokens of the 5 she has: her cross balance is negative, and she is a closeout.
fn overdraw(seed: u8) -> TxLogs {
    let event = WithdrawnCollateral {
        sender: ALICE,
        to: ALICE,
        token: common::TOKEN,
        amount: U256::from(6_000_000),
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

/// What a run here is given: its options, and the monitor's.
struct Monitored {
    run: RunOptions,
    monitor: MonitorOptions,
}

fn monitored(dir: &Path, on_error: OnError) -> Monitored {
    Monitored {
        run: RunOptions {
            on_error,
            ..options()
        },
        monitor: MonitorOptions {
            queue: 64,
            shard_queue: 1_024,
            out: Some(dir.join("changes.jsonl")),
            ..monitor_options()
        },
    }
}

/// Block START + 1 opens a market whose grid check takes the sealed side three seconds, and the next block
/// has a reducer error: pending is two blocks ahead of the sealed side by the time that block seals, and
/// goes on. Alice is a closeout after block START + 3, and block START + 4 is served after five seconds.
/// The sealed side passed the error block at three seconds, and the run goes on past it: the consumer is
/// never told the doubt is over (`--on-error continue` leaves the state untrusted).
#[test]
fn a_state_the_run_went_on_past_a_cause_in_is_never_settled() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks_opening_a_market();
        let mut after = blocks_after();
        blocks.append(&mut after);
        let open = Arc::new(AtomicU64::new(START + 2));
        let source = GatedSource {
            blocks: with_snapshot_block(blocks.clone()),
            open: Arc::clone(&open),
        };
        let options = monitored(dir.path(), OnError::Continue);
        let snapshot = own_snapshot(dir.path());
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
        let start = start_from(Some(&snapshot), None);
        let mut shreds = shreds(&blocks);
        let (tx, rx) = mpsc::channel(16);
        // The shred of the closeout comes after the error block's seal, which pending takes at once.
        let late = shreds.split_off(3);
        for shred in shreds {
            let recv = Instant::now();
            tx.send(StreamItem::Shred {
                shred,
                recv,
                parsed: recv,
                storage: None,
            })
            .await
            .unwrap();
        }
        let run_paths = paths(dir.path());
        let node = SlowBook(Duration::from_secs(3));
        let run = run(
            &run_paths,
            &options.run,
            start,
            rx,
            source,
            Arc::new(glue(node).with_monitor(Some(options.monitor.clone()))),
            tokio::time::sleep(Duration::from_secs(10)),
            pending(),
            None,
        );
        let later = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            open.store(START + 3, Ordering::Relaxed);
            for shred in late.into_iter().take(1) {
                let recv = Instant::now();
                tx.send(StreamItem::Shred {
                    shred,
                    recv,
                    parsed: recv,
                    storage: None,
                })
                .await
                .unwrap();
            }
            tokio::time::sleep(Duration::from_secs(4)).await;
            open.store(START + 4, Ordering::Relaxed);
        };
        let (report, ()) = tokio::join!(run, later);
        let report = report.unwrap();
        assert_eq!(report.reducer_errors, 1);
        let lines = lines(dir.path());
        let began = lines
            .iter()
            .position(|line| line.get("suspect").is_some_and(|s| !s.is_null()))
            .unwrap();
        assert_eq!(lines[began]["suspect"]["block"], START + 2);
        assert!(
            lines
                .iter()
                .any(|line| line["block"] == START + 3 && line["verdict"] == "Closeout"),
            "{lines:?}"
        );
        // The run went on past the cause, so nothing settles the doubt: neither at the seal of the error block,
        // which the sealed side had not reached, nor after it passed.
        assert!(
            lines
                .iter()
                .all(|line| line.get("suspect").is_none_or(|s| !s.is_null())),
            "settled after a cause the run went on past: {lines:?}"
        );
    });
}

/// Blocks START + 2 to START + 4 for [`blocks_opening_a_market`]: a reducer error, a closeout, a deposit.
fn blocks_after() -> Vec<Block> {
    let mut after = blocks(5).split_off(2);
    after[0].txs = vec![deposit(0x22, Address::repeat_byte(0xcc))];
    after[1].txs = vec![overdraw(0x23)];
    after
}

/// The only cause is one the sealed side alone can see: the order book does not confirm the new market's
/// grid. The sealed side stops the run there; pending, which saw nothing wrong, ends with it, and the consumer
/// is told the state is suspect from that block.
#[test]
fn a_cause_only_the_sealed_side_sees_leaves_the_consumer_told_the_state_is_suspect() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks_opening_a_market();
        blocks.append(&mut self::blocks(5).split_off(2));
        let source = common::VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: common::POLL,
        };
        let options = monitored(dir.path(), OnError::Stop);
        let report = run_from_logged(
            dir.path(),
            source,
            shreds(&blocks),
            &options.run,
            glue(OtherGrid).with_monitor(Some(options.monitor.clone())),
            tokio::time::sleep(Duration::from_secs(20)),
            pending(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(report.stopped_on.as_ref().map(|s| s.block), Some(START + 1));
        let doubts: Vec<_> = lines(dir.path())
            .into_iter()
            .filter_map(|line| line.get("suspect").cloned())
            .collect();
        assert_eq!(doubts.len(), 1, "{doubts:?}");
        assert_eq!(doubts[0]["block"], START + 1);
    });
}

/// Blocks START to START + 3 with a reducer error in START + 1, under `--on-error continue`.
fn blocks_past_an_error() -> Vec<Block> {
    let mut blocks = blocks(2);
    blocks[1].txs = vec![deposit(9, Address::repeat_byte(0xbb))];
    blocks.extend(self::blocks(4).split_off(2));
    blocks
}

async fn continue_past(
    blocks: Vec<Block>,
    grids: impl NodeReads + Send + Sync + 'static,
) -> (Vec<serde_json::Value>, u64) {
    let dir = tempfile::tempdir().unwrap();
    let source = common::VecSource {
        blocks: with_snapshot_block(blocks.clone()),
        latency: common::POLL,
    };
    let options = monitored(dir.path(), OnError::Continue);
    let report = run_from_logged(
        dir.path(),
        source,
        shreds(&blocks),
        &options.run,
        glue(grids).with_monitor(Some(options.monitor.clone())),
        tokio::time::sleep(Duration::from_secs(20)),
        pending(),
        None,
    )
    .await
    .unwrap();
    assert!(report.stopped_on.is_none());
    (lines(dir.path()), report.blocks)
}

/// A reducer error the sealed side counts while the run goes on: pending saw it too, and no seal after it
/// ends the doubt.
#[test]
fn a_continued_run_is_never_told_the_state_is_settled() {
    common::paused_test(|| async {
        let (lines, blocks) = continue_past(blocks_past_an_error(), OtherGrid).await;
        assert_eq!(blocks, 4);
        let doubts: Vec<_> = lines
            .iter()
            .filter_map(|line| line.get("suspect"))
            .collect();
        assert_eq!(doubts.len(), 1, "{doubts:?}");
        assert_eq!(doubts[0]["block"], START + 1);
    });
}

/// A cause only the sealed side sees (the grid), with the run going on: pending is told, once.
#[test]
fn a_cause_only_the_sealed_side_sees_is_told_to_the_consumer_while_the_run_goes_on() {
    common::paused_test(|| async {
        let mut blocks = blocks_opening_a_market();
        blocks.append(&mut self::blocks(5).split_off(2));
        let (lines, count) = continue_past(blocks, OtherGrid).await;
        assert_eq!(count, 5);
        let doubts: Vec<_> = lines
            .iter()
            .filter_map(|line| line.get("suspect"))
            .collect();
        assert_eq!(doubts.len(), 1, "{doubts:?}");
        assert_eq!(doubts[0]["block"], START + 1);
    });
}

/// Block START + 1 is served after a real pause, so a shard thread that died at the start is gone before pending
/// sees the next item.
struct SlowSource(common::VecSource);

impl rise_source::BlockSource for SlowSource {
    async fn block(&mut self, number: u64) -> Result<Block, rise_source::SourceError> {
        std::thread::sleep(Duration::from_millis(50));
        self.0.block(number).await
    }
}

/// A shard thread that panics ends the run with an error that names the shard, where the loop used to try
/// again for ever and the run went on with verdicts missing.
#[test]
fn a_dead_shard_ends_the_run_with_an_error() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let held = Arc::new(std::sync::Mutex::new(()));
        let poison = Arc::clone(&held);
        let _ = std::thread::spawn(move || {
            let _guard = poison.lock().unwrap();
            panic!("poisoning the hold");
        })
        .join();
        let blocks = blocks(4);
        let options = Monitored {
            monitor: MonitorOptions {
                shards: 2,
                shard_hold: Some((held, Some(1))),
                ..monitored(dir.path(), OnError::Stop).monitor
            },
            ..monitored(dir.path(), OnError::Stop)
        };
        let source = SlowSource(common::VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: common::POLL,
        });
        let result = run_from_logged(
            dir.path(),
            source,
            shreds(&blocks),
            &options.run,
            glue(OtherGrid).with_monitor(Some(options.monitor.clone())),
            tokio::time::sleep(Duration::from_secs(20)),
            pending(),
            None,
        )
        .await;
        let error = result.unwrap_err().to_string();
        assert!(error.contains("worker 1 of a critical plugin"), "{error}");
    });
}

/// A rollback after a cause the run went on past: pending is restored from the sealed state, which is
/// condemned, so the doubt is not ended by it.
#[test]
fn a_rollback_does_not_settle_a_state_the_run_went_on_past_a_cause_in() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_past_an_error();
        // The shred of the last block carries another transaction than its receipts.
        let mut sent = blocks.clone();
        sent[3].txs = vec![deposit(0x55, ALICE)];
        let source = common::VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: common::POLL,
        };
        let options = monitored(dir.path(), OnError::Continue);
        let report = run_from_logged(
            dir.path(),
            source,
            shreds(&sent),
            &options.run,
            glue(OtherGrid).with_monitor(Some(options.monitor.clone())),
            tokio::time::sleep(Duration::from_secs(20)),
            pending(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(report.stats.rollbacks, 1, "the test needs a rollback");
        let doubts: Vec<_> = lines(dir.path())
            .into_iter()
            .filter_map(|line| line.get("suspect").cloned())
            .collect();
        assert!(doubts.last().is_some_and(|d| !d.is_null()), "{doubts:?}");
        // The doubt outlives the rollback: it is told once, and never as settled in between.
        assert_eq!(doubts.len(), 1, "{doubts:?}");
        assert_eq!(doubts[0]["block"], START + 1);
        assert_eq!(report.host.unwrap().suspect_periods, 1);
    });
}
