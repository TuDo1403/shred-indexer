//! `apply_block`: the order a block is applied in, and where `upto` stops it.
#![allow(missing_docs, clippy::unwrap_used)]

mod history_common;

use alloy::primitives::{Address, I256};
use history_common::{INDEXES, TOKEN, USER, amount, balance_after, block, deposit, start, wad};
use rise_history::{apply_block, apply_block_with};
use rise_source::Block;
use risex_dapp::{Risex, history::apply_block_observed};

fn balance(state: &risex_state::state::State) -> I256 {
    state.balance(TOKEN, USER)
}

/// The block applied the way `shadow` did before it shared this routine.
fn as_shadow_did(state: &mut risex_state::state::State, block: &Block) {
    state.begin_block(block.timestamp);
    for tx in &block.txs {
        state.apply_tx(&tx.logs);
        state.take_inexact();
    }
}

#[test]
fn the_whole_block_equals_what_shadow_applies() {
    let block = block(101, &INDEXES);
    let (mut shared, mut by_hand) = (Risex::new(start()), start());
    let errors = apply_block(&mut shared, &block, None);
    as_shadow_did(&mut by_hand, &block);
    assert!(errors.is_none());
    assert_eq!(shared.state, by_hand);
    assert_eq!(balance(&shared.state), balance_after(101..102, None));
}

#[test]
fn upto_stops_after_that_transaction() {
    let block = block(101, &INDEXES);
    let mut state = Risex::new(start());
    apply_block(&mut state, &block, Some(2));
    assert_eq!(balance(&state.state), balance_after(0..0, Some((101, 2))));
    // The rest by hand, with no second block time, is the whole block.
    for tx in block.txs.iter().filter(|tx| tx.tx_index > 2) {
        state.state.apply_tx(&tx.logs);
    }
    let mut whole = Risex::new(start());
    apply_block(&mut whole, &block, None);
    assert_eq!(state.state, whole.state);
}

#[test]
fn upto_past_the_last_transaction_is_the_whole_block() {
    let block = block(101, &INDEXES);
    let (mut past, mut whole) = (Risex::new(start()), Risex::new(start()));
    apply_block(&mut past, &block, Some(1_000));
    apply_block(&mut whole, &block, None);
    assert_eq!(past.state, whole.state);
}

#[test]
fn upto_between_two_stored_transactions_applies_the_earlier_ones() {
    // Transactions 0, 2 and 5 are stored; 3 and 4 are not.
    let block = block(101, &INDEXES);
    for (upto, last_applied) in [(0, 0), (1, 0), (3, 2), (4, 2), (5, 5)] {
        let mut state = Risex::new(start());
        apply_block(&mut state, &block, Some(upto));
        assert_eq!(
            balance(&state.state),
            balance_after(0..0, Some((101, last_applied))),
            "upto {upto}"
        );
    }
}

#[test]
fn an_empty_block_still_moves_the_block_time() {
    let mut state = Risex::new(start());
    let before = state.state.clone();
    apply_block(&mut state, &block(101, &[]), None);
    assert_eq!(state.state.now(), 1_101);
    assert_ne!(state.state, before);
    assert_eq!(balance(&state.state), balance(&before));
}

#[test]
fn the_time_is_set_once_before_the_first_transaction_even_when_none_is_applied() {
    // `upto` before the first stored transaction: the block's time is still the block's.
    let mut state = Risex::new(start());
    apply_block(&mut state, &block(101, &[3]), Some(1));
    assert_eq!(state.state.now(), 1_101);
    assert_eq!(balance(&state.state), I256::ZERO);
}

#[test]
fn an_error_names_its_transaction() {
    let mut block = block(101, &[0, 2]);
    // The second transaction deposits for an address the registry does not know.
    block.txs[1].logs = vec![deposit(Address::repeat_byte(0xbb), 5)];
    let mut state = Risex::new(start());
    let errors = apply_block(&mut state, &block, None);
    let errors: Vec<_> = errors.into_iter().collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, 2);
    assert!(errors[0].1.contains("no user id"), "{errors:?}");
    // The first transaction's deposit stays.
    assert_eq!(state.state.balance(TOKEN, USER), wad(amount(101, 0)));
}

#[test]
fn a_transaction_with_two_errors_is_named_by_its_first() {
    let mut block = block(101, &[0]);
    let (first, second) = (Address::repeat_byte(0xbb), Address::repeat_byte(0xcc));
    block.txs[0].logs = vec![deposit(first, 5), deposit(second, 6)];
    let mut state = Risex::new(start());
    let (tx_index, text) = apply_block(&mut state, &block, None).unwrap();
    assert_eq!(state.errors, 2);
    assert_eq!(tx_index, 0);
    assert!(text.contains(&first.to_string()), "{text}");
    assert!(!text.contains(&second.to_string()), "{text}");
}

#[test]
fn the_step_form_calls_back_for_the_transactions_in_order() {
    let block = block(101, &INDEXES);
    let mut seen = Vec::new();
    let mut state = Risex::new(start());
    apply_block_with(&mut state, &block, Some(2), |state, tx| {
        assert_eq!(state.state.now(), 1_101);
        seen.push(tx.tx_index);
    });
    assert_eq!(seen, [0, 2]);
}

#[test]
fn observe_sees_the_time_before_the_first_tx() {
    let block = block(101, &INDEXES);
    let mut state = Risex::new(start());
    let mut seen: Vec<(Option<u32>, u64, I256)> = Vec::new();
    let report = apply_block_observed(&mut state, &block, |state, tx| {
        seen.push((tx.map(|tx| tx.tx_index), state.now(), balance(state)));
    });
    assert!(report.errors.is_empty());
    // Once with no transaction, when the time is the block's and nothing is applied; then after each one.
    assert_eq!(seen.len(), INDEXES.len() + 1);
    assert_eq!(seen[0], (None, 1_101, balance(&start())));
    let indexes: Vec<_> = seen[1..].iter().map(|s| s.0).collect();
    assert_eq!(indexes, INDEXES.map(Some));
    for (s, index) in seen[1..].iter().zip(INDEXES) {
        assert_eq!(
            s.2,
            balance_after(0..0, Some((101, index))),
            "after tx {index}"
        );
    }
    // The state it leaves is the plain one's.
    let mut plain = Risex::new(start());
    apply_block(&mut plain, &block, None);
    assert_eq!(state.state, plain.state);
}

#[test]
fn observe_sees_the_time_of_a_block_without_transactions() {
    let mut state = Risex::new(start());
    let mut seen = Vec::new();
    apply_block_observed(&mut state, &block(101, &[]), |state, tx| {
        seen.push((tx.is_none(), state.now()));
    });
    assert_eq!(seen, [(true, 1_101)]);
}
