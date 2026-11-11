//! The resting-gap rule of one placement (M§4.3) and the Isolated maker credit (M§4.8).
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::U256;
use risex_state::{
    gaps::{Gaps, isolated_fill_credit, staged_gaps},
    ids::Side::{Buy, Sell},
};

const E18: u128 = 1_000_000_000_000_000_000;

fn e18(n: u128) -> U256 {
    U256::from(n * E18)
}
const fn gaps(bid: u128, ask: u128) -> Gaps {
    Gaps {
        bid: bid * E18,
        ask: ask * E18,
    }
}

#[test]
fn first_buy_above_the_mark_sets_bid_and_clears_ask() {
    let staged = staged_gaps(gaps(5, 7), false, false, Buy, e18(103), e18(100));
    assert_eq!(staged, Ok(gaps(3, 0)));
}

#[test]
fn existing_buys_keep_the_larger_gap() {
    let staged = staged_gaps(gaps(5, 7), true, false, Buy, e18(103), e18(100));
    assert_eq!(staged, Ok(gaps(5, 0)));
}

#[test]
fn sell_below_the_mark_ratchets_ask() {
    let staged = staged_gaps(gaps(0, 1), false, true, Sell, e18(98), e18(100));
    assert_eq!(staged, Ok(gaps(0, 2)));
}

#[test]
fn buy_below_the_mark_on_an_empty_side_lowers_bid_to_zero() {
    let staged = staged_gaps(gaps(5, 0), false, false, Buy, e18(99), e18(100));
    assert_eq!(staged, Ok(gaps(0, 0)));
}

#[test]
fn other_side_with_size_is_kept() {
    let staged = staged_gaps(gaps(0, 7), false, true, Buy, e18(101), e18(100));
    assert_eq!(staged, Ok(gaps(1, 7)));
}

const W: i128 = E18 as i128;

/// The credit of one maker chunk with sizes in tenths of a unit and the gap in wei.
fn credit(before: i128, after: i128, claim: u128, gap: u128) -> U256 {
    let tenth = W / 10;
    let claim = U256::from(claim * (E18 / 10));
    isolated_fill_credit(before * tenth, after * tenth, claim, gap).unwrap()
}

#[test]
fn increase_credits_the_chunk() {
    assert_eq!(credit(10, 15, 5, 2 * E18), e18(1));
}

#[test]
fn credit_rounds_up() {
    assert_eq!(credit(0, 5, 5, 3), U256::from(2));
}

#[test]
fn flip_credits_the_new_leg_only() {
    assert_eq!(credit(-10, 20, 30, 2 * E18), e18(4));
}

#[test]
fn close_credits_nothing() {
    assert_eq!(credit(10, 0, 10, 2 * E18), U256::ZERO);
}

#[test]
fn partial_reduction_credits_the_chunk() {
    assert_eq!(credit(20, 10, 10, 2 * E18), e18(2));
}

#[test]
fn zero_gap_credits_nothing() {
    assert_eq!(credit(10, 15, 5, 0), U256::ZERO);
}
