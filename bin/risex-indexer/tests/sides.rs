//! The two sides of a run on their own: what the pending side does when its observer is cut off and when the
//! sealed side takes nothing, and what the copy a rollback hands the pending side keeps.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{sync::Arc, time::Duration};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use common::{glue, start_monitor};
use rise_engine::{host::Host, pending::PendingSide, progress::Progress};
use rise_order::Apply;
use rise_plugin::{At, Dapp};
use rise_source::TxLogs;
use risex_abi::RisexEvents::DepositedCollateral;
use risex_dapp::Risex;
use risex_indexer::{glue::NodeReads, monitor::MonitorOptions};
use risex_state::state::{Contracts, State};

const ALICE: Address = Address::repeat_byte(0xaa);
const TOKEN: Address = Address::repeat_byte(0x70);
const CM: Address = Address::repeat_byte(3);

const fn contracts() -> Contracts {
    let contract = Address::repeat_byte;
    Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: CM,
        collateral_limit_keeper: Address::repeat_byte(0x9a),
        fee_manager: contract(4),
        funding: contract(5),
        account_registry: contract(6),
        oracle: contract(7),
        stork: contract(8),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    }
}

struct NoBook;

impl NodeReads for NoBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no order book here"))
    }
}

/// Alice (user 9) deposits 5 tokens: the transaction a monitor notes and has not published.
fn noted() -> (Risex, Host<Risex>) {
    let mut state = State::new(contracts());
    state.register(ALICE, 9);
    state.set_token_decimals(TOKEN, 6);
    let options = MonitorOptions {
        shards: 1,
        wake: true,
        queue: 64,
        shard_queue: 1_024,
        batch: 32,
        out: None,
        hold: None,
        shard_hold: None,
        feed: None,
    };
    let mut reducer = Risex::new(state);
    let mut monitor = start_monitor(&options, &mut reducer).unwrap();
    let event = DepositedCollateral {
        payer: ALICE,
        receiver: ALICE,
        token: TOKEN,
        amount: U256::from(5_000_000),
    };
    let tx = TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(1),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log {
            address: CM,
            data: event.encode_log_data(),
        }],
    };
    Apply::apply(&mut reducer, 100, 1_000, &tx);
    let at = At { block: 100, tx: 0 };
    monitor.note_tx(&mut reducer, &tx, false, at, None);
    assert_eq!(monitor.pending_notes(), 1);
    (reducer, monitor)
}

/// A rollback the sealed side never answered leaves the loop with notes outstanding and a stand-in for
/// pending's state: nothing noted is published from it (its accounts would be records of an empty state),
/// and the doubt the sealed side's stop leaves is still told.
#[test]
fn nothing_noted_is_published_after_a_rollback_that_did_not_complete() {
    let progress = Progress::new(99);
    progress.stop_at(101, 0);
    let (reducer, mut monitor) = noted();
    // What the loop does when the sealed side ended before it answered a rollback.
    monitor.rollback_lost();
    let stopped = progress.stopped().map(|(block, tx)| At { block, tx });
    let report = monitor.end(&reducer, stopped);
    assert_eq!(report.flushes, 0, "{report:?}");
    assert_eq!(report.suspect_periods, 1, "{report:?}");
    // What a loop that was not interrupted does: the noted accounts are published.
    let (reducer, monitor) = noted();
    let stopped = Progress::new(99)
        .stopped()
        .map(|(block, tx)| At { block, tx });
    let report = monitor.end(&reducer, stopped);
    assert_eq!(report.flushes, 1, "{report:?}");
}

/// Blocks that are all there, without transactions.
struct EmptyBlocks;

impl rise_source::BlockSource for EmptyBlocks {
    async fn block(&mut self, number: u64) -> Result<rise_source::Block, rise_source::SourceError> {
        Ok(rise_source::Block {
            parent_hash: None,
            number,
            hash: B256::repeat_byte(number as u8),
            timestamp: 1_000 + number,
            txs: Vec::new(),
        })
    }
}

/// The sealed side takes nothing, as one stuck for ever: the channel to it fills, and a pending side that
/// waits on it past a stop and a hurry would hold the run. The hurry ends it, and the block it could not
/// hand over is reported unsealed.
#[tokio::test(start_paused = true)]
async fn a_hurry_ends_a_wait_on_a_sealed_side_that_takes_nothing() {
    let (to, _held) = tokio::sync::mpsc::channel(1);
    let side = PendingSide {
        reducer: Risex::new(State::new(contracts())),
        host: None,
        glue: Arc::new(glue(NoBook)),
        to,
        progress: Arc::new(Progress::new(99)),
        status: None,
    };
    let (_shreds_to, shreds) = tokio::sync::mpsc::channel(1);
    let handle = tokio::runtime::Handle::current();
    let run = side.run(
        100,
        shreds,
        EmptyBlocks,
        Duration::from_millis(10),
        &handle,
        tokio::time::sleep(Duration::from_secs(1)),
        tokio::time::sleep(Duration::from_secs(2)),
    );
    let ended = tokio::time::timeout(Duration::from_secs(10), run).await;
    let end = ended
        .expect("the run is held by a sealed side that takes nothing")
        .unwrap();
    assert!(
        end.followed.unsealed.is_some(),
        "{:?}",
        end.followed.unsealed
    );
}

fn reducer() -> Risex {
    Risex::new(State::new(contracts()))
}

/// A rollback replaces pending's state by a copy of the sealed one: the copy keeps what pending asked its
/// state to report and to remember, or the settling of the gaps stops working after the first rollback.
#[test]
fn the_copy_for_pending_keeps_the_pending_settings() {
    let sealed = reducer();
    let mut old = reducer();
    old.state.report_touched(true);
    old.state.report_forgotten(true);
    let copy = sealed.copy_for(&old);
    assert!(copy.state.reporting());
    assert!(copy.state.forgetting());
    let plain = sealed.copy_for(&reducer());
    assert!(!plain.state.reporting() && !plain.state.forgetting());
}
