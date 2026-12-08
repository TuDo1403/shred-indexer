//! The reducer driving a market's order-book mirror from events (Q§2).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::{
    book::{Book, BookError},
    ids::{
        RestingOrderId,
        Side::{Buy, Sell},
    },
    position::Position,
    reduce::{Applied, Inexact, ReduceError},
    state::State,
};

/// One step of the test market is 0.001 base; at `PX` the price is 1.0, so a step quotes 0.001.
const STEP: i128 = W / 1000;
const PX: u32 = 100_000;
const BOB_SELL: RestingOrderId = sell_id(9);
const ALICE_BUY: RestingOrderId = buy_id(7);

/// The test state with an empty book for its market.
fn booked() -> State {
    let mut s = state();
    s.set_book(M, Book::new(STEP as u64, 10_000_000_000_000, 0));
    s
}

/// Bob rests a sell of 2 steps at `PX` with this maker rate, and Alice takes it.
fn taken(maker_fee: i16) -> State {
    let mut s = booked();
    let rest = place_order(PM, resting_wide(9, Sell), 2, PX, (maker_fee, 0, 0), false);
    assert_eq!(s.apply(&OM, &rest), Ok(Applied::Changed));
    s.apply(&PM, &take(7, Buy, PX, 2 * STEP, 0, 0, 5)).unwrap();
    let placed = place_order(PM, ephemeral_wide(7, Buy), 2, PX, (0, 300, 20), false);
    s.apply(&OM, &placed).unwrap();
    s
}

#[test]
fn resting_place_order_enters_the_book() {
    let mut s = booked();
    let e = place_order(PM, resting_wide(7, Sell), 5, PX, (100, 300, 20), true);
    assert_eq!(s.apply(&OM, &e), Ok(Applied::Changed));
    let o = *s.book(M).unwrap().order(sell_id(7)).unwrap();
    assert_eq!((o.size_steps, o.filled_steps, o.claimed), (5, 0, 0));
    assert_eq!((o.tick, o.fee_ppm, o.reduce_only), (PX, 120, true));
}

#[test]
fn taker_that_rests_its_remainder_records_filled_steps() {
    let mut s = booked();
    s.apply(&OM, &place_resting(9, Sell, 2, PX)).unwrap();
    s.apply(&PM, &take(7, Buy, PX, 2 * STEP, 0, 0, 5)).unwrap();
    let rested = place_order(PM, resting_wide(7, Buy), 5, PX, (100, 300, 20), false);
    assert_eq!(s.apply(&OM, &rested), Ok(Applied::Changed));

    let book = s.book(M).unwrap();
    let o = book.order(ALICE_BUY).unwrap();
    assert_eq!((o.size_steps, o.filled_steps, o.queued()), (5, 2, 3));
    assert_eq!(o.fee_ppm, 120);
    let level = book.level(PX).unwrap();
    assert_eq!(level.segments.len(), 1);
    assert_eq!(level.segments[0].taker_fee_ppm, Some(320));
    assert_eq!(level.segments[0].funding, 5);
    // The taker side settled as the settled-state rules say.
    assert_eq!(s.position(M, 7).size, 2 * STEP);
    s.end_tx().unwrap();
}

#[test]
fn chunk_event_is_checked_then_applied() {
    let mut s = taken(0);
    let e = chunk_claimed(9, Sell, PX, 2 * STEP, 0, 5, true);
    assert_eq!(s.apply(&PM, &e), Ok(Applied::Changed));
    assert_eq!(
        s.position(M, 9),
        Position {
            size: -2 * STEP,
            quote: 2 * STEP,
            last_funding: 5,
            ..Position::default()
        }
    );
    assert_eq!(s.book(M).unwrap().order(BOB_SELL).unwrap().claimed, 2);
}

#[test]
fn mismatching_chunk_is_an_error_and_drops_the_book() {
    let mut s = taken(0);
    let e = chunk_claimed(9, Sell, PX, STEP, 0, 5, false);
    assert!(matches!(
        s.apply(&PM, &e),
        Err(ReduceError::Book {
            market: M,
            source: BookError::ChunkMismatch { .. }
        })
    ));
    assert_eq!(s.book(M), None);
    // Later events of the market fall back to the settled-state rules.
    assert_eq!(s.apply(&PM, &e), Ok(Applied::Changed));
    assert_eq!(s.position(M, 9).size, -STEP);
}

#[test]
fn chunk_fee_is_checked_against_the_orders_rate() {
    // 2 steps at 1.0 quote 0.002; 100 ppm of that is 2e11.
    let fee = 2 * STEP / 10_000;
    let mut s = taken(100);
    let e = chunk_claimed(9, Sell, PX, 2 * STEP, fee, 5, true);
    assert_eq!(s.apply(&PM, &e), Ok(Applied::Changed));

    let mut s = taken(100);
    let e = chunk_claimed(9, Sell, PX, 2 * STEP, fee + 1, 5, true);
    assert_eq!(
        s.apply(&PM, &e),
        Err(ReduceError::ChunkFee {
            market: M,
            maker: BOB_SELL,
            mirrored: i(fee),
            event: i(fee + 1),
        })
    );
    assert_eq!(s.book(M), None);
}

#[test]
fn market_without_a_book_ignores_book_events() {
    let mut s = state();
    for (emitter, e) in [
        (OM, place_resting(9, Sell, 2, PX)),
        (OM, cancel(PM, resting_wide(9, Sell))),
        (OM, reduce_only(PM, 9, Sell, 2, 1)),
        (OM, progressed(PM, 1, 1)),
    ] {
        assert_eq!(s.apply(&emitter, &e), Ok(Applied::Ignored));
    }
    // Nothing is held for the market, and the resting order's gap write is reported, not computed.
    assert!(s.book(M).is_none());
    assert_eq!(s.position(M, 9), Position::default());
    assert_eq!(s.inexact(), [(M, 9, Inexact::RestingGap)]);
    // A chunk no book predicted is applied as before.
    let e = chunk_claimed(9, Sell, PX, 2 * STEP, 7, 5, false);
    assert_eq!(s.apply(&PM, &e), Ok(Applied::Changed));
    assert_eq!(s.position(M, 9).size, -2 * STEP);
}

#[test]
fn book_events_of_another_protocol_or_emitter_are_ignored() {
    let mut s = booked();
    s.apply(&OM, &place_resting(9, Sell, 2, PX)).unwrap();
    let before = s.clone();
    let rest = |protocol| place_order(protocol, resting_wide(7, Sell), 5, PX, (0, 0, 0), false);
    for (emitter, e) in [
        (OM, rest(STRANGER)),
        (STRANGER, rest(PM)),
        (OM, cancel(STRANGER, resting_wide(9, Sell))),
        (STRANGER, cancel(PM, resting_wide(9, Sell))),
        (OM, reduce_only(STRANGER, 9, Sell, 2, 1)),
        (STRANGER, reduce_only(PM, 9, Sell, 2, 1)),
        (OM, progressed(STRANGER, 0, 1)),
        (STRANGER, progressed(PM, 0, 1)),
    ] {
        assert_eq!(s.apply(&emitter, &e), Ok(Applied::Ignored));
        assert_eq!(s, before);
    }
}

#[test]
fn settlement_progressed_reconciles() {
    let mut s = taken(0);
    s.apply(&PM, &chunk_claimed(9, Sell, PX, 2 * STEP, 0, 5, true))
        .unwrap();
    assert_eq!(s.apply(&OM, &progressed(PM, 1, 1)), Ok(Applied::Changed));
    let book = s.book(M).unwrap();
    assert_eq!(book.order(BOB_SELL), None);
    assert_eq!(book.level(PX), None);

    let unreachable = s.apply(&OM, &progressed(PM, 1, 0));
    assert!(matches!(
        unreachable,
        Err(ReduceError::Book {
            market: M,
            source: BookError::ProgressMismatch { .. }
        })
    ));
    assert_eq!(s.book(M), None);
}

#[test]
fn cancel_and_reduce_only_events_reach_the_book() {
    let mut s = booked();
    s.apply(&OM, &place_resting(9, Sell, 4, PX)).unwrap();
    assert_eq!(
        s.apply(&OM, &reduce_only(PM, 9, Sell, 4, 1)),
        Ok(Applied::Changed)
    );
    assert_eq!(s.book(M).unwrap().order(BOB_SELL).unwrap().size_steps, 1);
    // An ephemeral id names nothing on the book.
    assert_eq!(
        s.apply(&OM, &cancel(PM, ephemeral_wide(9, Sell))),
        Ok(Applied::Ignored)
    );
    assert_eq!(
        s.apply(&OM, &cancel(PM, resting_wide(9, Sell))),
        Ok(Applied::Changed)
    );
    assert_eq!(s.book(M).unwrap().order(BOB_SELL), None);

    let wrong = s.apply(&OM, &reduce_only(PM, 9, Sell, 4, 1));
    assert!(matches!(wrong, Err(ReduceError::Book { market: M, .. })));
    assert_eq!(s.book(M), None);
}

#[test]
fn cancel_after_a_reduce_only_removal_is_expected() {
    // The reduce-only site removes the order at its adjustment and then emits a cancel for it (Q§2.3).
    let mut s = booked();
    s.apply(&OM, &place_resting(9, Sell, 4, PX)).unwrap();
    assert_eq!(
        s.apply(&OM, &reduce_only(PM, 9, Sell, 4, 0)),
        Ok(Applied::Changed)
    );
    assert_eq!(s.book(M).unwrap().order(BOB_SELL), None);
    assert_eq!(
        s.apply(&OM, &cancel(PM, resting_wide(9, Sell))),
        Ok(Applied::Ignored)
    );
    assert!(s.book(M).is_some());
    s.end_tx().unwrap();
}

#[test]
fn cancel_of_an_order_the_mirror_does_not_hold_is_a_book_error() {
    // The contract only cancels an order that exists: the mirror lost one.
    let mut s = booked();
    assert_eq!(
        s.apply(&OM, &cancel(PM, resting_wide(9, Sell))),
        Err(ReduceError::Book {
            market: M,
            source: BookError::UnknownCancel { id: BOB_SELL }
        })
    );
    assert_eq!(s.book(M), None);

    // The allowance of a reduce-only removal is used once, and does not outlive its transaction.
    let mut s = booked();
    s.apply(&OM, &place_resting(9, Sell, 4, PX)).unwrap();
    s.apply(&OM, &reduce_only(PM, 9, Sell, 4, 0)).unwrap();
    s.end_tx().unwrap();
    assert!(s.apply(&OM, &cancel(PM, resting_wide(9, Sell))).is_err());
}

#[test]
fn take_that_is_not_whole_steps_is_a_book_error() {
    let mut s = booked();
    s.apply(&OM, &place_resting(9, Sell, 2, PX)).unwrap();
    let e = take(7, Buy, PX, STEP + 1, 0, 0, 0);
    assert_eq!(
        s.apply(&PM, &e),
        Err(ReduceError::Book {
            market: M,
            source: BookError::Inconsistent("fill size is not a whole number of steps")
        })
    );
    assert_eq!(s.book(M), None);
}

#[test]
fn a_book_can_be_taken_back_out_of_the_state() {
    let mut s = taken(0);
    let book = s.take_book(M).unwrap();
    assert_eq!(book.order(BOB_SELL).unwrap().size_steps, 2);
    assert_eq!(s.book(M), None);
    assert_eq!(s.take_book(M), None);
}

#[test]
fn sliced_placements_are_listed_until_the_transaction_ends() {
    let mut s = taken(0);
    assert_eq!(s.sliced_placements(), []);
    // Bob is short 2 steps after his chunk; he buys them back from a new maker, exactly to zero.
    s.apply(&PM, &chunk_claimed(9, Sell, PX, 2 * STEP, 0, 5, true))
        .unwrap();
    s.apply(&OM, &place_resting(7, Sell, 2, PX)).unwrap();
    s.apply(&PM, &take(9, Buy, PX, 2 * STEP, 0, 0, 5)).unwrap();
    let placed = place_order(PM, ephemeral_wide(9, Buy), 2, PX, (0, 0, 0), false);
    s.apply(&OM, &placed).unwrap();
    assert_eq!(s.sliced_placements(), [(M, 9)]);
    s.end_tx().unwrap();
    assert_eq!(s.sliced_placements(), []);
}
