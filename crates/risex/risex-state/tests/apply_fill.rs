//! `Position::apply_fill` against worked cases of R§2.0, one per branch and per rounding rule.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{I256, U256};
use proptest::prelude::*;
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
            false,
        )
        .unwrap();
    assert_eq!(p, after);
    assert_eq!(out.pnl, I256::try_from(pnl).unwrap());
    assert_eq!(out.open_interest_before, before.size.unsigned_abs());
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
        false,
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
        false,
    );
    assert!(r.is_err());
    assert_eq!(p, before);
}

fn i(x: i128) -> I256 {
    I256::try_from(x).unwrap()
}

/// Contracts v0.1.32: one unit of four closed, the fee and the funding owed first out of the quote.
#[test]
fn a_released_reduction_settles_its_slice_like_a_close() {
    let before = pos(4 * W, -400 * W, 0, 10, Isolated, 40 * W);
    // (accumulated funding, sale quote, fee) -> (quote kept, reserve kept, profit). The slice carries 10 of reserve.
    for ((funding, quote, fee), (kept, reserve, pnl)) in [
        ((0, 110 * W, 0), (-300 * W, 30 * W, 10 * W)),
        ((0, 110 * W, W), (-300 * W, 30 * W, 9 * W)),
        ((W, 110 * W, 0), (-303 * W, 30 * W, 9 * W)),
        // A loss the slice's reserve covers to the wei is realized; one wei more, and the slice stays in the position.
        ((0, 90 * W, 0), (-300 * W, 30 * W, -10 * W)),
        ((0, 90 * W - 1, 0), (-310 * W - 1, 40 * W, 0)),
    ] {
        let mut p = before;
        let out = p
            .apply_fill(
                funding,
                U256::from(W),
                U256::from(quote),
                i(fee),
                Sell,
                20,
                true,
            )
            .unwrap();
        assert_eq!(p, pos(3 * W, kept, funding, 10, Isolated, reserve));
        assert_eq!(out.pnl, i(pnl));
    }
}

/// The kept part's quote is rounded in its favor whichever sign it has, and its reserve is rounded up.
#[test]
fn a_released_reduction_rounds_for_the_kept_part() {
    let reduce = |size: i128, quote: i128, reserve: i128, side: Side| {
        let mut p = pos(size, quote, 0, 10, Isolated, reserve);
        let out = p
            .apply_fill(0, U256::ONE, U256::ZERO, i(0), side, 20, true)
            .unwrap();
        (p.quote, p.isolated_balance, out.pnl)
    };
    // 10 * 2 / 3 = 6.67 up to 7; 10 / 3 of the reserve released, down to 3.
    assert_eq!(reduce(-3, 10, 10, Buy), (7, 7, i(3)));
    // An exact share is not rounded.
    assert_eq!(reduce(-3, 9, 9, Buy), (6, 6, i(3)));
    // -6.67 up to -6: a loss of 4, which a release of 4 covers and one of 3 does not.
    assert_eq!(reduce(3, -10, 12, Sell), (-6, 8, i(-4)));
    assert_eq!(reduce(3, -10, 10, Sell), (-10, 10, i(0)));
}

proptest! {
    /// The flag changes a partial reduce of an Isolated position and nothing else, and there it only moves value out
    /// of the position: what is realized leaves the quote, and the reserve never grows.
    #[test]
    fn a_release_moves_value_and_creates_none(
        size in -1_000..1_000i128, quote in -1_000_000..1_000_000i128, reserve in 0..1_000_000i128,
        fill in 1..2_000i128, price in 0..1_000i128, fee in -100..100i128, isolated: bool, buy: bool,
    ) {
        let mode = if isolated { Isolated } else { Cross };
        let before = pos(size, quote, 0, 10, mode, if isolated { reserve } else { 0 });
        let side = if buy { Buy } else { Sell };
        let run = |release| {
            let mut p = before;
            let out = p
                .apply_fill(0, U256::from(fill), U256::from(fill * price), i(fee), side, 20, release)
                .unwrap();
            (p, out.pnl)
        };
        let ((kept, kept_pnl), (released, pnl)) = (run(false), run(true));
        let partial = isolated && kept.size != 0 && (kept.size < 0) == (size < 0)
            && kept.size.unsigned_abs() < size.unsigned_abs();
        if partial {
            prop_assert_eq!(kept_pnl, i(0));
            prop_assert_eq!(released.size, kept.size);
            prop_assert_eq!(i(released.quote) + pnl, i(kept.quote));
            prop_assert!(released.isolated_balance <= kept.isolated_balance);
            // Cross never pays an Isolated loss.
            let margin = (kept.isolated_balance - released.isolated_balance) as i128;
            prop_assert!(pnl + i(margin) >= i(0));
        } else {
            prop_assert_eq!((released, pnl), (kept, kept_pnl));
        }
    }
}
