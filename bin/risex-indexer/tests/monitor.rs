//! The liquidatable monitor inside the run: changes reach the consumer, a full queue costs the loop nothing,
//! a rollback and a pending error leave the units equal to a fresh start, and without the flag nothing changes.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use common::{VecSource, shreds};
use risex_abi::RisexEvents::{DepositedCollateral, WithdrawnCollateral};
use risex_config::Emitters;
use risex_indexer::{
    monitor::MonitorOptions,
    run::{BookConfigs, OnError, RunOptions, RunPaths, RunReport, run},
    start::choose_start,
};
use risex_source::{Block, TxLogs, shred::StreamItem};
use risex_state::state::{Contracts, State};
use tokio::sync::mpsc;

const START: u64 = 100;
const POLL: Duration = Duration::from_millis(10);
const TOKEN: Address = Address::repeat_byte(0x70);
const ALICE: Address = Address::repeat_byte(0xaa);
const BOB: Address = Address::repeat_byte(0xbb);
const CM: Address = Address::repeat_byte(3);
const PM: Address = Address::repeat_byte(1);
const SNAPSHOT_HASH: B256 = B256::repeat_byte(0xee);

/// Alice (user 9) and Bob (user 10), and a token with 6 decimals.
fn state() -> State {
    let contract = Address::repeat_byte;
    let mut state = State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: CM,
        fee_manager: contract(4),
        funding: contract(5),
        account_registry: contract(6),
        oracle: contract(7),
        stork: contract(8),
    });
    state.register(ALICE, 9);
    state.register(BOB, 10);
    state.set_token_decimals(TOKEN, 6);
    state
}

fn logs(seed: u8, tx_index: u32, data: alloy::primitives::LogData) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(seed),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log { address: CM, data }],
    }
}

fn deposit(seed: u8, receiver: Address) -> TxLogs {
    let event = DepositedCollateral {
        payer: receiver,
        receiver,
        token: TOKEN,
        amount: U256::from(5_000_000),
    };
    logs(seed, 0, event.encode_log_data())
}

/// Bob withdraws more than he has: his Cross balance is negative with no margin to cover it.
fn withdrawal(seed: u8, sender: Address) -> TxLogs {
    let event = WithdrawnCollateral {
        sender,
        to: sender,
        token: TOKEN,
        amount: U256::from(3_000_000),
    };
    logs(seed, 0, event.encode_log_data())
}

/// Block 100 deposits to Alice; each later block withdraws from a user that has nothing, one more each.
fn blocks(count: u8) -> Vec<Block> {
    (0..count)
        .map(|i| Block {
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

impl BookConfigs for NoGrids {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no market was opened"))
    }
}

fn options(monitor: Option<MonitorOptions>) -> RunOptions {
    RunOptions {
        chain_id: 4153,
        on_error: OnError::Continue,
        snapshot_every: 0,
        history_every: 0,
        poll: POLL,
        tracked: Emitters::parse(&format!(
            "chain_id = 4153\n[emitters]\ncollateral_manager = \"{CM}\"\nperps_manager = \"{PM}\""
        ))
        .unwrap(),
        monitor,
        sealed_queue: 1_024,
        pending_thread: false,
        exact: None,
    }
}

fn monitor(dir: &Path) -> MonitorOptions {
    MonitorOptions {
        shards: 1,
        wake: true,
        queue: 64,
        shard_queue: 1_024,
        batch: 1,
        out: Some(dir.join("changes.jsonl")),
        hold: None,
        shard_hold: None,
    }
}

/// Runs over `blocks` with `shreds` delivered up front, stopped after five seconds of virtual time.
async fn run_over(
    dir: &Path,
    blocks: Vec<Block>,
    shreds: Vec<risex_source::shred::Shred>,
    options: &RunOptions,
) -> RunReport {
    let snapshot = dir.join("in.snap");
    risex_store::write(&snapshot, 4153, START - 1, SNAPSHOT_HASH, 999, &state()).unwrap();
    let start = choose_start(Some(&snapshot), None).unwrap();
    let mut blocks = blocks;
    blocks.push(Block {
        number: START - 1,
        hash: SNAPSHOT_HASH,
        timestamp: 999,
        txs: Vec::new(),
    });
    let source = VecSource {
        blocks,
        latency: POLL,
    };
    let (tx, rx) = mpsc::channel(256);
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
    drop(tx);
    let paths = RunPaths {
        out_snapshot: dir.join("out.snap"),
        out: dir.join("run"),
        log: None,
    };
    run(
        &paths,
        options,
        start,
        rx,
        source,
        &NoGrids,
        tokio::time::sleep(Duration::from_secs(5)),
        pending(),
        None,
    )
    .await
    .unwrap()
}

/// How many units a full pass of the state the run ended with finds that are not healthy.
fn unhealthy_in(dir: &Path) -> u64 {
    let (_, state) = risex_store::read(&dir.join("out.snap")).unwrap();
    risex_views::unhealthy(&risex_views::sweep(&state)).len() as u64
}

fn lines(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("changes.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn changes_reach_the_consumer_with_their_position() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(3);
    let report = run_over(
        dir.path(),
        blocks.clone(),
        shreds(&blocks),
        &options(Some(monitor(dir.path()))),
    )
    .await;
    let monitor = report.monitor.unwrap();
    assert!(report.states_equal);
    // Bob (block 101) and Alice (block 102, after her deposit of 5 and a withdrawal of 3: healthy) ...
    let changes: Vec<_> = lines(dir.path())
        .into_iter()
        .filter(|line| line.get("verdict").is_some() && line.get("full").is_none())
        .collect();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0]["user"], 10);
    assert_eq!(changes[0]["verdict"], "Closeout");
    assert_eq!(changes[0]["block"], START + 1);
    assert_eq!(monitor.units_now, 1);
    assert_eq!(monitor.units_now, unhealthy_in(dir.path()));
    assert_eq!(monitor.consumed.changes, 1);
    assert_eq!(monitor.queue_overflows, 0);
    // Every pending transaction was detected on; the time from a shred is taken only once the run is
    // sealing from shreds, which it has not started to do in a run this short.
    assert_eq!(monitor.detect.count, 3);
}

#[tokio::test(start_paused = true)]
async fn a_full_queue_does_not_stop_the_loop_and_the_consumer_is_owed_the_full_set() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(8);
    let hold = Arc::new(Mutex::new(()));
    let consumer = MonitorOptions {
        queue: 1,
        hold: Some(hold.clone()),
        ..monitor(dir.path())
    };
    // The consumer is released after a while of real time, so that the end of the run can hand it the
    // full set and join it.
    let (locked, wait) = std::sync::mpsc::channel();
    let holder = hold.clone();
    let release = std::thread::spawn(move || {
        let held = holder.lock().unwrap();
        locked.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    wait.recv().unwrap();
    let report = run_over(
        dir.path(),
        blocks.clone(),
        shreds(&blocks),
        &options(Some(consumer)),
    )
    .await;
    release.join().unwrap();
    // The loop applied every block, and pending equals sealed.
    assert_eq!(report.end_block, START + 7);
    assert!(report.states_equal);
    let monitor = report.monitor.unwrap();
    assert!(monitor.queue_overflows > 0, "the queue never filled");
    // What was dropped is made up by a full set, the last one after every change.
    assert!(monitor.consumed.fulls >= 2, "{:?}", monitor.consumed);
    assert_eq!(monitor.units_now, unhealthy_in(dir.path()));
    let lines = lines(dir.path());
    let last_full: Vec<_> = lines
        .iter()
        .rev()
        .take_while(|line| line.get("full").is_some())
        .collect();
    assert_eq!(last_full.len() as u64, monitor.units_now);
}

#[tokio::test(start_paused = true)]
async fn a_rollback_is_followed_by_units_equal_to_a_fresh_start() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(3);
    // The shred of block 101 carries a withdrawal by Alice where the sealed block has Bob's.
    let mut corrupt = blocks.clone();
    corrupt[1].txs = vec![withdrawal(7, ALICE)];
    let report = run_over(
        dir.path(),
        blocks,
        shreds(&corrupt),
        &options(Some(monitor(dir.path()))),
    )
    .await;
    assert_eq!(report.stats.rollbacks, 1);
    assert!(report.states_equal);
    let monitor = report.monitor.unwrap();
    assert!(monitor.rollbacks_republished >= 1);
    assert_eq!(monitor.units_now, unhealthy_in(dir.path()));
    assert_eq!(monitor.units_now, 1);
}

#[tokio::test(start_paused = true)]
async fn a_pending_error_is_suspect_and_cleared_at_the_seal() {
    let dir = tempfile::tempdir().unwrap();
    // A third block: the doubt ends at the first seal after the sealed side passed the error block.
    let mut blocks = blocks(3);
    // A deposit to an account the registry does not know: pending and sealed fail on it alike.
    blocks[1].txs = vec![deposit(9, Address::repeat_byte(0xcc))];
    let report = run_over(
        dir.path(),
        blocks.clone(),
        shreds(&blocks),
        &options(Some(monitor(dir.path()))),
    )
    .await;
    assert!(report.pending_errors >= 1);
    let monitor = report.monitor.unwrap();
    assert_eq!(monitor.suspect_periods, 1);
    let doubts: Vec<_> = lines(dir.path())
        .into_iter()
        .filter_map(|line| line.get("suspect").cloned())
        .collect();
    assert_eq!(doubts.len(), 2, "{doubts:?}");
    assert_eq!(doubts[0]["block"], START + 1);
    assert!(doubts[1].is_null(), "the doubt must end at the seal");
}

#[tokio::test(start_paused = true)]
async fn without_the_flag_nothing_changes() {
    let (plain, monitored) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let blocks = blocks(4);
    let off = run_over(
        plain.path(),
        blocks.clone(),
        shreds(&blocks),
        &options(None),
    )
    .await;
    let on = run_over(
        monitored.path(),
        blocks.clone(),
        shreds(&blocks),
        &options(Some(monitor(monitored.path()))),
    )
    .await;
    assert!(off.monitor.is_none());
    assert_eq!(off.blocks, on.blocks);
    assert_eq!(off.stats, on.stats);
    assert_eq!(off.reducer_errors, on.reducer_errors);
    assert_eq!(off.states_equal, on.states_equal);
    let (_, a) = risex_store::read(&plain.path().join("out.snap")).unwrap();
    let (_, b) = risex_store::read(&monitored.path().join("out.snap")).unwrap();
    assert_eq!(a, b);
}

/// [`monitor`] with batches of up to 32 transactions.
fn batched(dir: &Path) -> MonitorOptions {
    MonitorOptions {
        batch: 32,
        ..monitor(dir)
    }
}

#[tokio::test(start_paused = true)]
async fn a_batched_run_reports_what_a_run_of_one_does() {
    let blocks = blocks(8);
    let mut units = Vec::new();
    for options_of in [monitor, batched] {
        let dir = tempfile::tempdir().unwrap();
        let report = run_over(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(Some(options_of(dir.path()))),
        )
        .await;
        assert!(report.states_equal);
        let monitor = report.monitor.unwrap();
        assert_eq!(monitor.units_now, unhealthy_in(dir.path()));
        units.push((monitor.units_now, monitor.consumed.changes));
        assert!(monitor.flushes > 0 && monitor.flushes <= 8);
    }
    assert_eq!(units[0], units[1]);
}

#[tokio::test(start_paused = true)]
async fn a_rollback_with_a_batched_monitor_leaves_units_equal_to_a_fresh_start() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(3);
    let mut corrupt = blocks.clone();
    corrupt[1].txs = vec![withdrawal(7, ALICE)];
    let report = run_over(
        dir.path(),
        blocks,
        shreds(&corrupt),
        &options(Some(batched(dir.path()))),
    )
    .await;
    assert_eq!(report.stats.rollbacks, 1);
    assert!(report.states_equal);
    let monitor = report.monitor.unwrap();
    assert!(monitor.rollbacks_republished >= 1);
    assert_eq!(monitor.units_now, unhealthy_in(dir.path()));
    assert_eq!(monitor.units_now, 1);
}

#[tokio::test(start_paused = true)]
async fn a_pending_error_is_suspect_and_cleared_at_the_seal_with_a_batched_monitor() {
    let dir = tempfile::tempdir().unwrap();
    // A third block: the doubt ends at the first seal after the sealed side passed the error block.
    let mut blocks = blocks(3);
    blocks[1].txs = vec![deposit(9, Address::repeat_byte(0xcc))];
    let report = run_over(
        dir.path(),
        blocks.clone(),
        shreds(&blocks),
        &options(Some(batched(dir.path()))),
    )
    .await;
    let monitor = report.monitor.unwrap();
    assert_eq!(monitor.suspect_periods, 1);
    let doubts: Vec<_> = lines(dir.path())
        .into_iter()
        .filter_map(|line| line.get("suspect").cloned())
        .collect();
    assert_eq!(doubts.len(), 2, "{doubts:?}");
    assert_eq!(doubts[0]["block"], START + 1);
    assert!(doubts[1].is_null());
}

/// Block 101 of [`blocks`] with three withdrawals, delivered as one shred: three transactions that no
/// receipt separates, which is what a batch is for.
fn one_shred_of_three() -> (Vec<Block>, Vec<risex_source::shred::Shred>) {
    let mut blocks = blocks(3);
    blocks[1].txs = (0..3)
        .map(|i| TxLogs {
            tx_index: i,
            ..withdrawal(20 + i as u8, BOB)
        })
        .collect();
    let mut shreds = shreds(&blocks);
    // Block 100 has one shred; block 101's three follow it.
    let rest = shreds.split_off(2);
    let mut merged = shreds.pop().unwrap();
    for shred in rest.iter().take(2) {
        merged.transactions.extend(shred.transactions.clone());
    }
    shreds.push(merged);
    shreds.extend(rest.into_iter().skip(2));
    (blocks, shreds)
}

#[tokio::test(start_paused = true)]
async fn the_transactions_of_one_shred_are_one_batch() {
    let dir = tempfile::tempdir().unwrap();
    let (blocks, shreds) = one_shred_of_three();
    let report = run_over(
        dir.path(),
        blocks,
        shreds,
        &options(Some(batched(dir.path()))),
    )
    .await;
    assert!(report.states_equal);
    let monitor = report.monitor.unwrap();
    assert_eq!(monitor.max_batch, 3, "{monitor:?}");
    assert!(monitor.flushes < monitor.detect.count, "{monitor:?}");
    assert_eq!(monitor.units_now, unhealthy_in(dir.path()));
}

/// After a rollback pending keeps reporting what it touches: Alice's overdraft in the last block is seen.
#[tokio::test(start_paused = true)]
async fn the_monitor_still_sees_changes_after_a_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(5);
    let mut corrupt = blocks.clone();
    corrupt[1].txs = vec![withdrawal(7, ALICE)];
    let report = run_over(
        dir.path(),
        blocks,
        shreds(&corrupt),
        &options(Some(monitor(dir.path()))),
    )
    .await;
    assert_eq!(report.stats.rollbacks, 1);
    assert!(report.states_equal);
    let monitor = report.monitor.unwrap();
    // Bob and, from the block after the rollback, Alice.
    assert_eq!(monitor.units_now, 2);
    assert_eq!(monitor.units_now, unhealthy_in(dir.path()));
}
