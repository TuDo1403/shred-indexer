//! The reducer state inside the follower: applied from shreds and from sealed blocks, rolled back, and
//! written as a snapshot at the last sealed block.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    path::Path,
    time::{Duration, Instant},
};

use alloy::{
    primitives::{Address, B256, I256, Log, U256},
    sol_types::SolEvent,
};
use common::{VecSource, shreds};
use risex_abi::RisexEvents::DepositedCollateral;
use risex_indexer::run::{Reducer, RunPaths, RunReport, run};
use risex_order::{Cause, Follower, Ordered};
use risex_source::{Block, TxLogs, shred::StreamItem};
use risex_state::state::{Contracts, State};
use tokio::sync::mpsc;

const START: u64 = 100;
const POLL: Duration = Duration::from_millis(10);
const TOKEN: Address = Address::repeat_byte(0x70);
const ALICE: Address = Address::repeat_byte(0xaa);
const CM: Address = Address::repeat_byte(3);

/// One registered account and a token with 6 decimals.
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
    state.set_token_decimals(TOKEN, 6);
    state
}

/// A deposit of 5 tokens to `receiver`.
fn deposit(seed: u8, receiver: Address) -> TxLogs {
    let event = DepositedCollateral {
        payer: receiver,
        receiver,
        token: TOKEN,
        amount: U256::from(5_000_000),
    };
    TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(seed),
        logs: vec![Log {
            address: CM,
            data: event.encode_log_data(),
        }],
    }
}

/// `count` blocks from `START`, each with one deposit of 5 tokens to ALICE.
fn blocks(count: u8) -> Vec<Block> {
    (0..count)
        .map(|i| Block {
            number: START + u64::from(i),
            hash: B256::repeat_byte(i + 1),
            timestamp: 1_000 + u64::from(i),
            txs: vec![deposit(i + 1, ALICE)],
        })
        .collect()
}

fn tokens(n: u64) -> I256 {
    I256::try_from(n).unwrap() * I256::try_from(1_000_000_000_000_000_000u64).unwrap()
}

fn balance(reducer: &Reducer) -> I256 {
    reducer.state.balance(TOKEN, 9)
}

fn pending_tx(block: &Block) -> Ordered {
    Ordered::Tx {
        block: block.number,
        timestamp: block.timestamp,
        tx: block.txs[0].clone(),
    }
}

#[test]
fn reducer_applies_a_deposit_through_the_follower() {
    let block = blocks(1).remove(0);
    let mut follower = Follower::new(Reducer::new(state()));
    follower.on(&pending_tx(&block));
    assert_eq!(balance(follower.pending()), tokens(5));
    assert_eq!(balance(follower.sealed()), tokens(0));
    follower.on(&Ordered::Seal {
        block,
        from_shreds: true,
    });
    assert_eq!(balance(follower.pending()), tokens(5));
    assert_eq!(balance(follower.sealed()), tokens(5));
    assert_eq!(follower.sealed().errors, 0);
    assert_eq!(follower.sealed().last_block, START);
}

#[test]
fn rollback_restores_the_reducer_state() {
    let block = blocks(1).remove(0);
    let mut follower = Follower::new(Reducer::new(state()));
    follower.on(&pending_tx(&block));
    follower.on(&Ordered::Rollback {
        block: START,
        cause: Cause::Logs,
    });
    assert_eq!(balance(follower.pending()), tokens(0));
    assert_eq!(follower.pending().state, follower.sealed().state);
}

#[test]
fn reducer_records_an_error_with_its_block_and_transaction() {
    let mut block = blocks(1).remove(0);
    block.txs = vec![deposit(7, Address::repeat_byte(0xbb))];
    let mut follower = Follower::new(Reducer::new(state()));
    follower.on(&Ordered::Seal {
        block,
        from_shreds: false,
    });
    let sealed = follower.sealed();
    assert_eq!(sealed.errors, 1);
    assert_eq!(sealed.error_rows.len(), 1);
    assert_eq!(
        (sealed.error_rows[0].block, sealed.error_rows[0].tx),
        (START, B256::repeat_byte(7))
    );
    assert_eq!(follower.pending().errors, 0);
}

/// Shreds need not carry a transaction without logs and the seal check does not compare them: one must
/// leave the reducer as it was, or pending and sealed could differ over nothing.
#[test]
fn logless_transaction_does_not_touch_the_reducer() {
    use risex_order::Apply;
    let mut reducer = Reducer::new(state());
    let logless = TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(1),
        logs: Vec::new(),
    };
    reducer.apply(START, 1_000, &logless);
    assert_eq!(reducer.state, state());
    assert_eq!(reducer.last_block, 0);
}

/// Runs over `blocks` from a snapshot at `START - 1`, with `shreds` all delivered up front.
async fn run_over(
    dir: &Path,
    blocks: Vec<Block>,
    shreds: Vec<risex_source::shred::Shred>,
) -> RunReport {
    let paths = RunPaths {
        snapshot: dir.join("in.snap"),
        out_snapshot: dir.join("out.snap"),
        out: dir.join("run"),
    };
    risex_store::write(&paths.snapshot, 4153, START - 1, B256::ZERO, 999, &state()).unwrap();
    let (tx, rx) = mpsc::channel(64);
    for shred in shreds {
        let recv = Instant::now();
        tx.send(StreamItem::Shred { shred, recv }).await.unwrap();
    }
    drop(tx);
    let source = VecSource {
        blocks,
        latency: POLL,
    };
    let stop = tokio::time::sleep(Duration::from_secs(5));
    run(&paths, rx, source, POLL, stop).await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn run_writes_the_sealed_state_at_its_last_block() {
    let dir = tempfile::tempdir().unwrap();
    let report = run_over(dir.path(), blocks(3), shreds(&blocks(3))).await;
    assert_eq!((report.start_block, report.end_block), (START, START + 2));
    assert_eq!(report.stats.seals_from_shreds, 3);
    assert_eq!(report.reducer_errors, 0);
    assert!(report.states_equal);
    assert!(report.ok());

    let (header, state) = risex_store::read(&dir.path().join("out.snap")).unwrap();
    assert_eq!(
        (
            header.chain_id,
            header.block,
            header.block_hash,
            header.timestamp
        ),
        (4153, START + 2, B256::repeat_byte(3), 1_002)
    );
    assert_eq!(state.balance(TOKEN, 9), tokens(15));
    for file in ["errors.jsonl", "inexact.jsonl"] {
        assert_eq!(
            std::fs::read_to_string(dir.path().join("run").join(file)).unwrap(),
            ""
        );
    }
}

/// A snapshot far behind the tip: the old blocks have no shreds, and the shreds of the tip are too far
/// ahead to buffer. Every block comes from its receipts, and none of them costs a rollback.
#[tokio::test(start_paused = true)]
async fn catch_up_from_an_old_snapshot_does_not_roll_back() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(80);
    let tip = shreds(&blocks[77..]);
    let report = run_over(dir.path(), blocks, tip).await;
    assert_eq!(report.stats.rollbacks, 0);
    assert_eq!(report.stats.seals_from_receipts, 80);
    assert_eq!(report.end_block, START + 79);
    assert!(report.states_equal);
    // No block ever sealed from shreds: the run stopped while still catching up, and proved nothing
    // about the live path.
    assert_eq!(report.catch_up_blocks, None);
    assert!(!report.ok());
    let (_, state) = risex_store::read(&dir.path().join("out.snap")).unwrap();
    assert_eq!(state.balance(TOKEN, 9), tokens(400));
}

#[tokio::test(start_paused = true)]
async fn run_records_reducer_errors_of_the_sealed_side_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut blocks = blocks(2);
    blocks[1].txs = vec![deposit(9, Address::repeat_byte(0xbb))];
    let report = run_over(dir.path(), blocks.clone(), shreds(&blocks)).await;
    assert_eq!(report.reducer_errors, 1);
    assert!(!report.ok());
    let errors = std::fs::read_to_string(dir.path().join("run/errors.jsonl")).unwrap();
    assert_eq!(errors.lines().count(), 1);
    assert!(errors.contains("no user id"), "{errors}");
}

/// Serves blocks `0..blocks` after one second each and counts the requests.
#[derive(Clone)]
struct SlowSource {
    blocks: u64,
    calls: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl risex_source::BlockSource for SlowSource {
    async fn block(&mut self, number: u64) -> Result<Block, risex_source::SourceError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(1)).await;
        if number >= self.blocks {
            return Err(risex_source::SourceError::NotYetAvailable(number));
        }
        Ok(Block {
            number,
            hash: B256::ZERO,
            timestamp: number,
            txs: Vec::new(),
        })
    }
}

/// Behind the chain, blocks are fetched several at once and still handed out in order; at the tip, where
/// the next block does not exist yet, one request is made per poll.
#[tokio::test(start_paused = true)]
async fn ahead_fetches_in_parallel_while_behind_and_one_at_a_time_at_the_tip() {
    use risex_indexer::run::Ahead;
    use risex_source::{BlockSource, SourceError};

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let load = || calls.load(std::sync::atomic::Ordering::Relaxed);
    let mut source = Ahead::new(
        SlowSource {
            blocks: 40,
            calls: std::sync::Arc::clone(&calls),
        },
        8,
    );
    let started = tokio::time::Instant::now();
    for number in 0..40 {
        assert_eq!(source.block(number).await.unwrap().number, number);
    }
    // 40 seconds one by one.
    assert!(
        started.elapsed() <= Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );

    assert!(matches!(
        source.block(40).await,
        Err(SourceError::NotYetAvailable(40))
    ));
    let at_tip = load();
    for _ in 0..3 {
        assert!(matches!(
            source.block(40).await,
            Err(SourceError::NotYetAvailable(40))
        ));
    }
    assert_eq!(load() - at_tip, 3);
}
