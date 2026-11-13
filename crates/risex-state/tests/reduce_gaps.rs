//! Resting gaps through the reducer: written at each resting `PlaceOrder` from the mark and the book
//! (M§4.5), reported when an input is missing.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::U256;
use common::*;
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_state::{
    book::Book,
    gaps::Gaps,
    ids::{
        RestingOrderId,
        Side::{Buy, Sell},
    },
    reduce::{Applied, Inexact},
    state::State,
};

const E18: u128 = 1_000_000_000_000_000_000;
const STEP: u64 = 1_000_000_000_000_000;
const STEP_PRICE: u64 = 10_000_000_000_000;
/// Ticks per whole unit of price.
const UNIT: u32 = 100_000;

const fn gaps(bid: u128, ask: u128) -> Gaps {
    Gaps {
        bid: bid * E18,
        ask: ask * E18,
    }
}

/// The test market with an empty book and no oracle.
fn booked() -> State {
    let mut s = state();
    s.set_book(M, Book::new(STEP, STEP_PRICE, 0));
    s
}

/// [`booked`] with a mark of exactly 100 at block time 1000, and every account's gaps known to be zero.
fn seeded() -> State {
    let mut s = booked();
    seed_oracle(&mut s);
    s.apply(&ORACLE, &feeds_configured(M, MARK_FEED, INDEX_FEED))
        .unwrap();
    for feed in [INDEX_FEED, MARK_FEED] {
        s.apply(&STORK, &value_update(feed, 850 * NS, 100 * W))
            .unwrap();
    }
    s.begin_block(1000);
    assert_eq!(s.prices(M).unwrap().mark, U256::from(100 * E18));
    s.set_gaps_complete(M);
    s
}

#[test]
fn resting_order_writes_the_gap() {
    let mut s = seeded();
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.gaps(M, 7), Some(gaps(3, 0)));
    assert_eq!(s.inexact(), []);
}

#[test]
fn resting_buy_with_no_resting_sell_clears_the_ask_gap() {
    let mut s = seeded();
    s.seed_gaps(M, 7, gaps(0, 7));
    s.apply(&OM, &place_resting(7, Buy, 2, 99 * UNIT)).unwrap();
    assert_eq!(s.gaps(M, 7), Some(gaps(0, 0)));
}

#[test]
fn fully_filled_order_writes_nothing() {
    let mut s = seeded();
    s.seed_gaps(M, 7, gaps(5, 7));
    s.apply(&OM, &place_resting(9, Sell, 2, 103 * UNIT))
        .unwrap();
    let size = 2 * i128::from(STEP);
    s.apply(&PM, &take(7, Buy, 103 * UNIT, size, 0, 0, 0))
        .unwrap();
    let filled = place_order(PM, ephemeral_wide(7, Buy), 2, 103 * UNIT, (0, 0, 0), false);
    s.apply(&OM, &filled).unwrap();
    assert_eq!(s.gaps(M, 7), Some(gaps(5, 7)));
    assert_eq!(s.inexact(), []);
}

#[test]
fn unseeded_oracle_marks_the_gap_inexact() {
    let mut s = booked();
    s.set_gaps_complete(M);
    assert_eq!(s.gaps(M, 7), Some(Gaps::default()));
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.inexact(), [(M, 7, Inexact::RestingGap)]);
    assert_eq!(s.gaps(M, 7), None);
    assert_eq!(s.gaps(M, 9), Some(Gaps::default()));
}

#[test]
fn unseeded_gaps_mark_the_gap_inexact() {
    let mut s = booked();
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.inexact(), [(M, 7, Inexact::RestingGap)]);
}

#[test]
fn market_without_a_book_marks_the_gap_inexact() {
    let mut s = seeded();
    s.take_book(M);
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.inexact(), [(M, 7, Inexact::RestingGap)]);
    assert_eq!(s.gaps(M, 7), None);
}

/// Alice has one resting sell and an ask gap; in one transaction that sell is cancelled and she rests a buy.
fn cancel_then_buy(ask_gap: u128, same_tx: bool) -> State {
    let mut s = seeded();
    s.apply(&OM, &place_resting(7, Sell, 2, 105 * UNIT))
        .unwrap();
    s.end_tx().unwrap();
    s.seed_gaps(M, 7, gaps(0, ask_gap));
    s.apply(&OM, &cancel(PM, resting_wide(7, Sell))).unwrap();
    if !same_tx {
        s.end_tx().unwrap();
    }
    s.apply(&OM, &place_resting(7, Buy, 2, 101 * UNIT)).unwrap();
    s
}

#[test]
fn own_cancel_that_empties_a_side_with_a_gap_is_inexact() {
    let s = cancel_then_buy(7, true);
    assert_eq!(s.inexact(), [(M, 7, Inexact::RestingGap)]);
    assert_eq!(s.gaps(M, 7), None);
}

#[test]
fn own_cancel_with_a_zero_gap_is_exact() {
    let s = cancel_then_buy(0, true);
    assert_eq!(s.inexact(), []);
    assert_eq!(s.gaps(M, 7), Some(gaps(1, 0)));
}

#[test]
fn cancel_in_an_earlier_transaction_rebases_the_side() {
    let s = cancel_then_buy(7, false);
    assert_eq!(s.inexact(), []);
    assert_eq!(s.gaps(M, 7), Some(gaps(1, 0)));
}

// `_liveGaps` (LibPerpsMargin.sol:609) reads the stored gaps only when a side has resting size: an
// account with none stages from zero, whatever the slot holds.

#[test]
fn unknown_gaps_recover_when_both_sides_are_empty() {
    let mut s = seeded();
    s.gap_book_mut().set_unknown(M, 7);
    assert_eq!(s.gaps(M, 7), None);
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.gaps(M, 7), Some(gaps(3, 0)));
    assert_eq!(s.inexact(), []);
}

#[test]
fn unknown_gaps_stay_unknown_with_resting_size() {
    let mut s = seeded();
    s.apply(&OM, &place_resting(7, Sell, 2, 105 * UNIT))
        .unwrap();
    s.end_tx().unwrap();
    s.gap_book_mut().set_unknown(M, 7);
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.gaps(M, 7), None);
    assert_eq!(s.inexact(), [(M, 7, Inexact::RestingGap)]);
}

#[test]
fn unknown_gaps_stay_unknown_after_an_own_cancel_in_the_transaction() {
    let mut s = seeded();
    s.apply(&OM, &place_resting(7, Sell, 2, 105 * UNIT))
        .unwrap();
    s.end_tx().unwrap();
    s.gap_book_mut().set_unknown(M, 7);
    // Both sides are empty at the placement, but whether it was admitted before the cancel is in no log.
    s.apply(&OM, &cancel(PM, resting_wide(7, Sell))).unwrap();
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.gaps(M, 7), None);
    assert_eq!(s.inexact(), [(M, 7, Inexact::RestingGap)]);
}

#[test]
fn backfill_assigns_and_clears_unknown() {
    let mut s = booked();
    s.set_gaps_complete(M);
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.gaps(M, 7), None);
    let mut backfill = E::RestingGapsBackfilled {
        account: ALICE,
        marketId: M,
        ..Default::default()
    };
    (backfill.gaps.bid, backfill.gaps.ask) = (1, 2);
    let backfill = Event::Risex(Ev::RestingGapsBackfilled(backfill));
    assert_eq!(s.apply(&STRANGER, &backfill), Ok(Applied::Ignored));
    assert_eq!(s.gaps(M, 7), None);
    assert_eq!(s.apply(&PM, &backfill), Ok(Applied::Changed));
    assert_eq!(s.gaps(M, 7), Some(Gaps { bid: 1, ask: 2 }));
}

#[test]
fn resting_steps_counts_reduce_only_and_ignores_other_users() {
    let mut book = Book::new(STEP, STEP_PRICE, 0);
    book.rest(RestingOrderId::new(Sell, 7, 0), 3, 0, 100, 0, false)
        .unwrap();
    book.rest(RestingOrderId::new(Sell, 7, 127), 2, 0, 101, 0, true)
        .unwrap();
    book.rest(RestingOrderId::new(Sell, 9, 0), 4, 0, 100, 0, false)
        .unwrap();
    assert_eq!(book.resting_steps(7, Sell), 5);
    assert_eq!(book.resting_steps(7, Buy), 0);
    // Steps taken from the level are no longer open: the level's first order is Alice's.
    book.take(100, 1, 0).unwrap();
    assert_eq!(book.resting_steps(7, Sell), 4);
    assert_eq!(RestingOrderId::new(Sell, 7, 127).slot(), 127);
    assert_eq!(RestingOrderId::new(Sell, 7, 127).owner(), 7);
}

#[test]
fn has_resting_is_resting_steps_not_zero() {
    let mut book = Book::new(STEP, STEP_PRICE, 0);
    book.rest(RestingOrderId::new(Sell, 7, 0), 3, 0, 100, 0, false)
        .unwrap();
    book.rest(RestingOrderId::new(Sell, 7, 127), 2, 0, 101, 0, true)
        .unwrap();
    book.rest(RestingOrderId::new(Sell, 9, 0), 4, 0, 100, 0, false)
        .unwrap();
    for (user, side) in [(7, Sell), (7, Buy), (8, Sell), (9, Sell), (9, Buy)] {
        assert_eq!(
            book.has_resting(user, side),
            book.resting_steps(user, side) != 0
        );
    }
    // The user's first slot is taken in full, a later one is still open: found past the empty one.
    book.take(100, 3, 0).unwrap();
    assert_eq!(book.resting_steps(7, Sell), 2);
    assert!(book.has_resting(7, Sell));
    // Everything the user has is taken.
    book.take(100, 4, 0).unwrap();
    book.take(101, 2, 0).unwrap();
    assert_eq!(book.resting_steps(7, Sell), 0);
    assert!(!book.has_resting(7, Sell));
    assert!(!book.has_resting(9, Sell));
}

#[test]
fn binding_to_a_feed_known_only_from_stork_is_inexact() {
    // Feed X was never seeded: its age limit, halt and fallback-only flags are unknown, so a mark computed
    // from its Stork value alone would be a guess.
    let x = alloy::primitives::B256::repeat_byte(9);
    let mut s = seeded();
    s.apply(&STORK, &value_update(x, 850 * NS, 100 * W))
        .unwrap();
    s.apply(&ORACLE, &feeds_configured(M, x, INDEX_FEED))
        .unwrap();
    assert_eq!(s.prices(M), None);
    s.apply(&OM, &place_resting(7, Buy, 2, 103 * UNIT)).unwrap();
    assert_eq!(s.inexact(), [(M, 7, Inexact::RestingGap)]);
    assert_eq!(s.gaps(M, 7), None);
}
