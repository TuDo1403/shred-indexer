//! The lazy book (counters, segments, a derived frontier) against an eager one, after every operation of
//! random sequences of rests, takes, cancels, reduce-only adjustments and settlements (register row 85).
//!
//! The eager book below is the queue as the contract's documentation states it (`docs/research/
//! 2026-11-order-book-queue.md`, sections 1.9, 2.1 to 2.4, 2.6, itself read from `LibPriceLevelQueue`,
//! `LibOrderRemoval`, `LibReduceOnlyBook` and the deferred settlement of `risex-contracts` at `v0.1.30`): a
//! level is a plain FIFO of orders, each with the steps still open to takers, the steps takers consumed, and
//! the steps already paid out as maker chunks. A take walks the FIFO and consumes at once from every maker it
//! reaches, recording one fill per maker; a cancel drops the open steps; a settlement pays the oldest fill
//! first. It has no counters, no segments, no derived frontier and no cache, and it is written without
//! `book.rs` open: its only shared item is the public interface.
//!
//! Compared after every operation: per order, the steps open and the steps consumed and not yet paid; per
//! level, the open depth; per user, the chunks a complete settlement would dispatch (side, tick, steps,
//! funding, fee, match sequence), the running totals (steps by side, notional with each order's own
//! rounding) and the index of the user's orders against a scan; and at each settlement, the chunk the walk
//! gives against the oldest fill of the eager book.
//!
//! What it does not cover: a level whose array reaches 32,768 entries (compaction), a book seeded from
//! storage, and orders of both sides at one tick.
#![allow(clippy::unwrap_used, clippy::too_many_lines, missing_docs)]

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use alloy::primitives::U256;
use proptest::{prelude::*, test_runner::TestRunner};
use risex_state::{
    book::{Book, Chunk, ProjectedChunk},
    ids::{RestingOrderId, Side},
};

/// A grid whose order notionals leave a remainder, so that rounding each order on its own shows.
const STEP: u64 = 1_000_000_000_000_000;
const STEP_PRICE: u64 = 10_007;

// ---- the eager book

struct Slot {
    id: RestingOrderId,
    tick: u32,
    /// Steps still open to takers.
    open: u32,
    /// Steps takers consumed, paid or not.
    taken: u32,
    /// Steps paid out as maker chunks.
    paid: u32,
    fee: i16,
    reduce: bool,
}

struct Fill {
    seq: u32,
    maker: RestingOrderId,
    steps: u32,
    funding: i128,
}

#[derive(Default)]
struct Eager {
    levels: BTreeMap<u32, Vec<Slot>>,
    /// Consumed and not yet paid, oldest first: the order of the match sequence, then of the queue.
    fills: Vec<Fill>,
    seq: u32,
}

impl Eager {
    fn slot(&self, id: RestingOrderId) -> Option<&Slot> {
        self.levels.values().flatten().find(|slot| slot.id == id)
    }

    fn slots(&self) -> impl Iterator<Item = &Slot> {
        self.levels.values().flatten()
    }

    fn depth(&self, tick: u32) -> u64 {
        self.levels.get(&tick).map_or(0, |level| {
            level.iter().map(|slot| u64::from(slot.open)).sum()
        })
    }

    fn rest(
        &mut self,
        id: RestingOrderId,
        size: u32,
        filled: u32,
        tick: u32,
        fee: i16,
        reduce: bool,
    ) {
        let slot = Slot {
            id,
            tick,
            open: size - filled,
            taken: 0,
            paid: 0,
            fee,
            reduce,
        };
        self.levels.entry(tick).or_default().push(slot);
    }

    fn take(&mut self, tick: u32, mut steps: u32, funding: i128) {
        self.seq += 1;
        for slot in self.levels.get_mut(&tick).unwrap() {
            let from_this = slot.open.min(steps);
            if from_this > 0 {
                slot.open -= from_this;
                slot.taken += from_this;
                steps -= from_this;
                self.fills.push(Fill {
                    seq: self.seq,
                    maker: slot.id,
                    steps: from_this,
                    funding,
                });
            }
        }
        assert_eq!(steps, 0, "a take beyond the open depth");
    }

    /// An order with nothing open and nothing left to pay is gone.
    fn drop_if_done(&mut self, id: RestingOrderId) {
        for level in self.levels.values_mut() {
            level.retain(|slot| slot.id != id || slot.open > 0 || slot.taken > slot.paid);
        }
        self.levels.retain(|_, level| !level.is_empty());
    }

    /// The open steps are dropped; what was consumed stays to be paid.
    fn cancel(&mut self, id: RestingOrderId) {
        for slot in self
            .levels
            .values_mut()
            .flatten()
            .filter(|slot| slot.id == id)
        {
            slot.open = 0;
        }
        self.drop_if_done(id);
    }

    fn adjust(&mut self, id: RestingOrderId, new_open: u32) {
        for slot in self
            .levels
            .values_mut()
            .flatten()
            .filter(|slot| slot.id == id)
        {
            slot.open = new_open;
        }
        self.drop_if_done(id);
    }

    /// The chunk the oldest fill is paid as.
    fn next_chunk(&self) -> Option<Chunk> {
        let fill = self.fills.first()?;
        let slot = self.slot(fill.maker).unwrap();
        Some(Chunk {
            maker: fill.maker,
            tick: slot.tick,
            steps: fill.steps,
            funding: fill.funding,
            fee_ppm: slot.fee,
            // Nothing queued is left unpaid: nothing open, and this fill is the last unpaid one.
            fully_claimed: slot.open == 0 && slot.paid + fill.steps == slot.taken,
        })
    }

    fn pay(&mut self) {
        let fill = self.fills.remove(0);
        for slot in self
            .levels
            .values_mut()
            .flatten()
            .filter(|slot| slot.id == fill.maker)
        {
            slot.paid += fill.steps;
        }
        self.drop_if_done(fill.maker);
    }

    /// What a complete settlement dispatches to `user`, oldest first.
    fn projected(&self, user: u32) -> Vec<ProjectedChunk> {
        self.fills
            .iter()
            .filter(|fill| fill.maker.owner() == user)
            .map(|fill| {
                let slot = self.slot(fill.maker).unwrap();
                ProjectedChunk {
                    side: fill.maker.side(),
                    tick: slot.tick,
                    steps: fill.steps,
                    funding: fill.funding,
                    fee_ppm: slot.fee,
                    match_seq: fill.seq,
                }
            })
            .collect()
    }

    /// Steps open by side, and the notional: each order's own `floor(open * STEP * price / 1e18)`, which a
    /// reduce-only order does not add.
    fn totals(&self, user: u32) -> (u64, u64, U256) {
        let (mut buy, mut sell, mut notional) = (0u64, 0u64, 0u128);
        for slot in self.slots().filter(|slot| slot.id.owner() == user) {
            match slot.id.side() {
                Side::Buy => buy += u64::from(slot.open),
                Side::Sell => sell += u64::from(slot.open),
            }
            if !slot.reduce {
                let price = u128::from(slot.tick) * u128::from(STEP_PRICE);
                notional +=
                    u128::from(slot.open) * u128::from(STEP) * price / 1_000_000_000_000_000_000;
            }
        }
        (buy, sell, U256::from(notional))
    }
}

// ---- the operations

#[derive(Debug, Clone)]
enum Op {
    Rest {
        user: u8,
        sell: bool,
        size: u32,
        filled: u32,
        tick: u8,
        reduce: bool,
        fee: i16,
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
        4 => (1u8..5, any::<bool>(), 1u32..12, 0u32..4, 0u8..3, any::<bool>(), -5i16..30)
            .prop_map(|(user, sell, size, filled, tick, reduce, fee)| Op::Rest { user, sell, size, filled, tick, reduce, fee }),
        3 => (any::<usize>(), 1u32..14).prop_map(|(pick, steps)| Op::Take { pick, steps }),
        2 => any::<usize>().prop_map(|pick| Op::Cancel { pick }),
        1 => (any::<usize>(), 0u32..8).prop_map(|(pick, lose)| Op::Adjust { pick, lose }),
        3 => (1u8..4).prop_map(|chunks| Op::Settle { chunks }),
    ]
}

static MANY_MAKERS_IN_ONE_TAKE: AtomicUsize = AtomicUsize::new(0);
static ONE_MAKER_IN_TWO_TAKES: AtomicUsize = AtomicUsize::new(0);
static CANCEL_RETAINED: AtomicUsize = AtomicUsize::new(0);
static CANCEL_REMOVED: AtomicUsize = AtomicUsize::new(0);
static ADJUSTED: AtomicUsize = AtomicUsize::new(0);
static CHUNK_NOT_LAST: AtomicUsize = AtomicUsize::new(0);
static CHUNK_LAST: AtomicUsize = AtomicUsize::new(0);
static TWO_LEVELS_PENDING: AtomicUsize = AtomicUsize::new(0);
static ROUNDING_SHOWED: AtomicUsize = AtomicUsize::new(0);
static FINALIZATION_LAGGED: AtomicUsize = AtomicUsize::new(0);

fn hit(counter: &AtomicUsize) {
    counter.fetch_add(1, Relaxed);
}

/// The ids of the eager book's orders, in a fixed order, for picking one.
fn ids(eager: &Eager) -> Vec<RestingOrderId> {
    let mut ids: Vec<_> = eager.slots().map(|slot| slot.id).collect();
    ids.sort_by_key(|id| id.0);
    ids
}

fn apply(book: &mut Book, eager: &mut Eager, op: &Op, n: usize) {
    match *op {
        Op::Rest {
            user,
            sell,
            size,
            filled,
            tick,
            reduce,
            fee,
        } => {
            let side = if sell { Side::Sell } else { Side::Buy };
            let tick = if sell {
                100 + u32::from(tick)
            } else {
                90 + u32::from(tick % 2)
            };
            // The slot is free in the book: an order the walk has not retired yet still holds its slot.
            let Some(slot) = (0..8u8).find(|&slot| {
                book.order(RestingOrderId::new(side, u32::from(user), slot))
                    .is_none()
            }) else {
                return;
            };
            let id = RestingOrderId::new(side, u32::from(user), slot);
            let filled = filled.min(size - 1);
            book.rest(id, size, filled, tick, fee, reduce).unwrap();
            eager.rest(id, size, filled, tick, fee, reduce);
        }
        Op::Take { pick, steps } => {
            let ticks: Vec<u32> = eager.levels.keys().copied().collect();
            if ticks.is_empty() {
                return;
            }
            let tick = ticks[pick % ticks.len()];
            let depth = eager.depth(tick);
            if depth == 0 {
                return;
            }
            let steps = 1 + (steps - 1) % depth.min(14) as u32;
            let funding = 1_000 + n as i128;
            let before = eager.fills.len();
            let already_taken = eager.levels[&tick]
                .iter()
                .filter(|slot| slot.taken > 0 && slot.open > 0)
                .count();
            book.take(tick, steps, funding).unwrap();
            eager.take(tick, steps, funding);
            if eager.fills.len() - before >= 2 {
                hit(&MANY_MAKERS_IN_ONE_TAKE);
            }
            if already_taken > 0 && eager.fills.len() > before {
                hit(&ONE_MAKER_IN_TWO_TAKES);
            }
        }
        Op::Cancel { pick } => {
            let ids = ids(eager);
            if ids.is_empty() {
                return;
            }
            let id = ids[pick % ids.len()];
            book.cancel(id).unwrap();
            eager.cancel(id);
            hit(if eager.slot(id).is_some() {
                &CANCEL_RETAINED
            } else {
                &CANCEL_REMOVED
            });
        }
        Op::Adjust { pick, lose } => {
            let ids: Vec<_> = ids(eager)
                .into_iter()
                .filter(|&id| {
                    eager
                        .slot(id)
                        .is_some_and(|slot| slot.reduce && slot.open > 0)
                })
                .collect();
            if ids.is_empty() {
                return;
            }
            let id = ids[pick % ids.len()];
            let old = eager.slot(id).unwrap().open;
            let new = old - lose.min(old);
            book.reduce_only_adjust(id, old, new).unwrap();
            eager.adjust(id, new);
            hit(&ADJUSTED);
        }
        Op::Settle { chunks } => {
            for _ in 0..chunks {
                let want = eager.next_chunk();
                let got = book.next_chunk().unwrap();
                assert_eq!(got, want, "the walk's next chunk is the oldest fill");
                let Some(chunk) = got else { break };
                book.settle_chunk(chunk).unwrap();
                eager.pay();
                hit(if chunk.fully_claimed {
                    &CHUNK_LAST
                } else {
                    &CHUNK_NOT_LAST
                });
            }
        }
    }
}

fn compare(book: &Book, eager: &Eager, at: &str) {
    assert_eq!(book.next_match_seq(), eager.seq, "{at}: the match sequence");
    // Orders: the eager ones exist with the same steps; one the book still holds and the eager book does not
    // is fully paid and waits for the walk to retire it.
    for slot in eager.slots() {
        let id = slot.id;
        assert_eq!(
            book.open_steps(id),
            Some(slot.open),
            "{at}: open steps of {id:?}"
        );
        assert_eq!(
            book.claimable_steps(id),
            Some(slot.taken),
            "{at}: consumed steps of {id:?}"
        );
        assert_eq!(
            book.pending_steps(id),
            Some(slot.taken - slot.paid),
            "{at}: unpaid steps of {id:?}"
        );
    }
    let held: BTreeSet<u64> = eager.slots().map(|slot| slot.id.0).collect();
    for (id, _) in book.orders().filter(|(id, _)| !held.contains(&id.0)) {
        assert_eq!(
            (book.open_steps(id), book.pending_steps(id)),
            (Some(0), Some(0)),
            "{at}: a retired order {id:?}"
        );
        hit(&FINALIZATION_LAGGED);
    }
    for tick in 88..=104 {
        assert_eq!(
            book.open_depth(tick),
            eager.depth(tick),
            "{at}: depth at {tick}"
        );
    }
    if eager
        .levels
        .keys()
        .filter(|tick| {
            eager
                .fills
                .iter()
                .any(|f| eager.slot(f.maker).unwrap().tick == **tick)
        })
        .count()
        >= 2
    {
        hit(&TWO_LEVELS_PENDING);
    }
    for user in 1..5 {
        assert_eq!(
            book.projected_chunks(user).unwrap(),
            eager.projected(user),
            "{at}: projected chunks of {user}"
        );
        let totals = book.resting_totals(user).unwrap();
        let want = eager.totals(user);
        assert_eq!(
            (totals.buy_steps, totals.sell_steps, totals.notional),
            want,
            "{at}: totals of {user}"
        );
        let index: BTreeSet<u64> = book.user_orders(user).map(|(id, _)| id.0).collect();
        let scan: BTreeSet<u64> = book
            .orders()
            .filter(|(id, _)| id.owner() == user)
            .map(|(id, _)| id.0)
            .collect();
        assert_eq!(index, scan, "{at}: the owner index of {user}");
        // Rounding each order on its own is not the rounding of the sum.
        let open: u128 = eager
            .slots()
            .filter(|s| s.id.owner() == user && !s.reduce)
            .map(|s| u128::from(s.open))
            .sum();
        if open > 0
            && eager
                .slots()
                .filter(|s| s.id.owner() == user && !s.reduce)
                .count()
                > 1
        {
            let whole: u128 = eager
                .slots()
                .filter(|s| s.id.owner() == user && !s.reduce)
                .map(|s| {
                    u128::from(s.open)
                        * u128::from(STEP)
                        * u128::from(s.tick)
                        * u128::from(STEP_PRICE)
                })
                .sum::<u128>()
                / 1_000_000_000_000_000_000;
            if U256::from(whole) != want.2 {
                hit(&ROUNDING_SHOWED);
            }
        }
    }
}

fn run(ops: &[Op]) -> Result<(), TestCaseError> {
    let (mut book, mut eager) = (Book::new(STEP, STEP_PRICE, 0), Eager::default());
    for (n, op) in ops.iter().enumerate() {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            apply(&mut book, &mut eager, op, n);
            compare(&book, &eager, &format!("after operation {n}: {op:?}"));
        }));
        prop_assert!(outcome.is_ok(), "operation {n}, {op:?}, broke an equality");
    }
    Ok(())
}

fn runner(cases: u32) {
    TestRunner::new(ProptestConfig::with_cases(cases))
        .run(&proptest::collection::vec(op(), 1..60), |ops| run(&ops))
        .unwrap();
    for (name, counter) in [
        (
            "a take that reaches several makers",
            &MANY_MAKERS_IN_ONE_TAKE,
        ),
        ("a maker consumed by two takes", &ONE_MAKER_IN_TWO_TAKES),
        ("a cancel that retains the order", &CANCEL_RETAINED),
        ("a cancel that removes the order", &CANCEL_REMOVED),
        ("a reduce-only adjustment", &ADJUSTED),
        ("a chunk that is not the order's last", &CHUNK_NOT_LAST),
        ("a chunk that is the order's last", &CHUNK_LAST),
        ("pending fills on two levels", &TWO_LEVELS_PENDING),
        (
            "a notional whose per-order rounding differs from the sum's",
            &ROUNDING_SHOWED,
        ),
        (
            "an order the book retires after the eager one",
            &FINALIZATION_LAGGED,
        ),
    ] {
        assert!(counter.load(Relaxed) > 0, "never reached: {name}");
    }
}

#[test]
fn the_lazy_book_equals_an_eager_reference_on_random_operations() {
    runner(256);
}

#[test]
#[ignore = "20,000 cases: run with `cargo test --release -p risex-state --test book_reference -- --ignored`"]
fn the_lazy_book_equals_an_eager_reference_on_20000_random_sequences() {
    runner(20_000);
}
