//! The settlement walk: predicted maker chunks and the silent operations between them (Q§2.6, Q§2.7).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::book::{Book, BookError, Cancelled, Chunk, Level};

/// Settles the chunks in order, each of which must be the predicted one.
fn settle(book: &mut Book, chunks: &[Chunk]) {
    for c in chunks {
        assert_eq!(book.settle_chunk(*c), Ok(*c));
    }
}

#[test]
fn one_segment_over_two_makers_gives_two_chunks_in_fifo_order() {
    let mut book = abc();
    book.take(TICK, 6, 7).unwrap();
    settle(
        &mut book,
        &[resting_chunk(A, 5, 7, true), resting_chunk(B, 1, 7, false)],
    );
    book.settlement_progressed(1, 1).unwrap();

    assert_eq!(book.order(A), None);
    assert_eq!(book.order(B).unwrap().claimed, 1);
    let level = book.level(TICK).unwrap();
    assert_eq!(level.entries, vec![0, 0, B.0, C.0]);
    assert_eq!((level.claimable, level.settled), (6, 5));
    assert_eq!((level.segment_head, level.segment_offset), (1, 0));
    assert!(level.segments.is_empty());
    assert_eq!(book.next_chunk(), Ok(None));
}

#[test]
fn a_maker_spanning_two_segments_gets_one_chunk_per_segment() {
    let mut book = abc();
    book.take(TICK, 6, 7).unwrap();
    book.take(TICK, 4, 9).unwrap();
    settle(
        &mut book,
        &[
            resting_chunk(A, 5, 7, true),
            resting_chunk(B, 1, 7, false),
            resting_chunk(B, 2, 9, true),
            resting_chunk(C, 2, 9, false),
        ],
    );
    book.settlement_progressed(2, 2).unwrap();
    assert_eq!(book.level(TICK).unwrap().entries, vec![0, 0, 0, C.0]);
    assert_eq!(book.pending_steps(C), Some(0));
    assert_eq!(book.open_steps(C), Some(2));
}

#[test]
fn take_inside_a_partly_consumed_order() {
    let mut book = abc();
    book.take(TICK, 2, 0).unwrap();
    settle(&mut book, &[resting_chunk(A, 2, 0, false)]);
    book.settlement_progressed(0, 1).unwrap();
    assert_eq!(book.level(TICK).unwrap().segment_head, 1);

    book.take(TICK, 4, 0).unwrap();
    settle(
        &mut book,
        &[resting_chunk(A, 3, 0, true), resting_chunk(B, 1, 0, false)],
    );
    book.settlement_progressed(1, 1).unwrap();
}

#[test]
fn chunks_follow_match_seq_across_ticks() {
    let mut book = abc();
    let other = sell_id(8);
    book.rest(other, 9, 0, TICK + 1, 25, false).unwrap();
    book.take(TICK, 2, 1).unwrap();
    book.take(TICK + 1, 1, 2).unwrap();
    book.take(TICK, 1, 3).unwrap();

    settle(&mut book, &[resting_chunk(A, 2, 1, false)]);
    let second = Chunk {
        maker: other,
        tick: TICK + 1,
        steps: 1,
        funding: 2,
        fee_ppm: 25,
        fully_claimed: false,
    };
    // The event carries no rate; the mirror's is returned.
    assert_eq!(
        book.settle_chunk(Chunk {
            fee_ppm: 0,
            ..second
        }),
        Ok(second)
    );
    settle(&mut book, &[resting_chunk(A, 1, 3, false)]);
    book.settlement_progressed(0, 3).unwrap();
}

#[test]
fn a_wrong_chunk_is_a_mismatch_and_changes_nothing() {
    let mut book = abc();
    book.take(TICK, 6, 7).unwrap();
    let before = book.clone();
    for wrong in [
        resting_chunk(A, 4, 7, false),
        resting_chunk(B, 5, 7, true),
        resting_chunk(A, 5, 8, true),
        resting_chunk(A, 5, 7, false),
        Chunk {
            tick: TICK + 1,
            ..resting_chunk(A, 5, 7, true)
        },
    ] {
        assert_eq!(
            book.settle_chunk(wrong),
            Err(BookError::ChunkMismatch {
                predicted: Some(resting_chunk(A, 5, 7, true)),
                event: wrong
            })
        );
        assert_eq!(book, before);
    }
}

#[test]
fn a_chunk_with_nothing_pending_is_a_mismatch() {
    let mut book = abc();
    let event = resting_chunk(A, 5, 0, true);
    assert_eq!(
        book.settle_chunk(event),
        Err(BookError::ChunkMismatch {
            predicted: None,
            event
        })
    );
}

#[test]
fn budget_stop_leaves_a_claimed_head_and_a_dispatched_segment() {
    let mut book = abc();
    book.take(TICK, 5, 0).unwrap();
    settle(&mut book, &[resting_chunk(A, 5, 0, true)]);
    book.settlement_progressed(0, 0).unwrap();

    assert_eq!(book.order(A).unwrap().claimed, 5);
    let level = book.level(TICK).unwrap();
    assert_eq!((level.segment_head, level.segment_offset), (0, 5));
    assert_eq!(level.segments.len(), 1);

    // The next call has no chunk: it finalizes the head, then advances.
    book.settlement_progressed(1, 1).unwrap();
    assert_eq!(book.order(A), None);
    let level = book.level(TICK).unwrap();
    assert_eq!((level.segment_head, level.segment_offset), (1, 0));
    assert_eq!((level.settled, level.segments.len()), (5, 0));
}

#[test]
fn progress_that_cannot_be_reached_is_a_mismatch() {
    let mut book = abc();
    book.take(TICK, 6, 0).unwrap();
    settle(&mut book, &[resting_chunk(A, 5, 0, true)]);
    // After A's finalization the next operation is B's chunk, not a second finalization.
    assert_eq!(
        book.settlement_progressed(2, 0),
        Err(BookError::ProgressMismatch {
            finalized: 1,
            completed: 0,
            event_finalized: 2,
            event_completed: 0
        })
    );

    // Fewer than the chunks already required.
    let mut book = abc();
    book.take(TICK, 6, 0).unwrap();
    settle(
        &mut book,
        &[resting_chunk(A, 5, 0, true), resting_chunk(B, 1, 0, false)],
    );
    assert!(matches!(
        book.settlement_progressed(0, 0),
        Err(BookError::ProgressMismatch { finalized: 1, .. })
    ));
}

#[test]
fn progress_of_an_idle_book_is_a_mismatch() {
    let mut book = abc();
    assert_eq!(book.settlement_progressed(0, 0), Ok(()));
    assert!(book.settlement_progressed(0, 1).is_err());
}

#[test]
fn retained_cancelled_order_still_gets_its_chunk_and_then_frees_its_slot() {
    let mut book = abc();
    book.take(TICK, 6, 0).unwrap();
    assert_eq!(book.cancel(B), Ok(Cancelled::Retained));
    settle(
        &mut book,
        &[resting_chunk(A, 5, 0, true), resting_chunk(B, 1, 0, true)],
    );
    book.settlement_progressed(2, 1).unwrap();
    assert_eq!(book.order(B), None);

    book.rest(B, 7, 0, TICK, 0, false).unwrap();
    let b = book.order(B).unwrap();
    assert_eq!((b.size_steps, b.filled_steps, b.claimed), (7, 0, 0));
}

#[test]
fn fully_drained_level_is_reset() {
    let mut book = abc();
    book.take(TICK, 12, 0).unwrap();
    settle(
        &mut book,
        &[
            resting_chunk(A, 5, 0, true),
            resting_chunk(B, 3, 0, true),
            resting_chunk(C, 4, 0, true),
        ],
    );
    book.settlement_progressed(3, 1).unwrap();
    assert_eq!(book.level(TICK), None);
    assert_eq!(book.next_chunk(), Ok(None));
}

#[test]
fn legacy_head_is_reported() {
    let mut orders = abc_orders();
    orders[0].1.size_steps = 0;
    let mut book = Book::new(1, 1, 0);
    assert_eq!(
        book.seed_level(TICK, abc_level(0, 0), &orders),
        Err(BookError::LegacyEntry {
            tick: TICK,
            index: 0
        })
    );
    assert_eq!(book.level(TICK), None::<&Level>);
}
