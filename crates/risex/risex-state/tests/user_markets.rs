//! `State::user_markets`: the candidate markets of a user, a superset of those where it has a position with a
//! size or an order. Built when asked and kept by the writes, so the list kept through a replay holds every
//! market the one built from scratch at the end finds in use.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::{book::Book, ids::Side::Sell, position::Position, state::State};
use risex_testkit::replay_fixture;
use std::collections::BTreeSet;

/// What the list must hold: the markets with a position of a size, or an order, of any user.
fn in_use(state: &State) -> BTreeSet<(u32, u16)> {
    let positions = state
        .positions()
        .filter(|(_, p)| p.size != 0)
        .map(|((market, user), _)| (user, market));
    let orders = state
        .books()
        .flat_map(|(market, book)| book.orders().map(move |(id, _)| (id.owner(), market)));
    positions.chain(orders).collect()
}

#[test]
fn the_list_is_ascending_and_holds_what_is_written_after_it_is_built() {
    let mut s = state();
    assert!(s.user_markets(7).is_empty());
    s.set_position(
        M,
        7,
        Position {
            size: 5,
            ..Position::default()
        },
    );
    s.set_position(
        M + 1,
        7,
        Position {
            size: -5,
            ..Position::default()
        },
    );
    assert_eq!(s.user_markets(7), [M, M + 1]);
    assert!(s.user_markets(9).is_empty());
    // A closed position stays a candidate: the list is a superset, and the caller checks.
    s.set_position(M, 7, Position::default());
    assert_eq!(s.user_markets(7), [M, M + 1]);
}

#[test]
fn a_resting_order_adds_its_market_to_a_built_list() {
    let mut s = state();
    s.set_book(M, Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0));
    assert!(s.user_markets(9).is_empty());
    s.apply(&OM, &place_resting(9, Sell, 2, 100_000)).unwrap();
    assert_eq!(s.user_markets(9), [M]);
    // A clone starts without the list and builds the same one from the book.
    assert_eq!(s.clone().user_markets(9), [M]);
}

#[test]
fn a_list_kept_through_the_replay_holds_what_one_built_at_the_end_finds_in_use() {
    let (mut state, blocks) = replay_fixture(100);
    // Built on the first state, so that every later write has to keep it.
    state.user_markets(0);
    for block in &blocks {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
        }
    }
    let in_use = in_use(&state);
    assert!(!in_use.is_empty());
    for (user, market) in in_use {
        assert!(
            state.user_markets(user).contains(&market),
            "{user} {market}"
        );
    }
}
