//! A book's per-maker view of its pending fills (`Book::projected_chunks`) against the projection it replaces
//! (`Book::projected_chunks_from_scratch`, which walks a copy of the book's pending levels): equal for every
//! maker after every transaction of the replay fixture, and through every way a book changes. The view is
//! derived: it is not in a snapshot and a loaded state rebuilds it.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::B256;
use common::*;
use risex_state::{
    book::{Book, Chunk, Level, Segment},
    state::State,
};
use std::{collections::BTreeSet, path::Path};

/// Every maker of the book, and a user that has no order: the view and the reference agree on each.
fn assert_same(book: &Book, at: &str) {
    let owners: BTreeSet<u32> = book
        .orders()
        .map(|(id, _)| id.owner())
        .chain([u32::MAX])
        .collect();
    for user in owners {
        assert_eq!(
            book.projected_chunks(user),
            book.projected_chunks_from_scratch(user),
            "user {user}, {at}"
        );
    }
}

const fn chunk(
    maker: risex_state::ids::RestingOrderId,
    steps: u32,
    funding: i128,
    done: bool,
) -> Chunk {
    Chunk {
        maker,
        tick: TICK,
        steps,
        funding,
        fee_ppm: 0,
        fully_claimed: done,
    }
}

#[test]
fn a_take_across_levels_updates_every_maker() {
    let mut book = abc();
    let other = sell_id(9);
    book.rest(other, 4, 0, TICK + 1, 25, false).unwrap();
    book.take(TICK, 6, 7).unwrap();
    book.take(TICK + 1, 2, 8).unwrap();
    assert_same(&book, "after two takes");
    for user in [1, 2, 9] {
        assert!(
            !book.projected_chunks(user).unwrap().is_empty(),
            "user {user}"
        );
    }
    assert!(book.projected_chunks(3).unwrap().is_empty());
}

#[test]
fn a_settlement_removes_in_order() {
    let mut book = abc();
    book.take(TICK, 6, 7).unwrap();
    assert_same(&book, "taken");
    assert_eq!(book.projected_chunks(1).unwrap().len(), 1);
    book.settle_chunk(chunk(A, 5, 7, true)).unwrap();
    assert_same(&book, "after the first chunk");
    assert!(book.projected_chunks(1).unwrap().is_empty());
    assert_eq!(book.projected_chunks(2).unwrap().len(), 1);
    book.settle_chunk(chunk(B, 1, 7, false)).unwrap();
    book.settlement_progressed(1, 1).unwrap();
    assert_same(&book, "settled");
    for user in [1, 2, 3] {
        assert!(book.projected_chunks(user).unwrap().is_empty());
    }
}

#[test]
fn a_reseeded_book_rebuilds_the_view() {
    let mut book = Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0);
    assert!(book.projected_chunks(1).unwrap().is_empty());
    let level = Level {
        segments: [Segment {
            size_steps: 6,
            match_seq: 1,
            funding: 3,
            taker_fee_ppm: None,
        }]
        .into(),
        claimable: 6,
        ..abc_level(6, 0)
    };
    book.seed_level(TICK, level, &abc_orders()).unwrap();
    assert_same(&book, "seeded with a pending segment");
    assert_eq!(book.projected_chunks(1).unwrap().len(), 1);
}

#[test]
fn a_book_moved_to_another_state_keeps_its_makers_chunks() {
    let mut book = abc();
    book.take(TICK, 6, 7).unwrap();
    book.projected_chunks(1).unwrap();
    let mut state = common::state();
    state.set_book(7, book);
    let book = state.take_book(7).unwrap();
    assert_same(&book, "taken out");
    let mut other = common::state();
    other.set_book(7, book);
    assert_same(other.book(7).unwrap(), "put into another state");
    assert!(state.book(7).is_none());
}

#[test]
fn a_clone_and_an_equal_book_agree_on_every_maker() {
    let mut book = abc();
    book.take(TICK, 6, 7).unwrap();
    book.projected_chunks(1).unwrap();
    let copy = book.clone();
    // A cloned view starts empty, and equality ignores the view.
    assert_eq!(copy, book);
    assert_eq!(copy.pending_view_builds(), 0);
    assert_same(&copy, "a clone");
}

#[test]
fn an_unrelated_change_keeps_the_view_and_a_change_at_a_pending_level_rebuilds_it() {
    let mut book = abc();
    book.take(TICK, 6, 7).unwrap();
    book.projected_chunks(1).unwrap();
    assert_eq!(book.pending_view_builds(), 1);
    // Other levels: resting, cancelling and finalizing there leave what is pending alone.
    let (other, again) = (sell_id(8), sell_id(9));
    book.rest(other, 3, 0, TICK + 5, 25, false).unwrap();
    book.rest(again, 3, 0, TICK + 6, 25, false).unwrap();
    book.cancel(other).unwrap();
    assert_same(&book, "after changes elsewhere");
    assert_eq!(book.pending_view_builds(), 1, "nothing pending changed");
    // The pending level: a new order, a take, a cancel and a chunk each change what the walk sees.
    let before = book.pending_view_builds();
    book.rest(sell_id(10), 2, 0, TICK, 25, false).unwrap();
    assert_same(&book, "after a rest at the pending level");
    assert!(book.pending_view_builds() > before);
    let before = book.pending_view_builds();
    book.cancel(C).unwrap();
    assert_same(&book, "after a cancel at the pending level");
    assert!(book.pending_view_builds() > before);
    let before = book.pending_view_builds();
    book.settle_chunk(chunk(A, 5, 7, true)).unwrap();
    assert_same(&book, "after a chunk");
    assert!(book.pending_view_builds() > before);
}

/// The fixture: the state before its first block and its blocks.
fn fixture(blocks: u64) -> (State, Vec<risex_source::Block>) {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ));
    let (_, state) = risex_store::read(&dir.join("anchors/26946852.snap")).unwrap();
    let blocks = risex_log::Reader::open(dir)
        .unwrap()
        .blocks(26_946_853, 26_946_852 + blocks)
        .map(|block| block.unwrap().to_block())
        .collect();
    (state, blocks)
}

/// Replays `blocks` blocks of the fixture and, after every transaction, compares every book's view with the
/// reference for every owner of an order and for every maker the walk names. Returns how many comparisons
/// found a maker with pending fills, so that the test can say it proved something.
fn replay(blocks: u64) -> usize {
    let (mut state, all) = fixture(blocks);
    let (mut with_pending, mut txs) = (0, 0);
    for block in &all {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            txs += 1;
            for (market, book) in state.books() {
                let makers: BTreeSet<u32> = book
                    .orders()
                    .map(|(id, _)| id.owner())
                    .chain(
                        book.projected_fills()
                            .unwrap()
                            .iter()
                            .map(|(maker, _)| maker.owner()),
                    )
                    .collect();
                for user in makers {
                    let view = book.projected_chunks(user);
                    assert_eq!(
                        view,
                        book.projected_chunks_from_scratch(user),
                        "market {market}, user {user}, block {}, transaction {txs}",
                        block.number
                    );
                    with_pending += usize::from(view.is_ok_and(|chunks| !chunks.is_empty()));
                }
            }
        }
    }
    println!("{txs} transactions, {with_pending} maker views with pending fills compared");
    with_pending
}

#[test]
fn the_view_equals_the_reference_after_every_transaction_of_the_start_of_the_replay() {
    assert!(
        replay(15) > 0,
        "no pending fill met: the test proves nothing"
    );
}

/// Every transaction of the fixture: `cargo test --release -p risex-state --test pending_view -- --ignored`.
#[test]
#[ignore = "every book's view after every transaction of the fixture"]
fn the_view_equals_the_reference_after_every_transaction() {
    assert!(
        replay(100) > 0,
        "no pending fill met: the test proves nothing"
    );
}

/// A state with pending fills in some book, from the fixture, and the number of such makers.
fn state_with_pending() -> State {
    let (mut state, all) = fixture(100);
    for block in &all {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            if state
                .books()
                .any(|(_, book)| book.projected_fills().is_ok_and(|fills| fills.len() > 2))
            {
                return state;
            }
        }
    }
    panic!("the fixture has no state with pending fills");
}

fn encoded(state: &State) -> Vec<u8> {
    risex_store::encode(4153, 1, B256::ZERO, 1, state)
        .unwrap()
        .1
}

#[test]
fn the_view_is_not_in_a_snapshot() {
    let state = state_with_pending();
    let unbuilt = encoded(&state);
    for (_, book) in state.books() {
        for (id, _) in book.orders() {
            book.projected_chunks(id.owner()).unwrap();
        }
    }
    assert!(
        state
            .books()
            .any(|(_, book)| book.pending_view_builds() > 0)
    );
    assert_eq!(
        encoded(&state),
        unbuilt,
        "the bytes do not depend on the view"
    );
}

#[test]
fn a_loaded_snapshot_rebuilds_the_view() {
    let state = state_with_pending();
    let (_, loaded) = risex_store::decode(&encoded(&state)).unwrap();
    let mut with_pending = 0;
    for (market, book) in state.books() {
        let copy = loaded.book(market).unwrap();
        let makers: BTreeSet<u32> = book.orders().map(|(id, _)| id.owner()).collect();
        for user in makers {
            let live = book.projected_chunks(user);
            assert_eq!(
                copy.projected_chunks(user),
                live,
                "market {market}, user {user}"
            );
            assert_eq!(
                copy.projected_chunks(user),
                copy.projected_chunks_from_scratch(user)
            );
            with_pending += usize::from(live.is_ok_and(|chunks| !chunks.is_empty()));
        }
    }
    assert!(with_pending > 0);
}
