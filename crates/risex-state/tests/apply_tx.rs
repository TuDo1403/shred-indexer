//! `State::apply_tx`: one transaction's raw logs, decoded, applied in order and closed.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::{
    primitives::{Address, Log},
    sol_types::SolEvent,
};
use common::*;
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_state::{ids::Side, reduce::ReduceError};

fn deposit(receiver: Address, amount: u64) -> Event {
    Event::Risex(Ev::DepositedCollateral(E::DepositedCollateral {
        payer: STRANGER,
        receiver,
        token: USDC,
        amount: alloy::primitives::U256::from(amount),
    }))
}

/// The raw log `emitter` would emit for `event`.
fn log(emitter: Address, event: &Event) -> Log {
    let data = match event {
        Event::Risex(Ev::OnTakeLevel_1(e)) => e.encode_log_data(),
        Event::Risex(Ev::PlaceOrder(e)) => e.encode_log_data(),
        Event::Risex(Ev::DepositedCollateral(e)) => e.encode_log_data(),
        other => panic!("no encoder for {other:?}"),
    };
    Log {
        address: emitter,
        data,
    }
}

#[test]
fn apply_tx_applies_logs_in_order_and_ends_the_transaction() {
    let mut s = state();
    let errors = s.apply_tx(&[
        log(PM, &take(7, Side::Buy, 100_000, W, 0, 0, 0)),
        log(OM, &place(PM, 7, Side::Buy)),
    ]);
    assert_eq!(errors, []);
    assert_eq!(s.position(M, 7).size, W);
    // Nothing of the transaction is left open: a taker level without its `PlaceOrder` would be reported
    // by the next call.
    assert_eq!(s.apply_tx(&[]), []);
    assert!(s.sliced_placements().is_empty());
}

#[test]
fn apply_tx_reports_a_transaction_left_open() {
    let mut s = state();
    let errors = s.apply_tx(&[log(PM, &take(7, Side::Buy, 100_000, W, 0, 0, 0))]);
    assert_eq!(
        errors,
        [ReduceError::DanglingTakerFill { market: M, user: 7 }]
    );
    assert_eq!(s.apply_tx(&[]), []);
}

#[test]
fn apply_tx_returns_the_error_and_continues() {
    let mut s = state();
    let before = s.balance(USDC, 7);
    let undecodable = Log::new_unchecked(PM, vec![], Default::default());
    let errors = s.apply_tx(&[
        log(PM, &take_in(99, 7, Side::Buy)),
        undecodable,
        log(CM, &deposit(ALICE, 5_000_000)),
    ]);
    assert_eq!(errors, [ReduceError::UnknownMarket(99)]);
    assert_eq!(s.balance(USDC, 7) - before, i(5 * W));
}

#[test]
fn take_inexact_returns_the_reports_and_clears_them() {
    let mut s = state();
    seed(
        &mut s,
        7,
        risex_state::position::Position {
            size: -W,
            quote: W,
            ..Default::default()
        },
    );
    // A buy of two units through a short of one, in a market without a book: reported, not applied.
    let errors = s.apply_tx(&[
        log(PM, &take(7, Side::Buy, 100_000, 2 * W, 0, 0, 0)),
        log(OM, &place(PM, 7, Side::Buy)),
    ]);
    assert_eq!(errors, []);
    let taken = s.take_inexact();
    assert_eq!(taken.len(), 1);
    assert_eq!((taken[0].0, taken[0].1), (M, 7));
    assert!(s.inexact().is_empty());
    assert!(s.take_inexact().is_empty());
}
