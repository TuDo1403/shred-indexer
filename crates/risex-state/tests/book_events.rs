//! Rest, take, cancel and reduce-only transitions of the book (Q§2.1 to Q§2.4).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::{
    book::{Book, BookError, Cancelled, Level, MAX_SEQ_ID, Segment},
    ids::RestingOrderId,
};

const D: RestingOrderId = sell_id(4);

/// A, B, C rested in order with no tombstone.
fn rested() -> Book {
    let mut book = Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0);
    for (id, size) in [(A, 5), (B, 3), (C, 4)] {
        book.rest(id, size, 0, TICK, 0, false).unwrap();
    }
    book
}

fn entries(book: &Book) -> Vec<u64> {
    book.level(TICK).unwrap().entries.clone()
}

#[test]
fn rest_appends_with_the_next_seq_id() {
    let mut book = Book::new(1, 1, 0);
    book.rest(A, 5, 2, TICK, -50, true).unwrap();
    book.rest(B, 3, 0, TICK, 0, false).unwrap();
    assert_eq!(entries(&book), vec![A.0, B.0]);
    let a = book.order(A).unwrap();
    assert_eq!(
        (a.seq_id, a.size_steps, a.filled_steps, a.claimed),
        (1, 5, 2, 0)
    );
    assert_eq!((a.fee_ppm, a.tick, a.reduce_only), (-50, TICK, true));
    assert_eq!(book.order(B).unwrap().seq_id, 2);
    assert_eq!(book.open_depth(TICK), 6);
}

#[test]
fn rest_trims_trailing_tombstones_first() {
    let mut book = rested();
    assert_eq!(book.cancel(C), Ok(Cancelled::Removed));
    assert_eq!(entries(&book), vec![A.0, B.0]);
    book.rest(D, 1, 0, TICK, 0, false).unwrap();
    assert_eq!(book.order(D).unwrap().seq_id, 3);

    let mut book = rested();
    book.cancel(B).unwrap();
    assert_eq!(entries(&book), vec![A.0, 0, C.0]);
    book.cancel(C).unwrap();
    assert_eq!(entries(&book), vec![A.0]);
    book.rest(D, 1, 0, TICK, 0, false).unwrap();
    assert_eq!(book.order(D).unwrap().seq_id, 2);

    // A tombstone left at the tail by a finalization is trimmed by the rest itself.
    let level = Level {
        entries: vec![A.0, 0, 0],
        ..Level::default()
    };
    let mut book = book_of(level, &abc_orders()[..1]);
    book.rest(D, 1, 0, TICK, 0, false).unwrap();
    assert_eq!(entries(&book), vec![A.0, D.0]);
}

#[test]
fn rest_rejects_a_held_id_and_a_filled_order() {
    let mut book = rested();
    let before = book.clone();
    assert!(matches!(
        book.rest(A, 5, 0, TICK, 0, false),
        Err(BookError::Inconsistent(_))
    ));
    assert!(matches!(
        book.rest(D, 5, 5, TICK, 0, false),
        Err(BookError::Inconsistent(_))
    ));
    assert_eq!(book, before);
}

#[test]
fn take_moves_the_frontier_and_appends_one_segment() {
    let mut book = abc();
    let orders: Vec<_> = [A, B, C].map(|id| *book.order(id).unwrap()).into();
    assert_eq!(book.take(TICK, 6, 7), Ok(1));
    let level = book.level(TICK).unwrap();
    assert_eq!(level.claimable, 6);
    let first = Segment {
        size_steps: 6,
        match_seq: 1,
        funding: 7,
        taker_fee_ppm: None,
    };
    assert_eq!(level.segments, [first]);
    assert_eq!(
        orders,
        Vec::from([A, B, C].map(|id| *book.order(id).unwrap()))
    );

    assert_eq!(book.take(TICK, 2, 9), Ok(2));
    assert_eq!(book.level(TICK).unwrap().segments.len(), 2);

    book.set_taker_fee(TICK, 2, 300).unwrap();
    let segments = &book.level(TICK).unwrap().segments;
    assert_eq!(
        (segments[0].taker_fee_ppm, segments[1].taker_fee_ppm),
        (None, Some(300))
    );
    assert!(book.set_taker_fee(TICK, 3, 300).is_err());
    assert!(book.set_taker_fee(7, 1, 300).is_err());
}

#[test]
fn take_beyond_open_depth_is_an_error() {
    let mut book = abc();
    book.take(TICK, 6, 0).unwrap();
    let before = book.clone();
    assert_eq!(
        book.take(TICK, 7, 0),
        Err(BookError::TakeExceedsDepth {
            tick: TICK,
            steps: 7,
            depth: 6
        })
    );
    assert_eq!(
        book.take(7, 1, 0),
        Err(BookError::TakeExceedsDepth {
            tick: 7,
            steps: 1,
            depth: 0
        })
    );
    assert_eq!(book, before);
}

#[test]
fn cancel_of_an_untouched_order_removes_it() {
    let mut book = abc();
    assert_eq!(book.cancel(B), Ok(Cancelled::Removed));
    assert_eq!(entries(&book), vec![A.0, 0, 0, C.0]);
    assert_eq!(book.order(B), None);
    book.rest(B, 2, 0, TICK, 0, false).unwrap();
    assert_eq!(book.order(B).unwrap().seq_id, 5);
}

#[test]
fn cancel_of_a_partly_matched_order_retains_the_matched_part() {
    let mut book = abc();
    book.take(TICK, 6, 0).unwrap();
    assert_eq!(book.cancel(B), Ok(Cancelled::Retained));
    let b = book.order(B).unwrap();
    assert_eq!((b.size_steps, b.filled_steps, b.queued()), (3, 2, 1));
    assert_eq!(book.open_steps(B), Some(0));
    assert_eq!(book.pending_steps(B), Some(1));
    assert_eq!(entries(&book), vec![A.0, 0, B.0, C.0]);
    assert_eq!(book.open_depth(TICK), 4);
}

#[test]
fn second_cancel_of_a_retained_order_changes_nothing() {
    let mut book = abc();
    book.take(TICK, 6, 0).unwrap();
    book.cancel(B).unwrap();
    let before = book.clone();
    assert_eq!(book.cancel(B), Ok(Cancelled::Retained));
    assert_eq!(book, before);
}

#[test]
fn cancel_of_an_unknown_id_is_unknown() {
    let mut book = abc();
    let before = book.clone();
    assert_eq!(book.cancel(D), Ok(Cancelled::Unknown));
    assert_eq!(book, before);
}

#[test]
fn cancel_of_the_last_open_order_resets_an_idle_level() {
    let mut book = abc();
    for id in [A, C, B] {
        assert_eq!(book.cancel(id), Ok(Cancelled::Removed));
    }
    assert_eq!(book.level(TICK), None);
}

#[test]
fn cancel_does_not_reset_a_level_with_matched_orders() {
    let mut book = abc();
    book.take(TICK, 5, 0).unwrap();
    book.cancel(B).unwrap();
    book.cancel(C).unwrap();
    let level = book.level(TICK).unwrap();
    assert_eq!(level.entries, vec![A.0]);
    assert_eq!((level.claimable, level.segments.len()), (5, 1));
    // A is fully matched: a cancel finds nothing open and retains it for its chunk.
    assert_eq!(book.cancel(A), Ok(Cancelled::Retained));
}

#[test]
fn cancel_peels_fully_claimed_heads() {
    let mut orders = abc_orders();
    orders[0].1.claimed = 5;
    let mut book = book_of(abc_level(5, 0), &orders);
    assert_eq!(book.cancel(B), Ok(Cancelled::Removed));
    assert_eq!(book.order(A), None);
    let level = book.level(TICK).unwrap();
    assert_eq!(level.entries, vec![0, 0, 0, C.0]);
    assert_eq!((level.claimable, level.settled), (5, 5));
    assert_eq!(book.open_steps(C), Some(4));

    assert_eq!(book.cancel(C), Ok(Cancelled::Removed));
    assert_eq!(book.level(TICK), None);
}

#[test]
fn cancel_of_a_fully_claimed_order_retires_its_steps() {
    let mut orders = abc_orders();
    orders[0].1.claimed = 5;
    let mut book = book_of(abc_level(5, 0), &orders);
    assert_eq!(book.cancel(A), Ok(Cancelled::Removed));
    let level = book.level(TICK).unwrap();
    assert_eq!((level.claimable, level.settled), (5, 5));
    assert_eq!(book.open_depth(TICK), 7);
}

#[test]
fn reduce_only_adjust_shrinks_size_not_filled() {
    let mut book = abc();
    assert_eq!(book.reduce_only_adjust(C, 4, 1), Ok(Cancelled::Retained));
    let c = book.order(C).unwrap();
    assert_eq!((c.size_steps, c.filled_steps), (1, 0));
    assert_eq!(book.reduce_only_adjust(C, 1, 0), Ok(Cancelled::Removed));
    assert_eq!(book.order(C), None);
    assert_eq!(entries(&book), vec![A.0, 0, B.0]);
}

#[test]
fn reduce_only_adjust_checks_the_open_steps() {
    let mut book = abc();
    let before = book.clone();
    assert_eq!(
        book.reduce_only_adjust(C, 3, 1),
        Err(BookError::OpenStepsMismatch {
            id: C,
            mirrored: 4,
            event: 3
        })
    );
    assert!(book.reduce_only_adjust(D, 3, 1).is_err());
    assert!(book.reduce_only_adjust(C, 4, 5).is_err());
    assert_eq!(book, before);
}

#[test]
fn compaction_at_max_seq_id_preserves_fifo_order() {
    let id = |n: usize| sell_id(n as u64 + 10);
    let mut level = Level {
        entries: vec![0; 100],
        ..Level::default()
    };
    let mut orders = Vec::new();
    for n in 100..MAX_SEQ_ID {
        level.entries.push(id(n).0);
        orders.push((id(n), order(1, (n + 1) as u16)));
    }
    let mut book = book_of(level, &orders);

    book.rest(D, 1, 0, TICK, 0, false).unwrap();

    let level = book.level(TICK).unwrap();
    assert_eq!(level.entries.len(), MAX_SEQ_ID - 100 + 1);
    assert_eq!(level.entries[0], id(100).0);
    assert_eq!(level.entries[MAX_SEQ_ID - 101], id(MAX_SEQ_ID - 1).0);
    assert_eq!(book.order(id(100)).unwrap().seq_id, 1);
    assert_eq!(
        usize::from(book.order(id(MAX_SEQ_ID - 1)).unwrap().seq_id),
        MAX_SEQ_ID - 100
    );
    assert_eq!(
        usize::from(book.order(D).unwrap().seq_id),
        MAX_SEQ_ID - 100 + 1
    );
}

#[test]
fn rest_on_a_level_full_of_live_orders_is_an_error() {
    let id = |n: usize| sell_id(n as u64 + 10);
    let level = Level {
        entries: (0..MAX_SEQ_ID).map(|n| id(n).0).collect(),
        ..Level::default()
    };
    let orders: Vec<_> = (0..MAX_SEQ_ID)
        .map(|n| (id(n), order(1, (n + 1) as u16)))
        .collect();
    let mut book = book_of(level, &orders);
    assert!(matches!(
        book.rest(D, 1, 0, TICK, 0, false),
        Err(BookError::Inconsistent(_))
    ));
}
