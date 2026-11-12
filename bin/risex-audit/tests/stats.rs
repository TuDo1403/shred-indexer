//! Size statistics of a state: what decides whether the book needs indexes.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::Address;
use risex_audit::stats::{StateStats, state_stats};
use risex_state::{
    book::{Book, Level, Order, Segment},
    ids::RestingOrderId,
    state::{Contracts, State},
};

fn state() -> State {
    let contract = Address::repeat_byte;
    State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: contract(3),
        fee_manager: contract(4),
        funding: contract(5),
        account_registry: contract(6),
        oracle: contract(7),
        stork: contract(8),
    })
}

const fn order(tick: u32, seq_id: u16) -> Order {
    Order {
        size_steps: 10,
        filled_steps: 0,
        claimed: 0,
        fee_ppm: 0,
        tick,
        seq_id,
        reduce_only: false,
    }
}

#[test]
fn stats_count_levels_entries_and_leading_tombstones() {
    let mut book = Book::new(1, 1, 7);
    // Five entries, the first three tombstones, one pending segment.
    let level = Level {
        entries: vec![0, 0, 0, 41, 42],
        claimable: 4,
        segments: [Segment {
            size_steps: 4,
            match_seq: 7,
            funding: 0,
            taker_fee_ppm: None,
        }]
        .into(),
        ..Level::default()
    };
    book.seed_level(
        100,
        level,
        &[
            (RestingOrderId(41), order(100, 4)),
            (RestingOrderId(42), order(100, 5)),
        ],
    )
    .unwrap();
    // A second level with one live entry and nothing in front of it.
    book.seed_level(
        200,
        Level {
            entries: vec![43],
            ..Level::default()
        },
        &[(RestingOrderId(43), order(200, 1))],
    )
    .unwrap();
    let mut state = state();
    state.set_book(1, book);
    state.set_book(2, Book::new(1, 1, 0));

    assert_eq!(
        state_stats(&state),
        StateStats {
            books: 2,
            levels: 2,
            levels_max_per_book: 2,
            orders: 3,
            level_entries_max: 5,
            level_entries_p99: 5,
            leading_tombstones_max: 3,
            leading_tombstones_p99: 3,
            pending_segments: 1,
            legs: 0,
        }
    );
}

#[test]
fn stats_of_an_empty_state_are_zero() {
    assert_eq!(state_stats(&state()), StateStats::default());
}
