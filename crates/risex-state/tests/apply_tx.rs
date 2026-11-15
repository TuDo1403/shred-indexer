//! `State::apply_tx`: one transaction's raw logs, decoded, applied in order and closed.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::{
    primitives::{Address, Log},
    sol_types::SolEvent,
};
use common::*;
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_state::{
    ids::Side,
    reduce::{ReduceError, TxReport},
};

/// The reducer's errors of a transaction, without where they came from.
fn reasons(report: &TxReport) -> Vec<ReduceError> {
    report.errors.iter().map(|e| e.error.clone()).collect()
}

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
    assert!(errors.is_clean());
    assert_eq!(s.position(M, 7).size, W);
    // Nothing of the transaction is left open: a taker level without its `PlaceOrder` would be reported
    // by the next call.
    assert!(s.apply_tx(&[]).is_clean());
    assert!(s.sliced_placements().is_empty());
}

#[test]
fn apply_tx_reports_a_transaction_left_open() {
    let mut s = state();
    let errors = s.apply_tx(&[log(PM, &take(7, Side::Buy, 100_000, W, 0, 0, 0))]);
    assert_eq!(
        reasons(&errors),
        [ReduceError::DanglingTakerFill { market: M, user: 7 }]
    );
    assert!(s.apply_tx(&[]).is_clean());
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
    assert_eq!(reasons(&errors), [ReduceError::UnknownMarket(99)]);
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
    assert!(errors.is_clean());
    let taken = s.take_inexact();
    assert_eq!(taken.len(), 1);
    assert_eq!((taken[0].0, taken[0].1), (M, 7));
    assert!(s.inexact().is_empty());
    assert!(s.take_inexact().is_empty());
}

#[test]
fn an_error_names_its_log_and_its_event() {
    let mut s = state();
    let report = s.apply_tx(&[
        log(CM, &deposit(ALICE, 5_000_000)),
        log(PM, &take_in(99, 7, Side::Buy)),
    ]);
    let [error] = &report.errors[..] else {
        panic!("{:?}", report.errors)
    };
    assert_eq!(error.log, Some(1));
    assert_eq!(error.event, Some("OnTakeLevel"));
    assert_eq!(error.error, ReduceError::UnknownMarket(99));
    assert_eq!(error.to_string(), "OnTakeLevel (log 1): unknown market 99");
}

#[test]
fn the_error_of_a_transaction_left_open_names_no_log() {
    let mut s = state();
    let report = s.apply_tx(&[log(PM, &take(7, Side::Buy, 100_000, W, 0, 0, 0))]);
    let [error] = &report.errors[..] else {
        panic!("{:?}", report.errors)
    };
    assert_eq!((error.log, error.event), (None, None));
    assert_eq!(error.to_string(), error.error.to_string());
}

#[test]
fn a_log_that_does_not_decode_is_reported_by_its_position_and_is_no_error() {
    let mut s = state();
    let report = s.apply_tx(&[
        log(CM, &deposit(ALICE, 5_000_000)),
        Log::new_unchecked(PM, vec![], Default::default()),
        Log::new_unchecked(
            PM,
            vec![alloy::primitives::B256::repeat_byte(9)],
            Default::default(),
        ),
    ]);
    assert!(report.errors.is_empty());
    let positions: Vec<usize> = report.undecodable.iter().map(|(at, _)| *at).collect();
    assert_eq!(positions, [1, 2]);
    assert!(!report.is_clean());
}
