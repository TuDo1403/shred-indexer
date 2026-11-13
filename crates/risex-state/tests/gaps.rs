//! The resting-gap rule of one placement (M§4.3) and the Isolated maker credit (M§4.8).
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::U256;
use risex_state::{
    gaps::{Gaps, staged_gaps},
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
