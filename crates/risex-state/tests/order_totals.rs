//! A book's running totals of what each user's resting orders add to the margin fold (`Book::resting_totals`:
//! open steps by side and the sum of the orders' notionals) against the loop over the user's orders they
//! replace (`Book::resting_totals_from_scratch`): equal for every user after every transaction of the replay
//! fixture and after every operation of random sequences, and through every way an order's open steps change.
//! The totals are derived: not in a snapshot, rebuilt for a state that is loaded.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{B256, U256};
use common::*;
use proptest::prelude::*;
use risex_state::{
    book::{Book, Chunk, Level},
    ids::{RestingOrderId, Side},
    sol::{FixedPointMathLib::mulWad, LibTick::toPriceUnchecked},
    state::State,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const STEP: u64 = 1_000_000_000_000_000;
const STEP_PRICE: u64 = 10_000_000_000_000;

/// Both ways agree for `user`.
fn assert_same(book: &Book, user: u32, at: &str) {
    let loop_ = book.resting_totals_from_scratch(user).unwrap();
    assert_eq!(book.resting_totals(user), Some(loop_), "user {user}, {at}");
}

/// Every user the book holds an order of, and a user it does not.
fn assert_all(book: &Book, at: &str) {
    let users: BTreeSet<u32> = book
        .orders()
        .map(|(id, _)| id.owner())
        .chain([u32::MAX])
        .collect();
    for user in users {
        assert_same(book, user, at);
    }
}

fn totals(book: &Book, user: u32) -> (u64, u64, U256) {
    let t = book.resting_totals(user).unwrap();
    (t.buy_steps, t.sell_steps, t.notional)
}

const fn chunk(maker: RestingOrderId, steps: u32, done: bool) -> Chunk {
    Chunk {
        maker,
        tick: TICK,
        steps,
        funding: 0,
        fee_ppm: 0,
        fully_claimed: done,
    }
}

#[test]
fn resting_then_cancelling_returns_to_zero() {
    let mut book = Book::new(STEP, STEP_PRICE, 0);
    assert_eq!(totals(&book, 5), (0, 0, U256::ZERO));
    let (sell, buy) = (
        RestingOrderId::new(Side::Sell, 5, 0),
        RestingOrderId::new(Side::Buy, 5, 0),
    );
    book.rest(sell, 7, 0, TICK, 0, false).unwrap();
    book.rest(buy, 4, 0, TICK - 10, 0, false).unwrap();
    assert_all(&book, "rested");
    let (b, s, n) = totals(&book, 5);
    assert_eq!((b, s), (4, 7));
    assert!(n > U256::ZERO);
    book.cancel(sell).unwrap();
    book.cancel(buy).unwrap();
    assert_all(&book, "cancelled");
    assert_eq!(totals(&book, 5), (0, 0, U256::ZERO));
}

#[test]
fn a_take_ahead_in_the_queue_changes_the_open_steps_of_the_orders_behind() {
    let mut book = abc();
    assert_eq!(totals(&book, 2).1, 3);
    // 6 steps: all of A (5) and 1 of B (3), none of C.
    book.take(TICK, 6, 0).unwrap();
    assert_all(&book, "after the take");
    assert_eq!(totals(&book, 1).1, 0, "A is taken whole");
    assert_eq!(totals(&book, 2).1, 2, "B has 2 open steps behind");
    assert_eq!(totals(&book, 3).1, 4, "C is untouched");
    // A cancel behind the frontier and a settlement keep every total equal to the loop.
    book.cancel(C).unwrap();
    assert_all(&book, "after cancelling behind");
    book.settle_chunk(chunk(A, 5, true)).unwrap();
    assert_all(&book, "after the first chunk");
}

#[test]
fn a_partly_taken_order_keeps_its_rounding() {
    // A grid where an order's notional has a remainder: each order's notional is floored on its own, so the
    // total is the sum of the floors, which is not the floor of the sum.
    let (step, step_price) = (1_000_000_000_000_000_u64, 10_007_u64);
    let mut book = Book::new(step, step_price, 0);
    let (a, b) = (
        RestingOrderId::new(Side::Sell, 5, 0),
        RestingOrderId::new(Side::Sell, 5, 1),
    );
    book.rest(a, 7, 0, TICK, 0, false).unwrap();
    book.rest(b, 9, 0, TICK, 0, false).unwrap();
    // 3 steps taken from the front of A.
    book.take(TICK, 3, 0).unwrap();
    assert_all(&book, "partly taken");
    let price = toPriceUnchecked(TICK, step_price);
    let each = |open: u64| mulWad(U256::from(open) * U256::from(step), price).unwrap();
    let floors = each(4) + each(9);
    let of_the_sum = mulWad(U256::from(13_u64) * U256::from(step), price).unwrap();
    assert_ne!(
        floors, of_the_sum,
        "the grid must make the floors differ, or the test proves nothing"
    );
    assert_eq!(totals(&book, 5), (0, 13, floors));
}

#[test]
fn a_reduce_only_order_adds_size_and_no_notional() {
    let mut book = Book::new(STEP, STEP_PRICE, 0);
    let id = RestingOrderId::new(Side::Sell, 5, 0);
    book.rest(id, 6, 0, TICK, 0, true).unwrap();
    assert_all(&book, "rested reduce-only");
    assert_eq!(totals(&book, 5), (0, 6, U256::ZERO));
    book.reduce_only_adjust(id, 6, 2).unwrap();
    assert_all(&book, "adjusted");
    assert_eq!(totals(&book, 5), (0, 2, U256::ZERO));
    book.reduce_only_adjust(id, 2, 0).unwrap();
    assert_all(&book, "adjusted to nothing");
    assert_eq!(totals(&book, 5), (0, 0, U256::ZERO));
}

#[test]
fn a_finalized_order_leaves_the_totals() {
    let mut book = abc();
    book.take(TICK, 5, 0).unwrap();
    assert_eq!(totals(&book, 1).1, 0);
    book.settle_chunk(chunk(A, 5, true)).unwrap();
    book.settlement_progressed(1, 1).unwrap();
    assert!(book.order(A).is_none());
    assert_all(&book, "after the finalization");
    assert_eq!(totals(&book, 1), (0, 0, U256::ZERO));
    assert_eq!(totals(&book, 2).1, 3);
}

/// A seed the chain never produces (a head fully claimed with nothing taken at its level) is the only way a
/// finalized head can have open steps; the totals follow it out all the same.
#[test]
fn a_finalized_head_leaves_the_totals_even_with_open_steps() {
    let mut orders = abc_orders();
    orders[0].1.claimed = 5;
    let level = Level {
        segments: [risex_state::book::Segment {
            size_steps: 5,
            match_seq: 1,
            funding: 0,
            taker_fee_ppm: None,
        }]
        .into(),
        segment_offset: 5,
        ..abc_level(0, 0)
    };
    let mut book = book_of(level, &orders);
    assert_eq!(totals(&book, 1).1, 5);
    assert_eq!(book.next_chunk().unwrap(), None);
    assert!(book.order(A).is_none(), "the walk finalized the head");
    assert_all(&book, "after the finalization");
    assert_eq!(totals(&book, 1), (0, 0, U256::ZERO));
}

#[test]
fn a_reseeded_book_rebuilds_them() {
    let mut book = Book::new(STEP, STEP_PRICE, 0);
    assert_eq!(totals(&book, 1), (0, 0, U256::ZERO));
    assert_eq!(book.totals_builds(), 1);
    book.seed_level(TICK, abc_level(6, 0), &abc_orders())
        .unwrap();
    assert_all(&book, "seeded");
    assert_eq!(totals(&book, 1).1, 0);
    assert_eq!(totals(&book, 2).1, 2);
    // A second level.
    let other = Level {
        entries: vec![sell_id(9).0],
        ..Level::default()
    };
    let order = risex_state::book::Order {
        tick: TICK + 1,
        ..order(4, 1)
    };
    book.seed_level(TICK + 1, other, &[(sell_id(9), order)])
        .unwrap();
    assert_all(&book, "seeded again");
    assert_eq!(totals(&book, 9).1, 4);
}

#[test]
fn an_unrelated_change_keeps_a_built_total_and_a_clone_has_none() {
    let mut book = abc();
    assert_eq!(totals(&book, 1).1, 5);
    assert_eq!(book.totals_builds(), 1);
    book.rest(sell_id(8), 3, 0, TICK + 5, 25, false).unwrap();
    book.take(TICK + 5, 2, 0).unwrap();
    book.cancel(sell_id(8)).unwrap();
    assert_all(&book, "after changes");
    assert_eq!(book.totals_builds(), 1, "maintained, not rebuilt");
    let copy = book.clone();
    assert_eq!(copy, book);
    assert_eq!(copy.totals_builds(), 0);
    assert_all(&copy, "a clone");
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

/// Replays `blocks` blocks and, after every transaction, compares every book's totals with the loop for every
/// user that has held an order in that book at any point of the replay (a user whose orders are gone must be
/// back at zero), and for one that never has. Returns how many comparisons found something resting.
fn replay(blocks: u64) -> usize {
    let (mut state, all) = fixture(blocks);
    // Build the totals of every book up front, so that every later change is a maintained one.
    for (_, book) in state.books() {
        book.resting_totals(0);
    }
    let mut seen: BTreeMap<u16, BTreeSet<u32>> = BTreeMap::new();
    let (mut txs, mut resting) = (0, 0);
    for block in &all {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            txs += 1;
            for (market, book) in state.books() {
                let users = seen.entry(market).or_default();
                users.extend(book.orders().map(|(id, _)| id.owner()));
                for &user in users.iter().chain([&u32::MAX]) {
                    let t = book.resting_totals(user);
                    assert_eq!(
                        t,
                        Some(book.resting_totals_from_scratch(user).unwrap()),
                        "market {market}, user {user}, block {}, transaction {txs}",
                        block.number
                    );
                    resting += usize::from(t.is_some_and(|t| t.buy_steps + t.sell_steps > 0));
                }
            }
        }
    }
    println!("{txs} transactions, {resting} totals with something resting compared");
    resting
}

#[test]
fn the_totals_equal_the_loop_after_every_transaction_of_the_start_of_the_replay() {
    assert!(replay(10) > 0);
}

/// Every transaction of the fixture: `cargo test --release -p risex-state --test order_totals -- --ignored`.
#[test]
#[ignore = "every book's totals after every transaction of the fixture"]
fn the_totals_equal_the_loop_after_every_transaction() {
    assert!(replay(100) > 0);
}

fn encoded(state: &State) -> Vec<u8> {
    risex_store::encode(4153, 1, B256::ZERO, 1, state)
        .unwrap()
        .1
}

#[test]
fn the_totals_are_not_in_a_snapshot_and_a_loaded_state_rebuilds_them() {
    let (state, _) = fixture(1);
    let unbuilt = encoded(&state);
    let mut users = 0;
    for (_, book) in state.books() {
        for (id, _) in book.orders() {
            book.resting_totals(id.owner()).unwrap();
            users += 1;
        }
    }
    assert!(users > 0 && state.books().any(|(_, book)| book.totals_builds() > 0));
    assert_eq!(
        encoded(&state),
        unbuilt,
        "the bytes do not depend on the totals"
    );
    let (_, loaded) = risex_store::decode(&unbuilt).unwrap();
    for (market, book) in state.books() {
        let copy = loaded.book(market).unwrap();
        for (id, _) in book.orders() {
            let user = id.owner();
            assert_eq!(
                copy.resting_totals(user),
                book.resting_totals(user),
                "market {market}, user {user}"
            );
            assert_same(copy, user, "a loaded state");
        }
    }
}

/// One operation of a random sequence on a book of sell levels at ticks 100 to 102 and buy levels at 90 to 91.
#[derive(Debug, Clone)]
enum Op {
    Rest {
        user: u8,
        sell: bool,
        size: u32,
        filled: u32,
        tick: u8,
        reduce: bool,
    },
    Take {
        pick: usize,
        steps: u32,
    },
    Cancel {
        pick: usize,
    },
    Adjust {
        pick: usize,
        lose: u32,
    },
    Settle {
        chunks: u8,
    },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (1u8..5, any::<bool>(), 1u32..12, 0u32..4, 0u8..3, any::<bool>())
            .prop_map(|(user, sell, size, filled, tick, reduce)| Op::Rest { user, sell, size, filled, tick, reduce }),
        3 => (any::<usize>(), 1u32..14).prop_map(|(pick, steps)| Op::Take { pick, steps }),
        2 => any::<usize>().prop_map(|pick| Op::Cancel { pick }),
        1 => (any::<usize>(), 0u32..8).prop_map(|(pick, lose)| Op::Adjust { pick, lose }),
        3 => (1u8..4).prop_map(|chunks| Op::Settle { chunks }),
    ]
}

/// Runs `op` on `book` where it is valid; a no-op where it is not.
fn run(book: &mut Book, op: &Op) {
    let ids = || -> Vec<RestingOrderId> {
        let mut ids: Vec<_> = book.orders().map(|(id, _)| id).collect();
        ids.sort_by_key(|id| id.0);
        ids
    };
    match *op {
        Op::Rest {
            user,
            sell,
            size,
            filled,
            tick,
            reduce,
        } => {
            let side = if sell { Side::Sell } else { Side::Buy };
            let tick = if sell {
                100 + u32::from(tick)
            } else {
                90 + u32::from(tick % 2)
            };
            let Some(slot) = (0..8u8).find(|&slot| {
                book.order(RestingOrderId::new(side, u32::from(user), slot))
                    .is_none()
            }) else {
                return;
            };
            let id = RestingOrderId::new(side, u32::from(user), slot);
            let _ = book.rest(id, size, filled.min(size - 1), tick, 0, reduce);
        }
        Op::Take { pick, steps } => {
            let levels: Vec<u32> = book.levels().map(|(tick, _)| tick).collect();
            if levels.is_empty() {
                return;
            }
            let tick = levels[pick % levels.len()];
            let depth = book.open_depth(tick);
            if depth > 0 {
                let _ = book.take(tick, 1 + (steps - 1) % depth.min(14) as u32, 0);
            }
        }
        Op::Cancel { pick } => {
            let ids = ids();
            if !ids.is_empty() {
                let _ = book.cancel(ids[pick % ids.len()]);
            }
        }
        Op::Adjust { pick, lose } => {
            let ids: Vec<_> = ids()
                .into_iter()
                .filter(|&id| {
                    book.order(id).is_some_and(|o| o.reduce_only)
                        && book.open_steps(id).unwrap_or(0) > 0
                })
                .collect();
            if !ids.is_empty() {
                let id = ids[pick % ids.len()];
                let old = book.open_steps(id).unwrap();
                let _ = book.reduce_only_adjust(id, old, old - lose.min(old));
            }
        }
        Op::Settle { chunks } => {
            for _ in 0..chunks {
                match book.next_chunk() {
                    Ok(Some(chunk)) => {
                        let _ = book.settle_chunk(chunk);
                    }
                    _ => break,
                }
            }
        }
    }
}

proptest! {
    #[test]
    fn the_totals_equal_the_loop_after_every_operation(ops in proptest::collection::vec(op(), 1..60)) {
        let mut book = Book::new(STEP, STEP_PRICE, 0);
        // Built on the empty book: every operation after it is a maintained one.
        assert_same(&book, 1, "empty");
        for (n, op) in ops.iter().enumerate() {
            run(&mut book, op);
            for user in 1..5 {
                assert_same(&book, user, &format!("after operation {n}: {op:?}"));
            }
        }
        // And a book rebuilt from what it holds says the same.
        let copy = book.clone();
        for user in 1..5 {
            prop_assert_eq!(copy.resting_totals(user), book.resting_totals(user));
        }
    }
}
