//! The level model and its derived quantities (Q§1.9).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::book::{BookError, Level};

fn derived(
    book: &risex_state::book::Book,
    id: risex_state::ids::RestingOrderId,
) -> (u32, u32, u32) {
    (
        book.claimable_steps(id).unwrap(),
        book.open_steps(id).unwrap(),
        book.pending_steps(id).unwrap(),
    )
}

#[test]
fn untouched_level_has_everything_open() {
    let book = abc();
    assert_eq!(derived(&book, A), (0, 5, 0));
    assert_eq!(derived(&book, B), (0, 3, 0));
    assert_eq!(derived(&book, C), (0, 4, 0));
    assert_eq!(book.open_depth(TICK), 12);
    assert_eq!(book.live_frontier(TICK), 0);
}

#[test]
fn frontier_splits_the_fifo() {
    let book = book_of(abc_level(6, 0), &abc_orders());
    assert_eq!(derived(&book, A), (5, 0, 5));
    assert_eq!(derived(&book, B), (1, 2, 1));
    assert_eq!(derived(&book, C), (0, 4, 0));
    assert_eq!(book.open_depth(TICK), 6);
}

#[test]
fn settled_steps_move_the_frontier_back() {
    let level = Level {
        entries: vec![0, 0, B.0, C.0],
        claimable: 9,
        settled: 5,
        ..Level::default()
    };
    let book = book_of(level, &abc_orders()[1..]);
    assert_eq!(book.live_frontier(TICK), 4);
    assert_eq!(book.claimable_steps(B), Some(3));
    assert_eq!(book.claimable_steps(C), Some(1));
}

#[test]
fn pending_subtracts_claimed() {
    let mut orders = abc_orders();
    orders[0].1.claimed = 2;
    orders[1].1.claimed = 1;
    let book = book_of(abc_level(6, 0), &orders);
    assert_eq!(book.pending_steps(A), Some(3));
    assert_eq!(book.pending_steps(B), Some(0));
}

#[test]
fn frontier_saturates() {
    let book = book_of(abc_level(2, 7), &abc_orders());
    assert_eq!(book.live_frontier(TICK), 0);
    assert_eq!(derived(&book, A), (0, 5, 0));
    assert_eq!(book.open_depth(TICK), 12);
}

#[test]
fn unknown_order_is_none() {
    let book = abc();
    assert_eq!(book.order(sell_id(9)), None);
    assert_eq!(book.claimable_steps(sell_id(9)), None);
    assert_eq!(book.open_steps(sell_id(9)), None);
    assert_eq!(book.pending_steps(sell_id(9)), None);
    assert_eq!(book.level(7), None);
    assert_eq!(book.open_depth(7), 0);
}

#[test]
fn seed_rejects_an_entry_without_its_order() {
    let mut book = risex_state::book::Book::new(1, 1, 0);
    let seeded = book.seed_level(TICK, abc_level(0, 0), &abc_orders()[..2]);
    assert!(matches!(seeded, Err(BookError::Inconsistent(_))));
}

#[test]
fn seed_rejects_a_wrong_seq_id() {
    let mut orders = abc_orders();
    orders[1].1.seq_id = 2;
    let mut book = risex_state::book::Book::new(1, 1, 0);
    let seeded = book.seed_level(TICK, abc_level(0, 0), &orders);
    assert!(matches!(seeded, Err(BookError::Inconsistent(_))));
}

#[test]
fn seed_rejects_an_offset_past_the_head_segment() {
    let segment = risex_state::book::Segment {
        size_steps: 4,
        match_seq: 1,
        funding: 0,
        taker_fee_ppm: None,
    };
    let level = |offset: u32, segments: &[risex_state::book::Segment]| Level {
        segment_offset: offset,
        segments: segments.iter().copied().collect(),
        ..abc_level(4, 0)
    };
    let seed =
        |level: Level| risex_state::book::Book::new(1, 1, 1).seed_level(TICK, level, &abc_orders());
    assert_eq!(seed(level(4, &[segment])), Ok(()));
    assert!(matches!(
        seed(level(5, &[segment])),
        Err(BookError::Inconsistent(_))
    ));
    // No pending segment: nothing can be partly dispatched.
    assert!(matches!(
        seed(level(1, &[])),
        Err(BookError::Inconsistent(_))
    ));
}

#[test]
fn seed_rejects_claimed_above_queued() {
    let mut orders = abc_orders();
    orders[0].1.claimed = 5;
    let mut book = risex_state::book::Book::new(1, 1, 0);
    assert_eq!(book.seed_level(TICK, abc_level(5, 0), &orders), Ok(()));
    orders[0].1.claimed = 6;
    let mut book = risex_state::book::Book::new(1, 1, 0);
    let seeded = book.seed_level(TICK, abc_level(5, 0), &orders);
    assert!(matches!(seeded, Err(BookError::Inconsistent(_))));
}
