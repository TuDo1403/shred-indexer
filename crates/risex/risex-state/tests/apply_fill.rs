//! `Position::apply_fill` against worked cases of R§2.0, one per branch and per rounding rule.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{I256, U256};
use risex_state::{
    ids::Side::{self, Buy, Sell},
    position::{
        MarginMode::{self, Cross, Isolated},
        Position,
    },
};

const W: i128 = 1_000_000_000_000_000_000;

const fn pos(
    size: i128,
    quote: i128,
    last_funding: i128,
    leverage: u8,
    margin_mode: MarginMode,
    iso: i128,
) -> Position {
    Position {
        size,
        quote,
        last_funding,
        leverage,
        margin_mode,
        isolated_balance: iso as u128,
    }
}

/// Applies one fill and checks the whole resulting position, the pnl and both open-interest figures.
#[allow(clippy::too_many_arguments)]
fn check(
    before: Position,
    funding: i128,
    s: i128,
    q: i128,
    fees: i128,
    side: Side,
    after: Position,
    pnl: i128,
) {
    let mut p = before;
    let out = p
        .apply_fill(
            funding,
            U256::from(s),
            U256::from(q),
            I256::try_from(fees).unwrap(),
            side,
            20,
        )
        .unwrap();
    assert_eq!(p, after);
    assert_eq!(out.pnl, I256::try_from(pnl).unwrap());
    assert_eq!(out.open_interest_before, before.size.unsigned_abs());
    assert_eq!(out.open_interest_after, after.size.unsigned_abs());
}

#[test]
fn opens_long_from_flat() {
    check(
        pos(0, 0, 0, 0, Cross, 0),
        5,
        2 * W,
        200 * W,
        W,
        Buy,
        pos(2 * W, -201 * W, 5, 0, Cross, 0),
        0,
    );
}
#[test]
fn partial_reduction_realizes_nothing() {
    check(
        pos(2 * W, -201 * W, 5, 0, Cross, 0),
        5,
        W,
        110 * W,
        0,
        Sell,
        pos(W, -91 * W, 5, 0, Cross, 0),
        0,
    );
}
#[test]
fn close_realizes_the_residual_quote() {
    check(
        pos(W, -91 * W, 5, 0, Cross, 0),
        5,
        W,
        120 * W,
        2 * W,
        Sell,
        pos(0, 0, 5, 0, Cross, 0),
        27 * W,
    );
}
#[test]
fn flip_realizes_the_closed_leg() {
    check(
        pos(W, -100 * W, 0, 0, Cross, 0),
        0,
        3 * W,
        330 * W,
        0,
        Sell,
        pos(-2 * W, 220 * W, 0, 0, Cross, 0),
        10 * W,
    );
}
#[test]
fn flip_reseeds_isolated_margin() {
    check(
        pos(W, -100 * W, 0, 10, Isolated, 7 * W),
        0,
        3 * W,
        330 * W,
        0,
        Sell,
        pos(-2 * W, 220 * W, 0, 10, Isolated, 22 * W),
        10 * W,
    );
}
#[test]
fn close_clears_isolated_margin() {
    check(
        pos(W, -91 * W, 0, 10, Isolated, 9 * W),
        0,
        W,
        120 * W,
        0,
        Sell,
        pos(0, 0, 0, 10, Isolated, 0),
        29 * W,
    );
}
#[test]
fn isolated_open_uses_max_leverage_when_unset() {
    check(
        pos(0, 0, 0, 0, Isolated, 0),
        0,
        W,
        100 * W + 1,
        0,
        Buy,
        pos(W, -(100 * W + 1), 0, 0, Isolated, 5 * W + 1),
        0,
    );
}
#[test]
fn isolated_reduction_leaves_margin() {
    check(
        pos(2 * W, -200 * W, 0, 10, Isolated, 20 * W),
        0,
        W,
        100 * W,
        0,
        Sell,
        pos(W, -100 * W, 0, 10, Isolated, 20 * W),
        0,
    );
}
#[test]
fn funding_is_settled_into_quote() {
    check(
        pos(2 * W, -200 * W, W, 0, Cross, 0),
        3 * W / 2,
        W,
        100 * W,
        0,
        Buy,
        pos(3 * W, -301 * W, 3 * W / 2, 0, Cross, 0),
        0,
    );
}
#[test]
fn funding_truncates_toward_zero() {
    // Owed funding is -1.5 wei, truncated to -1: the short receives 1 wei, realized on the close.
    check(
        pos(-3, 0, 0, 0, Cross, 0),
        W / 2,
        3,
        0,
        0,
        Buy,
        pos(0, 0, W / 2, 0, Cross, 0),
        1,
    );
}
#[test]
fn flat_position_still_advances_funding() {
    check(
        pos(0, 0, 7, 0, Cross, 0),
        9,
        W,
        100 * W,
        0,
        Buy,
        pos(W, -100 * W, 9, 0, Cross, 0),
        0,
    );
}
#[test]
fn overflow_leaves_the_position_unchanged() {
    // A Sell quote of 2^127 makes the stored quote exceed int128.
    let before = pos(0, 0, 0, 0, Cross, 0);
    let mut p = before;
    let r = p.apply_fill(
        1,
        U256::from(W),
        U256::from(1u128 << 127),
        I256::ZERO,
        Sell,
        20,
    );
    assert!(r.is_err());
    assert_eq!(p, before);
}
#[test]
fn isolated_margin_above_uint112_is_an_overflow() {
    let before = pos(0, 0, 0, 1, Isolated, 0);
    let mut p = before;
    // Margin at 1x equals the quote: 2^112 does not fit uint112.
    let r = p.apply_fill(
        0,
        U256::from(W),
        U256::from(1u128 << 112),
        I256::ZERO,
        Buy,
        20,
    );
    assert!(r.is_err());
    assert_eq!(p, before);
}
