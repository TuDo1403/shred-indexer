//! A taker level that takes the position through zero, settled in slices around one maker (R§2.1, Q§3).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::U256;
use common::*;
use risex_state::{
    book::{Book, BookError, Level},
    ids::Side::{self, Buy, Sell},
    position::Position,
    reduce::{Applied, Inexact, ReduceError},
    state::State,
    taker::{TakenLevel, settle_placement, trigger_step},
};

/// One step of the test market; at `PX` the price is 1.0, so a step quotes one step.
const STEP: i128 = W / 1000;
const PX: u32 = 100_000;
/// 0.1%: a step's fee is 1e12.
const RATE: i16 = 1000;
const STEP_FEE: i128 = STEP / 1000;

fn short(steps: i128) -> Position {
    Position {
        size: -steps * STEP,
        quote: steps * STEP,
        ..Position::default()
    }
}

/// A Buy taker's level of 5 steps at 1.0 with this many steps in each run.
fn level(runs: Option<[i128; 3]>) -> TakenLevel {
    TakenLevel {
        price: u(W),
        size: u(5 * STEP),
        quote: u(5 * STEP),
        fees: i(5 * STEP_FEE),
        runs: runs.map(|r| r.map(|steps| u(steps * STEP))),
        maker_side: Sell,
    }
}

#[test]
fn boundary_inside_one_maker() {
    let mut book = abc();
    book.take(TICK, 12, 0).unwrap();
    assert_eq!(book.fill_boundary(TICK, 7), Ok((5, 3, 4, Sell)));
    assert_eq!(book.fill_boundary(TICK, 1), Ok((0, 5, 7, Sell)));
    assert_eq!(book.fill_boundary(TICK, 12), Ok((8, 4, 0, Sell)));
}

#[test]
fn boundary_maker_already_partly_consumed() {
    let mut book = abc();
    book.take(TICK, 2, 0).unwrap();
    book.take(TICK, 6, 0).unwrap();
    assert_eq!(book.fill_boundary(TICK, 1), Ok((0, 3, 3, Sell)));
}

#[test]
fn boundary_takes_the_side_from_the_maker_on_a_mixed_level() {
    // A's sell is fully matched and unsettled; a buy rests behind it at the same tick.
    let behind = buy_id(8);
    let level = Level {
        entries: vec![A.0, behind.0],
        claimable: 5,
        ..Level::default()
    };
    let mut book = book_of(level, &[(A, order(5, 1)), (behind, order(4, 2))]);
    book.take(TICK, 3, 0).unwrap();
    assert_eq!(book.fill_boundary(TICK, 1), Ok((0, 3, 0, Buy)));
}

#[test]
fn boundary_outside_the_tail_segment_is_an_error() {
    let mut book = abc();
    assert!(matches!(
        book.fill_boundary(TICK, 1),
        Err(BookError::Inconsistent(_))
    ));
    book.take(TICK, 6, 0).unwrap();
    for trigger in [0, 7] {
        assert!(matches!(
            book.fill_boundary(TICK, trigger),
            Err(BookError::Inconsistent(_))
        ));
    }
}

#[test]
fn trigger_step_values() {
    let step = STEP as u64;
    let s = |tenths: i128| tenths * STEP / 10;
    let trigger = |stored: i128, pending: i128, side: Side| {
        trigger_step(s(stored), u(s(pending)), u(5 * STEP), side, step)
    };
    // A short that is not a whole number of steps: the closing step is rounded up.
    assert_eq!(trigger(-25, 0, Buy), Some(3));
    // A long: the step after the last closing one.
    assert_eq!(trigger(20, 0, Sell), Some(3));
    // Stored long 1 step with 1 step already pending on a Sell: effectively flat with a fill pending.
    assert_eq!(trigger(10, 10, Sell), Some(1));
    // A long sold exactly to zero is not a flip; a short bought exactly to zero is.
    assert_eq!(trigger(50, 0, Sell), None);
    assert_eq!(trigger(-50, 0, Buy), Some(5));
    // Flat with nothing pending, and levels that only add or only reduce.
    assert_eq!(trigger(0, 0, Buy), None);
    assert_eq!(trigger(20, 0, Buy), None);
    assert_eq!(trigger(-70, 0, Buy), None);
    assert_eq!(trigger(-70, 10, Buy), None);
    assert_eq!(trigger(-70, 30, Buy), Some(4));
}

#[test]
fn crossing_level_is_settled_in_slices() {
    let mut position = short(2);
    let levels = [level(Some([1, 3, 1]))];
    let pnl = settle_placement(&mut position, &levels, 0, Buy, i32::from(RATE), 20, false).unwrap();

    // Slice 1 (1 step) reduces and is accumulated. Slice 2 (3 steps) flips: the accumulated step is applied,
    // then the slice closes 1 step and re-opens 2 at 1.0, realizing the fees of the 4 steps so far. Slice 3
    // (1 step) increases and is applied at the flush, its fee staying in the quote.
    assert_eq!(pnl, i(-4 * STEP_FEE));
    assert_eq!(
        position,
        Position {
            size: 3 * STEP,
            quote: -3 * STEP - STEP_FEE,
            ..Position::default()
        }
    );
}

#[test]
fn crossing_differs_from_the_aggregate_fill() {
    let mut sliced = short(2);
    let mut aggregate = short(2);
    let rate = i32::from(RATE);
    let sliced_pnl = settle_placement(
        &mut sliced,
        &[level(Some([1, 3, 1]))],
        0,
        Buy,
        rate,
        20,
        false,
    );
    let aggregate_pnl = settle_placement(&mut aggregate, &[level(None)], 0, Buy, rate, 20, false);
    assert_eq!(aggregate_pnl, Ok(i(-5 * STEP_FEE)));
    assert_eq!(aggregate.quote, -3 * STEP);
    assert_ne!(sliced, aggregate);
    assert_ne!(sliced_pnl, aggregate_pnl);
}

#[test]
fn levels_before_and_after_a_flip_are_accumulated_around_it() {
    // Two levels: the first only reduces, the second flips at its second step.
    let first = TakenLevel {
        size: u(STEP),
        quote: u(STEP),
        fees: i(STEP_FEE),
        ..level(None)
    };
    let second = TakenLevel {
        size: u(4 * STEP),
        quote: u(4 * STEP),
        fees: i(4 * STEP_FEE),
        runs: Some([U256::ZERO, u(3 * STEP), u(STEP)]),
        ..level(None)
    };
    let mut position = short(2);
    let pnl = settle_placement(
        &mut position,
        &[first, second],
        0,
        Buy,
        i32::from(RATE),
        20,
        false,
    );
    // The same slices as the one-level case, so the same result.
    assert_eq!(pnl, Ok(i(-4 * STEP_FEE)));
    assert_eq!(position.quote, -3 * STEP - STEP_FEE);
}

/// A booked market where users 1, 2, 3 rest sells of 1, 3 and 1 steps at `PX`.
fn booked() -> State {
    let mut s = state();
    let mut book = Book::new(STEP as u64, 10_000_000_000_000, 0);
    for (id, size) in [(A, 1), (B, 3), (C, 1)] {
        book.rest(id, size, 0, PX, 0, false).unwrap();
    }
    s.set_book(M, book);
    s
}

/// Alice buys `steps` at `PX`, paying `fee` on the level.
fn buy(s: &mut State, steps: i128, fee: i128) -> Result<Applied, ReduceError> {
    s.apply(&PM, &take(7, Buy, PX, steps * STEP, fee, 0, 0))?;
    let placed = place_order(
        PM,
        ephemeral_wide(7, Buy),
        steps as u32,
        PX,
        (0, RATE, 0),
        false,
    );
    s.apply(&OM, &placed)
}

#[test]
fn reducer_settles_a_crossing_placement_exactly() {
    let mut s = booked();
    seed(&mut s, 7, short(2));
    assert_eq!(buy(&mut s, 5, 5 * STEP_FEE), Ok(Applied::Changed));

    assert_eq!(s.position(M, 7).size, 3 * STEP);
    assert_eq!(s.position(M, 7).quote, -3 * STEP - STEP_FEE);
    assert_eq!(s.balance(USDC, 7), i(-4 * STEP_FEE));
    assert_eq!(s.market(M).unwrap().open_interest, 3 * STEP as u128);
    assert_eq!(s.inexact(), []);
    s.end_tx().unwrap();
}

#[test]
fn exactly_flat_placement_equals_the_plan_3_shortcut() {
    let mut with_book = booked();
    let mut without = state();
    for s in [&mut with_book, &mut without] {
        seed(s, 7, short(2));
        assert_eq!(buy(s, 2, 2 * STEP_FEE), Ok(Applied::Changed));
    }
    assert_eq!(with_book.position(M, 7), without.position(M, 7));
    assert_eq!(with_book.position(M, 7).size, 0);
    assert_eq!(with_book.balance(USDC, 7), without.balance(USDC, 7));
    assert_eq!(with_book.market(M), without.market(M));
}

#[test]
fn slice_fees_that_do_not_sum_to_the_event_fee_are_an_error() {
    let mut s = booked();
    seed(&mut s, 7, short(2));
    assert_eq!(
        buy(&mut s, 5, 5 * STEP_FEE + 1),
        Err(ReduceError::SliceFee {
            market: M,
            user: 7,
            mirrored: i(5 * STEP_FEE),
            event: i(5 * STEP_FEE + 1),
        })
    );
}

#[test]
fn liquidation_with_a_flipping_level_is_marked() {
    let mut s = booked();
    seed(&mut s, 7, short(2));
    buy(&mut s, 5, 5 * STEP_FEE).unwrap();
    assert_eq!(s.apply(&PM, &liquidate(7, Buy)), Ok(Applied::Changed));
    assert_eq!(s.inexact(), [(M, 7, Inexact::TakerFlip)]);
}

#[test]
fn market_without_a_book_keeps_the_plan_3_rule() {
    let mut s = state();
    seed(&mut s, 7, short(2));
    assert_eq!(buy(&mut s, 5, 5 * STEP_FEE), Ok(Applied::Changed));
    assert_eq!(s.position(M, 7), short(2));
    assert_eq!(s.inexact(), [(M, 7, Inexact::TakerFlip)]);
}
