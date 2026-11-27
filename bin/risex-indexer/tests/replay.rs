//! The replay pass of the backfill: a checked fill of the history snapshots.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use common::{ALICE, CM, PM, TOKEN, state};
use rise_history::Coverage;
use rise_log::{LoggedBlock, Meta, OpenSegment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::{DepositedCollateral, OpenMarket_0};
use risex_indexer::backfill::replay;
use risex_indexer::glue::BookConfigs;

fn tx(seed: u8, address: Address, data: alloy::primitives::LogData) -> TxLogs {
    TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(seed),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log { address, data }],
    }
}

/// Blocks 100..=119, each depositing; block 105 opens market 2 on the grid (5, 6) instead.
fn blocks() -> Vec<Block> {
    (100..=119u64)
        .map(|number| {
            let data = if number == 105 {
                let mut event = OpenMarket_0 {
                    marketId: 2,
                    ..Default::default()
                };
                event.perpsConfig.stepSize = 5;
                event.perpsConfig.stepPrice = 6;
                tx(0x44, PM, event.encode_log_data())
            } else {
                let event = DepositedCollateral {
                    payer: ALICE,
                    receiver: ALICE,
                    token: TOKEN,
                    amount: U256::from(5_000_000),
                };
                tx(number as u8, CM, event.encode_log_data())
            };
            Block {
                parent_hash: None,
                number,
                hash: B256::repeat_byte(number as u8),
                timestamp: 1_000 + number,
                txs: vec![data],
            }
        })
        .collect()
}

fn log_dir(dir: &Path) {
    let meta = Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM, PM],
    };
    let mut open = OpenSegment::open(dir, &meta).unwrap();
    for block in blocks() {
        open.append(&LoggedBlock::from_block(&block, &meta.tracked))
            .unwrap();
    }
    open.seal(3).unwrap();
    let anchor = dir.join("start.snap");
    rise_store::write(
        &anchor,
        &risex_state::reducer_version(),
        4153,
        99,
        B256::repeat_byte(99),
        1_099,
        &state(),
    )
    .unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(dir, &anchor).unwrap();
}

#[derive(Clone)]
struct Grids {
    answer: (u64, u64),
    calls: Arc<Mutex<Vec<(u16, B256)>>>,
}

impl BookConfigs for Grids {
    async fn book_config(&self, market: u16, block: B256) -> eyre::Result<(u64, u64)> {
        self.calls.lock().unwrap().push((market, block));
        Ok(self.answer)
    }
}

/// A node that does not answer: the grid cannot be compared, which says nothing of the chain.
struct Down;

impl BookConfigs for Down {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("connection refused"))
    }
}

fn grids(answer: (u64, u64)) -> Grids {
    Grids {
        answer,
        calls: Arc::default(),
    }
}

fn snapshot_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(rise_history::snapshots_dir(dir))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".snap.zst"))
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_new_market_is_confirmed_at_its_block_and_the_range_is_filled() {
    let dir = tempfile::tempdir().unwrap();
    log_dir(dir.path());
    let books = grids((5, 6));
    let report = replay(dir.path(), 5, PM, books.clone()).await.unwrap();
    assert!(report.stops.is_empty());
    assert_eq!(
        (
            report.written,
            report.blocks_replayed,
            report.markets_confirmed
        ),
        (4, 20, 1)
    );
    assert_eq!(*books.calls.lock().unwrap(), [(2, B256::repeat_byte(105))]);
    assert_eq!(
        snapshot_names(dir.path()),
        [
            "100.snap.zst",
            "105.snap.zst",
            "110.snap.zst",
            "115.snap.zst"
        ]
    );
}

#[tokio::test]
async fn a_grid_the_book_does_not_confirm_stops_state_before_the_block() {
    let dir = tempfile::tempdir().unwrap();
    log_dir(dir.path());
    let report = replay(dir.path(), 5, PM, grids((5, 7))).await.unwrap();
    assert_eq!(report.stops.len(), 1);
    assert_eq!(report.stops[0].block, 105);
    assert!(
        report.stops[0].cause.contains("market 2"),
        "{}",
        report.stops[0].cause
    );
    assert_eq!(Coverage::load(dir.path()).unwrap().stops(), report.stops);
    assert_eq!(
        risex_dapp::history::open(dir.path())
            .unwrap()
            .state_ranges()[0]
            .last,
        104
    );
    // Only the snapshot before the stop.
    assert_eq!(snapshot_names(dir.path()), ["100.snap.zst"]);
}

// About 3 s of wall time: `confirm_grid` retries the refused call with its real backoff (200, 400, 800 and 1,600 ms),
// on a blocking thread. `start_paused` does not drive it: the paused clock is advanced only when the runtime idles,
// and the test hangs.
#[tokio::test]
async fn a_node_that_cannot_be_asked_ends_the_replay_and_records_no_stop() {
    let dir = tempfile::tempdir().unwrap();
    log_dir(dir.path());
    let error = replay(dir.path(), 5, PM, Down).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("connection refused"),
        "{error:#}"
    );
    // Nothing is recorded: the next run replays the range again and checks the grid once the node answers.
    assert!(Coverage::load(dir.path()).unwrap().stops().is_empty());
    assert_eq!(
        risex_dapp::history::open(dir.path())
            .unwrap()
            .state_ranges()[0]
            .last,
        119
    );
}
