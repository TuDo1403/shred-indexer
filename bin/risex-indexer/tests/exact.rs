//! A mark the reducer raises while following shreds is set from the storage words of its shred.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{future::pending, path::Path, time::Duration};

use alloy::{
    primitives::{Address, B256, Log, U256, Uint},
    sol_types::SolEvent,
};
use common::{
    ALICE, PM, SNAPSHOT_HASH, START, TOKEN, VecSource, paths, shreds, with_snapshot_block,
};
use risex_abi::RisexEvents::PlaceOrder;
use risex_config::Emitters;
use risex_indexer::{
    run::{BookConfigs, ExactFiles, RunReport, run},
    start::choose_start,
};
use risex_layout::{fields::Slots, layout::Layout, roots::Roots};
use risex_source::{
    Block, TxLogs,
    shred::{RawStorage, StreamItem},
};
use risex_state::{
    book::Book,
    state::{Contracts, Funding, Market, State},
};
use tokio::sync::mpsc;

const OM: Address = Address::repeat_byte(2);
const MARKET: u16 = 1;
const USER: u32 = 9;

struct NoGrids;

impl BookConfigs for NoGrids {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no market is opened"))
    }
}

/// Market 1 with a book and no oracle, Alice as user 9: a resting placement of hers is marked `RestingGap`.
fn state() -> State {
    let c = Address::repeat_byte;
    let mut s = State::new(Contracts {
        perps_manager: PM,
        orders_manager: OM,
        collateral_manager: c(3),
        fee_manager: c(4),
        funding: c(5),
        account_registry: c(6),
        oracle: c(7),
        stork: c(8),
    });
    s.set_market(
        MARKET,
        Market {
            step_size: 1_000_000_000_000_000,
            step_price: 10_000_000_000_000,
            max_leverage: 20,
            maintenance_margin_factor: U256::ZERO,
            quote_token: TOKEN,
            open_interest: 0,
            funding: Funding::default(),
        },
    );
    s.set_book(
        MARKET,
        Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0),
    );
    s.register(ALICE, USER);
    s.set_token_decimals(TOKEN, 6);
    s
}

/// Alice's resting placement in market 1.
fn placement() -> Block {
    let mut e = PlaceOrder {
        protocol: PM,
        marketId: MARKET,
        orderId: Uint::from((u64::from(USER) << 2) | 1),
        ..Default::default()
    };
    e.orderParams.sizeSteps = 2;
    e.orderParams.priceTicks = Uint::from(103 * 100_000u32);
    Block {
        number: START,
        hash: B256::repeat_byte(1),
        timestamp: 1_000,
        txs: vec![TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(0x40),
            from: ALICE,
            first_log_index: 0,
            logs: vec![Log {
                address: OM,
                data: e.encode_log_data(),
            }],
        }],
    }
}

fn files() -> ExactFiles {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit");
    ExactFiles {
        roots: format!("{dir}/roots.toml").into(),
        layout: format!("{dir}/layout/layout.json").into(),
    }
}

/// The perps manager's gaps word of Alice in market 1, as a shred's `stateChanges` text, or no words.
fn storage(listed: bool) -> RawStorage {
    let f = files();
    let (roots, layout) = (
        Roots::load(&f.roots).unwrap(),
        Layout::load(&f.layout).unwrap(),
    );
    let slots = Slots {
        roots: &roots,
        layout: &layout,
        perps_manager: PM,
        collateral_manager: Address::repeat_byte(3),
    };
    let word = U256::from(5) | (U256::from(7) << 128);
    let storage = if listed {
        format!(r#""{:#x}":"{word:#x}""#, slots.gaps(MARKET, USER).unwrap())
    } else {
        String::new()
    };
    RawStorage::new(&format!(r#"{{"{PM:#x}":{{"storage":{{{storage}}}}}}}"#))
}

async fn follow(dir: &Path, storage: RawStorage) -> RunReport {
    let snapshot = dir.join("in.snap");
    risex_store::write(&snapshot, 4153, START - 1, SNAPSHOT_HASH, 999, &state()).unwrap();
    let start = choose_start(Some(&snapshot), None).unwrap();
    let blocks = vec![placement()];
    let (tx, rx) = mpsc::channel(8);
    for shred in shreds(&blocks) {
        let now = std::time::Instant::now();
        tx.send(StreamItem::Shred {
            shred,
            recv: now,
            parsed: now,
            storage: Some(storage.clone()),
        })
        .await
        .unwrap();
    }
    drop(tx);
    let mut options = common::options();
    options.tracked = Emitters::parse(&format!(
        "chain_id = 4153\n[emitters]\norders_manager = \"{OM}\"\nperps_manager = \"{PM}\""
    ))
    .unwrap();
    options.exact = Some(files());
    let source = VecSource {
        blocks: with_snapshot_block(blocks),
        latency: common::POLL,
    };
    Box::pin(run(
        &paths(dir),
        &options,
        start,
        rx,
        source,
        &NoGrids,
        tokio::time::sleep(Duration::from_secs(5)),
        pending(),
        None,
    ))
    .await
    .unwrap()
}

#[tokio::test]
async fn a_resting_gap_mark_is_settled_from_the_shreds_words() {
    let dir = tempfile::tempdir().unwrap();
    let report = follow(dir.path(), storage(true)).await;
    assert_eq!(report.inexact.get("RestingGap"), Some(&1), "{report:?}");
    assert_eq!((report.exact_patched, report.exact_unpatched), (1, 0));
}

#[tokio::test]
async fn a_shred_without_the_word_leaves_the_mark() {
    let dir = tempfile::tempdir().unwrap();
    let report = follow(dir.path(), storage(false)).await;
    assert_eq!((report.exact_patched, report.exact_unpatched), (0, 1));
}
