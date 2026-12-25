//! Risk records and the verdicts they give against a market table: equal to the account views of the full
//! pass.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::Address;
use common::*;
use risex_risk::{Verdict, leg_unit, record, verdicts, verdicts_from};
use risex_state::{position::MarginMode, position::Position, state::State};
use risex_views::market_row;

/// The units of every account a full pass lists, from records and a table, against the full pass; the
/// first difference is the failure.
fn assert_equals_the_view(from: &State, table_state: &State, against: &State) {
    let table = table_of(table_state);
    let reference = sweep_units(against);
    let users = users_of(against);
    let got = record_units(from, users.iter().copied(), &table);
    for (key, want) in &reference {
        assert_eq!(got.get(key), Some(want), "unit {key:?}");
    }
    assert_eq!(
        got.len(),
        reference.len(),
        "units that the full pass does not list"
    );
}

#[test]
fn a_record_reproduces_the_view_on_the_fixture() {
    let (mut state, blocks) = fixture();
    assert_equals_the_view(&state, &state, &state);
    for block in &blocks {
        apply_block(&mut state, block);
    }
    assert!(users_of(&state).len() > 10_000);
    assert_equals_the_view(&state, &state, &state);
}

#[test]
fn a_record_reproduces_the_view_when_the_largest_markets_mark_moves() {
    let (state, _) = fixture();
    let market = state
        .markets()
        .max_by_key(|(_, m)| m.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let before = sweep_units(&state);
    let mut crossed = 0;
    for (num, den) in [(80, 100), (90, 100), (95, 100), (110, 100)] {
        let moved = mark_scaled(&state, market, num, den);
        assert_ne!(
            moved.prices(market).unwrap().mark,
            state.prices(market).unwrap().mark
        );
        // The records are of the state before the move: only the table's row changes.
        let mut table = table_of(&state);
        table.set(market_row(&moved, market).unwrap());
        let reference = sweep_units(&moved);
        let got = record_units(&state, users_of(&moved), &table);
        for (key, want) in &reference {
            assert_eq!(got.get(key), Some(want), "unit {key:?} at {num}/{den}");
        }
        assert_eq!(got.len(), reference.len());
        crossed += reference
            .iter()
            .filter(|(key, unit)| before[key].verdict != unit.verdict)
            .count();
    }
    assert!(
        crossed > 0,
        "no unit changed verdict: the scenario proves nothing"
    );
}

#[test]
fn a_leg_without_a_mark_makes_the_cross_unit_unknown() {
    let s = base(100 * W);
    let mut table = table_of(&s);
    let mut row = *table.get(M).unwrap();
    row.mark = None;
    table.set(row);
    let units = record_units(&s, [USER], &table);
    let cross = units[&(USER, None)];
    assert_eq!(
        (cross.verdict, cross.balance, cross.margin),
        (Verdict::Unknown, None, None)
    );
}

#[test]
fn an_account_with_no_leg_and_a_negative_balance_is_closeout() {
    let mut s = state();
    s.set_balance(USDC, 5, i(-3 * W));
    let table = table_of(&s);
    let units = record_units(&s, [5], &table);
    let cross = units[&(5, None)];
    assert_eq!(cross.verdict, Verdict::Closeout);
    assert_eq!((cross.balance, cross.margin), (Some(i(-3 * W)), Some(u(0))));
    assert_eq!(units, sweep_units(&s));
}

fn isolated_position() -> Position {
    Position {
        margin_mode: MarginMode::Isolated,
        isolated_balance: (20 * W) as u128,
        ..base_position()
    }
}

#[test]
fn a_market_without_a_book_is_a_row_not_a_leg_of_everyone() {
    let mut s = state();
    add_market(&mut s, 2);
    s.set_position(M, 7, base_position());
    s.set_balance(USDC, 7, i(100 * W));
    s.set_position(M, 8, isolated_position());
    s.set_balance(USDC, 8, i(100 * W));
    s.take_book(2);
    let table = table_of(&s);
    assert_eq!(table.bookless().collect::<Vec<_>>(), vec![2]);
    // The market without a book is not listed in anyone's record.
    assert_eq!(record(&s, 7).legs.len(), 1);
    let units = record_units(&s, [7, 8], &table);
    assert_eq!(units, sweep_units(&s));
    assert_eq!(units[&(7, None)].verdict, Verdict::Unknown);
    assert_eq!(units[&(8, None)].verdict, Verdict::Unknown);
    // The Isolated position of a market with a book is its own unit, and known.
    assert_eq!(units[&(8, Some(M))].verdict, Verdict::Healthy);
}

#[test]
fn an_isolated_unit_is_its_own_verdict() {
    let mut s = state();
    s.set_position(M, 8, isolated_position());
    s.set_balance(USDC, 8, i(100 * W));
    let units = record_units(&s, [8], &table_of(&s));
    assert_eq!(units, sweep_units(&s));
    assert!(units.contains_key(&(8, Some(M))));
}

#[test]
fn an_account_the_full_pass_does_not_list_has_no_units() {
    let s = state();
    let r = record(&s, 99);
    assert!(!r.active);
    let mut out = Vec::new();
    verdicts(&r, &table_of(&s), &mut out);
    assert!(out.is_empty());
}

#[test]
fn a_record_carries_the_address() {
    let mut s = base(100 * W);
    assert_eq!(record(&s, USER).address, Address::ZERO);
    let address = Address::repeat_byte(7);
    s.register(address, USER);
    assert_eq!(record(&s, USER).address, address);
}

/// Every chunk a settlement would dispatch, by running the walk on a copy of the book through its public
/// operations: the definition that `Book::projected_fills` shortcuts.
fn walked(book: &risex_state::book::Book) -> Vec<(u64, u32, u32, i128, i16)> {
    let mut copy = book.clone();
    let mut chunks = Vec::new();
    while let Some(chunk) = copy.next_chunk().unwrap() {
        copy.settle_chunk(chunk).unwrap();
        chunks.push((
            chunk.maker.0,
            chunk.tick,
            chunk.steps,
            chunk.funding,
            chunk.fee_ppm,
        ));
    }
    chunks
}

#[test]
fn the_projected_fills_of_every_book_are_the_walk_on_a_copy() {
    let (mut state, blocks) = fixture();
    let (mut pending, mut checked) = (0, 0);
    for block in &blocks {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            // Only a book with a level that has a pending segment can have fills; every other book is
            // empty by the first line of `projected_fills`, which is not what is under test.
            for (_, book) in state.books() {
                if book.levels().all(|(_, level)| level.segments.is_empty()) {
                    continue;
                }
                let seen: Vec<_> = book
                    .projected_fills()
                    .unwrap()
                    .iter()
                    .map(|(maker, c)| (maker.0, c.tick, c.steps, c.funding, c.fee_ppm))
                    .collect();
                assert_eq!(seen, walked(book));
                pending += seen.len();
                checked += 1;
            }
        }
    }
    println!("{checked} books with pending segments checked, {pending} chunks");
    assert!(
        pending > 100,
        "no pending fills in the fixture: the test proves nothing"
    );
}

#[test]
fn a_record_reproduces_the_view_with_fills_pending() {
    let (mut state, blocks) = fixture();
    let mut checked = 0;
    for block in &blocks {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            let makers: std::collections::BTreeSet<u32> = state
                .books()
                .flat_map(|(_, book)| book.projected_fills().unwrap())
                .map(|(maker, _)| maker.owner())
                .collect();
            if makers.is_empty() || checked == 12 {
                continue;
            }
            checked += 1;
            // The makers whose positions the pending fills move, and the accounts around them.
            let users: Vec<u32> = users_of(&state)
                .into_iter()
                .filter(|user| makers.contains(user) || user % 997 == 0)
                .collect();
            let reference = sweep_units(&state);
            let table = table_of(&state);
            for (key, got) in record_units(&state, users, &table) {
                assert_eq!(reference.get(&key), Some(&got), "unit {key:?}");
            }
        }
    }
    assert!(checked > 0, "no pending fills in the fixture");
}

/// A record with more legs than units has no sound sum: the Cross unit stays unknown, and none of the legs'
/// facts is added into a partial one. In a debug build the caller's duty is asserted instead.
#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "assertion `left == right` failed")
)]
fn a_short_list_of_units_leaves_the_cross_unit_unknown() {
    let (state, _) = fixture();
    let table = table_of(&state);
    let record = users_of(&state)
        .into_iter()
        .map(|user| record(&state, user))
        .find(|record| record.legs.len() >= 2)
        .unwrap();
    let units: Vec<_> = record
        .legs
        .iter()
        .map(|leg| leg_unit(leg, record.margin_scale, &table))
        .collect();
    let mut whole = Vec::new();
    verdicts_from(&record, &table, &units, &mut whole);
    // With every unit the Cross unit of this account is known (the fixture's market table is complete).
    assert_ne!(whole[0].verdict, Verdict::Unknown);
    let mut short = Vec::new();
    verdicts_from(&record, &table, &units[..units.len() - 1], &mut short);
    assert_eq!(short.len(), 1);
    assert_eq!(short[0].market, None);
    assert_eq!(short[0].verdict, Verdict::Unknown);
}
