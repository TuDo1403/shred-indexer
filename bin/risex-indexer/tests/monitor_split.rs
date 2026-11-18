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
    ALICE, CM, GatedSource, SNAPSHOT_HASH, START, blocks, blocks_opening_a_market, deposit,
    options, own_snapshot, paths, run_from_logged, shreds, state, with_snapshot_block,
};
use risex_abi::RisexEvents::WithdrawnCollateral;
use risex_indexer::{
    monitor::MonitorOptions,
    run::{BookConfigs, OnError, RunOptions, run},
    start::choose_start,
};
use risex_source::{Block, TxLogs, shred::StreamItem};
use tokio::sync::mpsc;

/// An order book that stores every market on the grid `(5, 6)` and answers after three seconds.
struct SlowBook;

impl BookConfigs for SlowBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        tokio::time::sleep(Duration::from_secs(3)).await;
        Ok((5, 6))
    }
}

/// An order book that disagrees with the grid every market opens on.
struct OtherGrid;

impl BookConfigs for OtherGrid {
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

fn monitored(dir: &Path, on_error: OnError) -> RunOptions {
    RunOptions {
        on_error,
        monitor: Some(MonitorOptions {
            shards: 1,
            wake: true,
            queue: 64,
            shard_queue: 1_024,
            batch: 1,
            out: Some(dir.join("changes.jsonl")),
            hold: None,
            shard_hold: None,
        }),
        ..options()
    }
}

fn lines(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("changes.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Block START + 1 opens a market whose grid check takes the sealed side three seconds, and the next block
/// has a reducer error: pending is two blocks ahead of the sealed side by the time that block seals, and
/// goes on. Alice is a closeout after block START + 3, and block START + 4 is served after five seconds.
/// The sealed side passed the error block at three seconds: the consumer is told the doubt is over at the
/// first seal after that, and not at the seal of the error block, which the sealed side had not reached.
#[tokio::test(start_paused = true)]
async fn the_state_is_not_settled_before_the_sealed_side_passed_the_block() {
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
    risex_store::write(&snapshot, 4153, START - 1, SNAPSHOT_HASH, 999, &state()).unwrap();
    let start = choose_start(Some(&snapshot), None).unwrap();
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
    let run = Box::pin(run(
        &run_paths,
        &options,
        start,
        rx,
        source,
        &SlowBook,
        tokio::time::sleep(Duration::from_secs(10)),
        pending(),
        None,
    ));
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
    let doubt = |wanted: bool| {
        lines
            .iter()
            .position(|line| line.get("suspect").is_some_and(|s| s.is_null() != wanted))
            .unwrap()
    };
    let (began, ended) = (doubt(true), doubt(false));
    assert_eq!(lines[began]["suspect"]["block"], START + 2);
    let closeout = lines
        .iter()
        .position(|line| line["block"] == START + 3 && line["verdict"] == "Closeout")
        .unwrap();
    assert!(
        closeout < ended,
        "settled before the sealed side passed the block: {lines:?}"
    );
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
#[tokio::test(start_paused = true)]
async fn a_cause_only_the_sealed_side_sees_leaves_the_consumer_told_the_state_is_suspect() {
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
        &options,
        &OtherGrid,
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
}
