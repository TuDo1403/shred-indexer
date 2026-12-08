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

/// What `user` must have in the list now: the markets of a position of a size, or an order, by looking at the
/// markets one by one.
fn legs_of(state: &State, user: u32) -> Vec<u16> {
    state
        .markets()
        .map(|(market, _)| market)
        .filter(|&market| {
            state.position(market, user).size != 0
                || state.book(market).is_some_and(|book| book.has_orders(user))
        })
        .collect()
}

/// The list is a superset, so it cannot equal the from-scratch reference (a closed position stays in it); what it
/// must do is hold the whole reference, and the list built from scratch must be the reference exactly: the
/// positions stored and the books' owners.
///
/// After every transaction, each user the transaction touched is checked against its legs; a user it did not
/// touch has the same legs as before, which an earlier check covered. After every block, every user.
#[test]
fn a_list_kept_through_the_replay_holds_every_market_in_use_after_every_transaction() {
    let (mut state, blocks) = replay_fixture(100);
    // Built on the first state, so that every later write has to keep it.
    state.user_markets(0);
    state.report_touched(true);
    let mut checked = 0;
    for block in &blocks {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            for user in state.take_touched().users {
                let list = state.user_markets(user);
                for market in legs_of(&state, user) {
                    assert!(
                        list.contains(&market),
                        "{user} {market} after a transaction"
                    );
                    checked += 1;
                }
            }
        }
        for (user, market) in in_use(&state) {
            assert!(
                state.user_markets(user).contains(&market),
                "{user} {market} at the end of block {}",
                block.number
            );
        }
    }
    assert!(checked > 0);
    let scratch = state.clone();
    for (user, market) in in_use(&state) {
        assert!(scratch.user_markets(user).contains(&market));
    }
    let stored = state.positions().map(|((market, user), _)| (user, market));
    let owned = state
        .books()
        .flat_map(|(market, book)| book.orders().map(move |(id, _)| (id.owner(), market)));
    let reference: BTreeSet<(u32, u16)> = stored.chain(owned).collect();
    let built: BTreeSet<(u32, u16)> = reference
        .iter()
        .flat_map(|&(user, _)| scratch.user_markets(user).iter().map(move |&m| (user, m)))
        .collect();
    assert_eq!(built, reference);
}
