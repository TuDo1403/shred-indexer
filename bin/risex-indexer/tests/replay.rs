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
use common::{ALICE, CM, PM, TOKEN, no_implementations, state, tracked};
use rise_history::Coverage;
use rise_log::{LoggedBlock, Meta, OpenSegment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::{DepositedCollateral, OpenMarket_0, Upgraded};
use risex_indexer::backfill::replay;
use risex_indexer::glue::NodeReads;

/// A contract the log stores logs of and the replay's tracked list does not name.
const STRANGER: Address = Address::repeat_byte(0x99);

fn tx(seed: u8, address: Address, data: alloy::primitives::LogData) -> TxLogs {
    TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(seed),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log { address, data }],
    }
}

/// A transaction that lists `market` on the grid (5, 6).
fn open_market(market: u16, seed: u8) -> TxLogs {
    let mut event = OpenMarket_0 {
        marketId: market,
        ..Default::default()
    };
    event.perpsConfig.stepSize = 5;
    event.perpsConfig.stepPrice = 6;
    tx(seed, PM, event.encode_log_data())
}

/// A transaction that lists market 2 on the grid (5, 6).
fn open_market_2(seed: u8) -> TxLogs {
    open_market(2, seed)
}

/// Blocks 100..=119, each depositing; block 105 opens market 2 on the grid (5, 6) instead.
fn blocks() -> Vec<Block> {
    (100..=119u64)
        .map(|number| {
            let data = if number == 105 {
                open_market_2(0x44)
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
    log_dir_of(dir, blocks());
}

fn log_dir_of(dir: &Path, blocks: Vec<Block>) {
    let meta = Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM, PM, STRANGER, TOKEN],
    };
    let mut open = OpenSegment::open(dir, &meta).unwrap();
    for block in blocks {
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

impl NodeReads for Grids {
    async fn book_config(&self, market: u16, block: B256) -> eyre::Result<(u64, u64)> {
        self.calls.lock().unwrap().push((market, block));
        Ok(self.answer)
    }
}

/// A node that does not answer: the grid cannot be compared, which says nothing of the chain.
struct Down;

impl NodeReads for Down {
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
    let node = grids((5, 6));
    let report = replay(dir.path(), 5, tracked(), no_implementations(), node.clone())
        .await
        .unwrap();
    assert!(report.stops.is_empty());
    assert_eq!(
        (
            report.written,
            report.blocks_replayed,
            report.markets_confirmed
        ),
        (4, 20, 1)
    );
    assert_eq!(*node.calls.lock().unwrap(), [(2, B256::repeat_byte(105))]);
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

/// A market the state already has, listed again, is no new market: the reducer records nothing for it, as in the live
/// run, so the replay asks the node about the first listing only and counts one confirmation.
#[tokio::test]
async fn a_market_opened_again_is_not_asked_of_the_node_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut blocks = blocks();
    blocks[10].txs = vec![open_market_2(0x45)];
    log_dir_of(dir.path(), blocks);
    let node = grids((5, 6));
    let report = replay(dir.path(), 5, tracked(), no_implementations(), node.clone())
        .await
        .unwrap();
    assert!(report.stops.is_empty());
    assert_eq!((report.blocks_replayed, report.markets_confirmed), (20, 1));
    assert_eq!(*node.calls.lock().unwrap(), [(2, B256::repeat_byte(105))]);
}

/// Two markets opened in one block are both asked of the node, at that block's hash: the reducer's record holds both
/// entries, and the block's share of it is all of them, not the newest.
#[tokio::test]
async fn two_markets_opened_in_one_block_are_both_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let mut blocks = blocks();
    let second = TxLogs {
        tx_index: 1,
        ..open_market(3, 0x46)
    };
    blocks[5].txs = vec![open_market_2(0x44), second];
    log_dir_of(dir.path(), blocks);
    let node = grids((5, 6));
    let report = replay(dir.path(), 5, tracked(), no_implementations(), node.clone())
        .await
        .unwrap();
    assert!(report.stops.is_empty());
    assert_eq!((report.blocks_replayed, report.markets_confirmed), (20, 2));
    let at = B256::repeat_byte(105);
    assert_eq!(*node.calls.lock().unwrap(), [(2, at), (3, at)]);
}

#[tokio::test]
async fn a_grid_the_book_does_not_confirm_stops_state_before_the_block() {
    let dir = tempfile::tempdir().unwrap();
    log_dir(dir.path());
    let report = replay(
        dir.path(),
        5,
        tracked(),
        no_implementations(),
        grids((5, 7)),
    )
    .await
    .unwrap();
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

/// `blocks`, and in block `at` one more transaction, numbered `tx_index`, with one log: `Upgraded(implementation)` of
/// the perps manager, or a log of it that no event of the ABI decodes.
fn with_log_in(
    mut blocks: Vec<Block>,
    at: u64,
    tx_index: u32,
    data: alloy::primitives::LogData,
) -> Vec<Block> {
    let block = blocks.iter_mut().find(|b| b.number == at).unwrap();
    block.txs.push(TxLogs {
        tx_index,
        ..tx(0x70 + tx_index as u8, PM, data)
    });
    blocks
}

/// The versions file of the live run, listing `listed` as the perps manager's implementation.
fn versions_listing(listed: Address) -> risex_config::Versions {
    risex_config::Versions::parse(
        &format!(
            "[[version]]\nfrom = 0\ncontracts = \"test\"\nreducer = true\n\
             [version.implementations]\nperps_manager = [\"{listed}\"]\n"
        ),
        &tracked(),
    )
    .unwrap()
}

/// The replay stops where the live run stops: an upgrade of a proxy of ours to an implementation the versions file
/// does not list, found in blocks no live run applied. State ends before the block, and the stop is recorded.
#[tokio::test]
async fn an_upgrade_to_an_unlisted_implementation_stops_state_before_the_block() {
    let dir = tempfile::tempdir().unwrap();
    let unlisted = Address::with_last_byte(9);
    let upgraded = Upgraded {
        implementation: unlisted,
    };
    log_dir_of(
        dir.path(),
        with_log_in(blocks(), 112, 1, upgraded.encode_log_data()),
    );
    let report = replay(
        dir.path(),
        5,
        tracked(),
        versions_listing(Address::with_last_byte(8)),
        grids((5, 6)),
    )
    .await
    .unwrap();
    assert_eq!(report.stops.len(), 1);
    assert_eq!(report.stops[0].block, 112);
    assert_eq!(
        report.stops[0].cause,
        format!(
            "contracts upgraded at block 112: perps_manager now runs {unlisted}, which config/versions.toml does not list"
        )
    );
    assert_eq!(Coverage::load(dir.path()).unwrap().stops(), report.stops);
    assert_eq!(
        risex_dapp::history::open(dir.path())
            .unwrap()
            .state_ranges()[0]
            .last,
        111
    );
    assert_eq!(
        snapshot_names(dir.path()),
        ["100.snap.zst", "105.snap.zst", "110.snap.zst"]
    );
    // The same block with the implementation listed is not a stop.
    let clean = tempfile::tempdir().unwrap();
    log_dir_of(
        clean.path(),
        with_log_in(blocks(), 112, 1, upgraded.encode_log_data()),
    );
    let listed = replay(
        clean.path(),
        5,
        tracked(),
        versions_listing(unlisted),
        grids((5, 6)),
    )
    .await
    .unwrap();
    assert!(listed.stops.is_empty());
}

/// A collateral token's `Upgraded` that decodes, to an implementation the versions file does not list, is no stop in
/// the replay, as in the live run: the versions file lists none for a token ([`risex_config::Emitters::ours`]).
#[tokio::test]
async fn an_upgrade_of_a_collateral_token_does_not_stop_the_replay() {
    let dir = tempfile::tempdir().unwrap();
    let upgraded = Upgraded {
        implementation: Address::with_last_byte(9),
    };
    let mut blocks = blocks();
    blocks[12].txs.push(TxLogs {
        tx_index: 1,
        ..tx(0x71, TOKEN, upgraded.encode_log_data())
    });
    log_dir_of(dir.path(), blocks);
    let report = replay(
        dir.path(),
        5,
        common::tracked_with_token(),
        no_implementations(),
        grids((5, 6)),
    )
    .await
    .unwrap();
    assert!(report.stops.is_empty(), "{:?}", report.stops);
    assert_eq!(report.blocks_replayed, 20);
}

/// A log of a contract of ours that no event of the ABI decodes stops the replay at its block, as it stops the live
/// run.
#[tokio::test]
async fn an_undecodable_log_of_a_tracked_contract_stops_state_before_the_block() {
    let dir = tempfile::tempdir().unwrap();
    let unknown = alloy::primitives::LogData::new_unchecked(
        vec![B256::repeat_byte(0x22)],
        Default::default(),
    );
    log_dir_of(dir.path(), with_log_in(blocks(), 112, 1, unknown));
    let report = replay(
        dir.path(),
        5,
        tracked(),
        no_implementations(),
        grids((5, 6)),
    )
    .await
    .unwrap();
    assert_eq!(report.stops.len(), 1);
    assert_eq!(report.stops[0].block, 112);
    assert!(
        report.stops[0]
            .cause
            .starts_with(&format!("a log of perps_manager ({PM}) does not decode")),
        "{}",
        report.stops[0].cause
    );
    assert_eq!(
        risex_dapp::history::open(dir.path())
            .unwrap()
            .state_ranges()[0]
            .last,
        111
    );
}

/// A block with both causes records the one of the earlier transaction, as the live run does (`min_by_key` of the
/// transaction index): an upgrade first and the new code's first event after it, which does not decode, is recorded as
/// the upgrade, the root cause.
#[tokio::test]
async fn a_block_with_two_causes_records_the_one_of_the_earlier_transaction() {
    let upgraded = Upgraded {
        implementation: Address::with_last_byte(9),
    };
    let unknown = alloy::primitives::LogData::new_unchecked(
        vec![B256::repeat_byte(0x22)],
        Default::default(),
    );
    // (the upgrade's transaction, the undecodable log's, what the stop's cause starts with)
    let cases = [
        (1, 2, "contracts upgraded at block 112"),
        (2, 1, "a log of perps_manager"),
    ];
    for (upgrade_tx, undecodable_tx, starts) in cases {
        let dir = tempfile::tempdir().unwrap();
        let blocks = with_log_in(blocks(), 112, upgrade_tx, upgraded.encode_log_data());
        log_dir_of(
            dir.path(),
            with_log_in(blocks, 112, undecodable_tx, unknown.clone()),
        );
        let report = replay(
            dir.path(),
            5,
            tracked(),
            no_implementations(),
            grids((5, 6)),
        )
        .await
        .unwrap();
        assert_eq!(report.stops.len(), 1);
        assert_eq!(report.stops[0].block, 112);
        assert!(
            report.stops[0].cause.starts_with(starts),
            "upgrade at tx {upgrade_tx}, undecodable at tx {undecodable_tx}: {}",
            report.stops[0].cause
        );
    }
}

/// A block whose own undecodable logs fill the reducer's rows (it keeps the most recent `ROWS_KEPT`, whoever emitted
/// them) is read again from its logs: the rows then hold no log of a tracked contract, and the replay still stops.
/// The log stores [`STRANGER`], which the replay's tracked list does not name, so the block carries both kinds.
#[tokio::test]
async fn a_block_that_fills_the_reducers_rows_with_undecodable_logs_still_stops_the_replay() {
    let dir = tempfile::tempdir().unwrap();
    let unknown = alloy::primitives::LogData::new_unchecked(
        vec![B256::repeat_byte(0x22)],
        Default::default(),
    );
    let log = |address| Log {
        address,
        data: unknown.clone(),
    };
    let mut blocks = blocks();
    let block = blocks.iter_mut().find(|b| b.number == 112).unwrap();
    // The tracked contract's log first, then enough of the stranger's to push it out of the rows.
    let logs = std::iter::once(log(PM))
        .chain((0..risex_dapp::ROWS_KEPT).map(|_| log(STRANGER)))
        .collect();
    block.txs.push(TxLogs {
        tx_index: 1,
        tx_hash: B256::repeat_byte(0x78),
        from: Default::default(),
        first_log_index: 0,
        logs,
    });
    log_dir_of(dir.path(), blocks);
    let report = replay(
        dir.path(),
        5,
        tracked(),
        no_implementations(),
        grids((5, 6)),
    )
    .await
    .unwrap();
    assert_eq!(report.stops.len(), 1);
    assert_eq!(report.stops[0].block, 112);
    assert!(report.stops[0].cause.starts_with("a log of perps_manager"));
}

// About 3 s of wall time: `confirm_grid` retries the refused call with its real backoff (200, 400, 800 and 1,600 ms),
// on a blocking thread. `start_paused` does not drive it: the paused clock is advanced only when the runtime idles,
// and the test hangs.
#[tokio::test]
async fn a_node_that_cannot_be_asked_ends_the_replay_and_records_no_stop() {
    let dir = tempfile::tempdir().unwrap();
    log_dir(dir.path());
    let error = replay(dir.path(), 5, tracked(), no_implementations(), Down)
        .await
        .unwrap_err();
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
