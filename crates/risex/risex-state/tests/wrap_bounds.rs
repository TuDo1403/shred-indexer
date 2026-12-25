//! The sums that `U256` and `I256` do not check (ruint's `+` wraps in every profile, alloy's `I256 +` in
//! release), and the bounds that make each unreachable (register rows 81 to 87 touch it only through the sums named here; `docs/audit/2026-11-correctness.md`
//! section 5). Each test drives its sum to the largest values the reducer can hand it, with margin to spare,
//! and none wraps: so the sums stay as they are, and the bound each stands on is stated here and held.
//!
//! - `book/totals.rs`, the totals of a user's orders: each notional is below 2^133, and a user has at most
//!   512 orders in a book (256 slots, two sides).
//! - `views/account.rs`, `leg.order_notional += resting.notional`: the leg starts at zero, so it is the one
//!   notional, and `buy * step` is a `u64` times a `u64`.
//! - `gaps.rs`, `isolated_balance + credit`: a `u128` and a credit below 2^200.
//! - `position.rs`, `isolated_balance + added`: a `u128` and a `uint112`.
//! - `taker.rs`, the sum of two realized profits: a fill's profit is the position's quote less the funding
//!   it owes (an `int128` difference times an `int128` size over 1e18, below 2^196) and the fees, or a flip's
//!   quote and its reopening, which must fit `int128` for the fill to be returned: a profit that is returned
//!   is below 2^200, and two of them are far from 2^255.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

use alloy::primitives::{I256, U256, aliases::U512, ruint::UintTryFrom};
use proptest::prelude::*;
use risex_state::{
    book::{Book, Order, contribution},
    ids::{RestingOrderId, Side},
    position::{MarginMode, Position},
    sol::LibPerpsMarginMath::isolatedFillCredit,
};

fn edge_u64() -> impl Strategy<Value = u64> {
    prop_oneof![
        1 => Just(u64::MAX), 1 => Just(u64::MAX - 1), 1 => Just(1u64), 1 => Just(0u64),
        6 => any::<u64>(), 3 => (any::<u64>(), 0..64u32).prop_map(|(x, s)| x >> s),
    ]
}

fn edge_i128() -> impl Strategy<Value = i128> {
    prop_oneof![1 => Just(i128::MIN), 1 => Just(i128::MAX), 1 => Just(0i128), 1 => Just(-1i128), 4 => any::<i128>()]
}

fn edge_u32() -> impl Strategy<Value = u32> {
    prop_oneof![1 => Just(u32::MAX), 1 => Just(1u32), 6 => any::<u32>(), 2 => (any::<u32>(), 0..32u32).prop_map(|(x, s)| x >> s)]
}

fn order(tick: u32, reduce_only: bool) -> Order {
    Order {
        size_steps: u32::MAX,
        filled_steps: 0,
        claimed: 0,
        fee_ppm: 0,
        tick,
        seq_id: 1,
        reduce_only,
    }
}

proptest! {
    /// One order's notional, at any step size, price grid, tick and open steps, is below 2^133.
    #[test]
    fn an_orders_notional_is_below_2_pow_133(
        step_size in edge_u64(), step_price in edge_u64(), tick in edge_u32(), open in edge_u32(),
    ) {
        let id = RestingOrderId::new(Side::Sell, 1, 0);
        let c = contribution(step_size, step_price, id, &order(tick, false), open).unwrap();
        prop_assert!(c.notional < U256::from(1u8) << 133, "{}", c.notional);
    }
}

/// A user's largest book: every slot of both sides rested at the largest size, step size, grid and tick, and
/// the sum of the notionals is exact, by the loop and by the running totals.
#[test]
fn the_sum_over_the_most_orders_a_user_can_hold_is_exact() {
    let (step_size, step_price) = (u64::MAX, u64::MAX);
    let mut book = Book::new(step_size, step_price, 0);
    let mut want = U512::ZERO;
    let mut orders = 0usize;
    // Totals are built first, so that every rest below is a maintained one.
    let _ = book.resting_totals(1);
    for side in [Side::Buy, Side::Sell] {
        for slot in 0..=u8::MAX {
            let tick = u32::MAX - u32::from(slot) - if side == Side::Buy { 256 } else { 0 };
            book.rest(
                RestingOrderId::new(side, 1, slot),
                u32::MAX,
                0,
                tick,
                0,
                false,
            )
            .unwrap();
            let price = U512::from(tick) * U512::from(step_price);
            want += (U512::from(u32::MAX) * U512::from(step_size) * price)
                / U512::from(1_000_000_000_000_000_000u64);
            orders += 1;
        }
    }
    assert_eq!(orders, 512);
    let want = U256::uint_try_from(want).unwrap();
    assert!(
        want < U256::from(1u8) << 142,
        "512 orders of less than 2^133 are below 2^142"
    );
    assert_eq!(book.resting_totals_from_scratch(1).unwrap().notional, want);
    assert_eq!(book.resting_totals(1).unwrap().notional, want);
    assert_eq!(
        book.resting_totals(1).unwrap().buy_steps,
        256 * u64::from(u32::MAX)
    );
}

proptest! {
    /// The credit of an isolated maker fill is below 2^200 at any gap, size and claim the reducer can give,
    /// so a `u128` balance and a credit do not wrap.
    #[test]
    fn a_credit_added_to_an_isolated_balance_does_not_wrap(
        before in any::<i128>(), after in any::<i128>(),
        steps in edge_u32(), step_size in edge_u64(), gap in any::<u128>(),
    ) {
        // The claim is steps times the step size, below 2^96; the sizes are `int128`.
        let claim = U256::from(steps) * U256::from(step_size);
        if let Ok(credit) = isolatedFillCredit(before, after, claim, gap, I256::ZERO) {
            prop_assert!(credit < U256::from(1u8) << 200, "{credit}");
            prop_assert!(credit.checked_add(U256::from(u128::MAX)).is_some());
        }
    }

}

/// A fill that is returned has a profit below 2^200 in magnitude, and an isolated balance below 2^112: two
/// profits do not wrap `I256`, and the sum of an isolated balance and what a fill adds does not wrap `U256`.
/// The run must reach a fill that is returned, one that flips, one that opens more of an isolated position.
#[test]
fn a_fill_that_is_returned_has_a_small_profit_and_a_small_isolated_balance() {
    use std::cell::Cell;
    let small = || prop_oneof![1 => edge_i128(), 6 => any::<i64>().prop_map(i128::from)];
    let strategy = (
        small(),
        small(),
        any::<u64>().prop_map(u128::from),
        edge_u64(),
        edge_u64(),
        small(),
        small(),
        any::<(bool, bool, bool)>(),
        0..=100u8,
    );
    let (returned, flipped, grew_isolated) = (Cell::new(0u32), Cell::new(0u32), Cell::new(0u32));
    let mut runner = proptest::test_runner::TestRunner::default();
    runner
        .run(
            &strategy,
            |(size, quote, balance, fill_size, price, fees, funding, flags, leverage)| {
                let (buy, isolated, release) = flags;
                // A fill's quote is its size at some price: a fill at a price the grid does not make is no fill.
                let fill_quote =
                    u128::from(fill_size) * u128::from(price) / 1_000_000_000_000_000_000;
                let mut position = Position {
                    size,
                    quote,
                    last_funding: 0,
                    leverage,
                    margin_mode: if isolated {
                        MarginMode::Isolated
                    } else {
                        MarginMode::Cross
                    },
                    isolated_balance: balance,
                };
                let outcome = position.apply_fill(
                    funding,
                    U256::from(fill_size),
                    U256::from(fill_quote),
                    I256::try_from(fees).unwrap(),
                    if buy { Side::Buy } else { Side::Sell },
                    20,
                    release,
                );
                if let Ok(outcome) = outcome {
                    returned.set(returned.get() + 1);
                    flipped.set(
                        flipped.get()
                            + u32::from(
                                size != 0
                                    && position.size != 0
                                    && (size < 0) != (position.size < 0),
                            ),
                    );
                    grew_isolated.set(
                        grew_isolated.get()
                            + u32::from(
                                isolated
                                    && position.size.unsigned_abs() > size.unsigned_abs()
                                    && position.isolated_balance != balance,
                            ),
                    );
                    prop_assert!(
                        outcome.pnl.unsigned_abs() < U256::from(1u8) << 200,
                        "{}",
                        outcome.pnl
                    );
                    prop_assert!(
                        !isolated
                            || position.isolated_balance < 1u128 << 112
                            || position.isolated_balance == balance
                    );
                }
                Ok(())
            },
        )
        .unwrap();
    println!(
        "returned {}, flipped {}, grew an isolated position {}",
        returned.get(),
        flipped.get(),
        grew_isolated.get()
    );
    assert!(returned.get() > 0, "no fill was returned");
    assert!(flipped.get() > 0, "no returned fill flipped a position");
    assert!(
        grew_isolated.get() > 0,
        "no returned fill grew an isolated position"
    );
}
