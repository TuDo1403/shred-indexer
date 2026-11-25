//! `apply_block_reporting`: the positions the reducer could not make exact, each with its transaction.
#![allow(missing_docs, clippy::unwrap_used)]

use alloy::{
    primitives::{Address, B256, Log, Uint, address},
    sol_types::SolEvent,
};
use rise_history::apply_block;
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::PlaceOrder;
use risex_dapp::{
    Risex,
    history::{InexactAt, apply_block_reporting},
};
use risex_state::{
    book::Book,
    reduce::Inexact,
    state::{Contracts, Funding, Market, State},
};

const PM: Address = address!("00000000000000000000000000000000000000a1");
const OM: Address = address!("00000000000000000000000000000000000000a2");
const USDC: Address = address!("00000000000000000000000000000000000000c0");
const ALICE: Address = address!("0000000000000000000000000000000000000007");
const BOB: Address = address!("0000000000000000000000000000000000000009");
const M: u16 = 1;

/// One market with a book and no oracle, and users 7 and 9: a resting placement cannot write its gap, so
/// the reducer reports the account's gaps as unknown.
fn state() -> State {
    let mut s = State::new(Contracts {
        perps_manager: PM,
        orders_manager: OM,
        collateral_manager: address!("00000000000000000000000000000000000000a3"),
        collateral_limit_keeper: address!("00000000000000000000000000000000000000a9"),
        fee_manager: address!("00000000000000000000000000000000000000a4"),
        funding: address!("00000000000000000000000000000000000000a5"),
        account_registry: address!("00000000000000000000000000000000000000a6"),
        oracle: address!("00000000000000000000000000000000000000a7"),
        stork: address!("00000000000000000000000000000000000000a8"),
    });
    s.set_market(
        M,
        Market {
            step_size: 1_000_000_000_000_000,
            step_price: 10_000_000_000_000,
            max_leverage: 20,
            maintenance_margin_factor: alloy::primitives::U256::ZERO,
            quote_token: USDC,
            open_interest: 0,
            funding: Funding::default(),
        },
    );
    s.set_book(M, Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0));
    s.register(ALICE, 7);
    s.register(BOB, 9);
    s.set_token_decimals(USDC, 6);
    s
}

/// A resting buy of `owner`, as the orders manager logs it.
fn place(owner: u32) -> Log {
    let id = (u64::from(owner) << 2) | 1; // wide id: resting flag, side buy, owner
    let mut e = PlaceOrder {
        protocol: PM,
        marketId: M,
        orderId: Uint::from(id),
        ..Default::default()
    };
    e.orderParams.sizeSteps = 2;
    e.orderParams.priceTicks = Uint::from(103 * 100_000u32);
    Log {
        address: OM,
        data: e.encode_log_data(),
    }
}

const fn tx(tx_index: u32, logs: Vec<Log>) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(tx_index as u8),
        from: ALICE,
        first_log_index: 0,
        logs,
    }
}

fn block() -> Block {
    Block {
        parent_hash: None,
        number: 101,
        hash: B256::repeat_byte(1),
        timestamp: 1_101,
        txs: vec![tx(3, vec![place(7)]), tx(5, vec![]), tx(8, vec![place(9)])],
    }
}

#[test]
fn apply_block_reports_inexact_with_its_transaction() {
    let mut s = Risex::new(state());
    let report = apply_block_reporting(&mut s, &block(), None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(
        report.inexact,
        [
            InexactAt {
                tx_index: 3,
                market: M,
                user: 7,
                why: Inexact::RestingGap
            },
            InexactAt {
                tx_index: 8,
                market: M,
                user: 9,
                why: Inexact::RestingGap
            },
        ]
    );
}

#[test]
fn upto_limits_what_is_reported() {
    let mut s = Risex::new(state());
    let report = apply_block_reporting(&mut s, &block(), Some(5));
    assert_eq!(report.inexact.len(), 1);
    assert_eq!(report.inexact[0].tx_index, 3);
}

#[test]
fn apply_block_is_unchanged() {
    let (mut plain, mut reporting) = (Risex::new(state()), Risex::new(state()));
    let errors = apply_block(&mut plain, &block(), None);
    let report = apply_block_reporting(&mut reporting, &block(), None);
    assert_eq!(errors.as_ref(), report.errors.first());
    assert_eq!(plain.state, reporting.state);
    // The reports are not part of the state: both forms take them off it.
    assert!(plain.state.inexact().is_empty());
}
