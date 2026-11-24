//! The index of a book's orders by owner: always what a scan of the orders gives, through every mutation and
//! through the snapshot.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::B256;
use common::*;
use risex_state::{
    book::Book,
    ids::{RestingOrderId, Side::Sell},
};
use std::collections::BTreeSet;

/// What `user_orders` and `has_orders` say, against a scan of every order.
fn assert_index(book: &Book, users: &[u32]) {
    for &user in users {
        let want: BTreeSet<u64> = book
            .orders()
            .filter(|(id, _)| id.owner() == user)
            .map(|(id, _)| id.0)
            .collect();
        let got: Vec<u64> = book.user_orders(user).map(|(id, _)| id.0).collect();
        assert_eq!(
            got.len(),
            want.len(),
            "user {user} lists an order twice or misses one"
        );
        assert_eq!(
            got.into_iter().collect::<BTreeSet<_>>(),
            want,
            "user {user}"
        );
        assert_eq!(book.has_orders(user), !want.is_empty(), "user {user}");
    }
}

const USERS: [u32; 5] = [1, 2, 3, 4, 99];

#[test]
fn a_seeded_book_is_indexed() {
    assert_index(&abc(), &USERS);
}

#[test]
fn rest_cancel_take_and_finalize_keep_the_index() {
    let mut book = abc();
    let id = |user, slot| RestingOrderId::new(Sell, user, slot);
    book.rest(id(1, 1), 2, 0, TICK, 0, false).unwrap();
    book.rest(id(4, 0), 2, 0, TICK + 1, 0, false).unwrap();
    assert_index(&book, &USERS);
    // A cancel that removes the order.
    book.cancel(id(4, 0)).unwrap();
    assert_index(&book, &USERS);
    // A take that makes A and B's steps claimable, then the walk retires them.
    book.take(TICK, 8, 0).unwrap();
    // Each chunk is preceded by the silent finalization of the heads before it.
    while let Some(chunk) = book.next_chunk().unwrap() {
        book.settle_chunk(chunk).unwrap();
        assert_index(&book, &USERS);
    }
    assert!(book.orders().count() < 5, "the walk retired nothing");
}

#[test]
fn the_index_is_rebuilt_when_the_snapshot_is_read() {
    let mut s = state();
    s.set_book(M, abc());
    let (_, bytes) =
        risex_store::encode(&risex_state::reducer_version(), 1, 1, B256::ZERO, 0, &s).unwrap();
    let (_, decoded) =
        risex_store::decode::<risex_state::state::State>(&bytes, &risex_state::reducer_version())
            .unwrap();
    assert_index(decoded.book(M).unwrap(), &USERS);
    assert!(decoded.book(M).unwrap().has_orders(2));
    assert_eq!(decoded, s);
}

/// The chunks a settlement would dispatch, by running the walk on a copy of the book through its public
/// operations: the definition `projected_fills` shortcuts.
fn walked(book: &Book) -> Vec<(u64, u8, u32, u32, i128, i16)> {
    let mut copy = book.clone();
    let mut chunks = Vec::new();
    while let Some(chunk) = copy.next_chunk().unwrap() {
        copy.settle_chunk(chunk).unwrap();
        chunks.push((
            chunk.maker.0,
            chunk.maker.side() as u8,
            chunk.tick,
            chunk.steps,
            chunk.funding,
            chunk.fee_ppm,
        ));
    }
    chunks
}

fn assert_projection(book: &Book) {
    let projected = book.projected_fills().unwrap();
    let seen: Vec<_> = projected
        .iter()
        .map(|(maker, c)| (maker.0, c.side as u8, c.tick, c.steps, c.funding, c.fee_ppm))
        .collect();
    assert_eq!(seen, walked(book));
    let sequence: Vec<u32> = projected.iter().map(|(_, c)| c.match_seq).collect();
    assert!(sequence.is_sorted());
}

#[test]
fn the_projected_fills_are_the_walk_on_a_copy() {
    let mut book = abc();
    assert_projection(&book);
    // Pending fills on two levels, one with an order retained behind a fully claimed head.
    book.rest(RestingOrderId::new(Sell, 4, 0), 3, 0, TICK + 1, 7, false)
        .unwrap();
    book.rest(RestingOrderId::new(Sell, 5, 0), 3, 0, TICK + 1, 9, false)
        .unwrap();
    book.take(TICK, 6, 11).unwrap();
    book.take(TICK + 1, 4, 12).unwrap();
    book.take(TICK, 3, 13).unwrap();
    assert!(!book.projected_fills().unwrap().is_empty());
    assert_projection(&book);
}
