//! One market's order-book queue as contracts v0.1.30 store it: per tick a FIFO of resting orders, the
//! counters that say how far takers consumed it, and the fill segments not yet settled.
//!
//! Every rule follows `docs/research/2026-11-order-book-queue.md` (cited as Q§x). All arithmetic is in size
//! steps. A taker fill writes nothing per maker: which order was filled is derived from FIFO prefix sums
//! against the level's live frontier (Q§1.9).

use crate::ids::RestingOrderId;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// The longest a level's entry array may grow before it is compacted (Q§2.1).
pub const MAX_SEQ_ID: usize = 32_768;

/// Why the mirror cannot follow the contract. After any of these the book is unusable.
#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
pub enum BookError {
    /// A seed or an event contradicts an invariant of the model.
    #[error("order book inconsistent: {0}")]
    Inconsistent(&'static str),
}

/// One resting order's metadata (Q§1.5). `claimed` is the decoded value, not the stored plus-one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Order {
    /// Order size in steps.
    pub size_steps: u32,
    /// Steps no longer queued: taken at placement, plus open steps dropped by a cancel.
    pub filled_steps: u32,
    /// Matched steps already dispatched as maker chunks.
    pub claimed: u32,
    /// Composite maker rate (base plus builder), parts per million.
    pub fee_ppm: i16,
    /// The order's level.
    pub tick: u32,
    /// 1-based index in the level's entries.
    pub seq_id: u16,
    /// The reduce-only flag.
    pub reduce_only: bool,
}

impl Order {
    /// The order's weight in its level's FIFO.
    pub const fn queued(&self) -> u32 {
        self.size_steps - self.filled_steps
    }
}

/// The steps one taker took at a level in one visit (Q§1.4). It names no maker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment {
    /// Steps taken.
    pub size_steps: u32,
    /// Book-wide sequence, strictly increasing.
    pub match_seq: u32,
    /// The taker placement's funding value, WAD.
    pub funding: i128,
    /// The taker's composite rate. `None` until the placement's `PlaceOrder`.
    pub taker_fee_ppm: Option<i16>,
}

/// One tick (Q§1.3). `entries[i]` is the raw [`RestingOrderId`] with `seq_id == i + 1`; 0 is a tombstone.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Level {
    /// The FIFO, with tombstones.
    pub entries: Vec<u64>,
    /// `totalClaimableSteps`: steps ever taken here since the level's last reset.
    pub claimable: u64,
    /// `totalSettledSteps`: steps retired by removed orders since the last reset.
    pub settled: u64,
    /// Index of the first pending segment.
    pub segment_head: u32,
    /// Steps of the head segment already dispatched.
    pub segment_offset: u32,
    /// The pending segments, indices `[segment_head, segment_head + len)`.
    pub segments: VecDeque<Segment>,
}

impl Level {
    /// `L = sat(C - S)`: steps from the first live order that takers consumed and settlement has not retired.
    pub const fn live_frontier(&self) -> u64 {
        self.claimable.saturating_sub(self.settled)
    }
}

/// `overlap(frontier, before, width)` of `LibStepMath`.
fn overlap(frontier: u64, before: u64, width: u32) -> u32 {
    // Bounded by `width`, so the cast cannot truncate.
    frontier.saturating_sub(before).min(u64::from(width)) as u32
}

/// One market's book.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Book {
    step_size: u64,
    step_price: u64,
    next_match_seq: u32,
    levels: BTreeMap<u32, Level>,
    orders: HashMap<u64, Order>,
}

impl Book {
    /// An empty book on this grid whose last assigned match sequence is `next_match_seq`.
    pub fn new(step_size: u64, step_price: u64, next_match_seq: u32) -> Self {
        Self {
            step_size,
            step_price,
            next_match_seq,
            levels: BTreeMap::new(),
            orders: HashMap::new(),
        }
    }

    /// The level at this tick, if it holds anything.
    pub fn level(&self, tick: u32) -> Option<&Level> {
        self.levels.get(&tick)
    }

    /// The order this id names now.
    pub fn order(&self, id: RestingOrderId) -> Option<&Order> {
        self.orders.get(&id.0)
    }

    /// Seeding, for the importer and tests: places the level and its orders as given. Every non-zero entry
    /// must have an order with that tick, that `seq_id` and a non-zero weight, and every order an entry.
    pub fn seed_level(
        &mut self,
        tick: u32,
        level: Level,
        orders: &[(RestingOrderId, Order)],
    ) -> Result<(), BookError> {
        let by_id: HashMap<u64, Order> = orders.iter().map(|(id, o)| (id.0, *o)).collect();
        let live = level.entries.iter().filter(|id| **id != 0).count();
        if by_id.len() != orders.len() || live != orders.len() {
            return Err(BookError::Inconsistent(
                "seeded orders are not the level's live entries",
            ));
        }
        for (index, id) in level.entries.iter().enumerate() {
            if *id == 0 {
                continue;
            }
            let order = by_id
                .get(id)
                .ok_or(BookError::Inconsistent("seeded entry has no order"))?;
            if order.tick != tick || usize::from(order.seq_id) != index + 1 {
                return Err(BookError::Inconsistent(
                    "seeded order's tick or seq_id is not its entry's",
                ));
            }
            if order.filled_steps >= order.size_steps {
                return Err(BookError::Inconsistent("seeded order has no queued steps"));
            }
            if self.orders.contains_key(id) {
                return Err(BookError::Inconsistent("seeded order id is already held"));
            }
        }
        if self.levels.insert(tick, level).is_some() {
            return Err(BookError::Inconsistent("seeded level is already held"));
        }
        self.orders.extend(by_id);
        Ok(())
    }

    /// `L` of a tick; 0 when the book holds no such level.
    pub fn live_frontier(&self, tick: u32) -> u64 {
        self.level(tick).map_or(0, Level::live_frontier)
    }

    /// The order's weight if it is live. A tombstone and an id the book does not hold weigh nothing.
    fn weight(&self, id: u64) -> u64 {
        self.orders.get(&id).map_or(0, |o| u64::from(o.queued()))
    }

    /// Sum of the weights in front of `order` in its level: `P` of Q§1.9.
    fn prefix(&self, order: &Order) -> u64 {
        self.level(order.tick).map_or(0, |level| {
            level
                .entries
                .iter()
                .take(usize::from(order.seq_id).saturating_sub(1))
                .map(|id| self.weight(*id))
                .sum()
        })
    }

    /// Steps of the order that takers consumed: `overlap(L, P, queued)`.
    pub fn claimable_steps(&self, id: RestingOrderId) -> Option<u32> {
        let order = self.order(id)?;
        Some(overlap(
            self.live_frontier(order.tick),
            self.prefix(order),
            order.queued(),
        ))
    }

    /// Steps of the order still open to takers: `queued - claimable`.
    pub fn open_steps(&self, id: RestingOrderId) -> Option<u32> {
        Some(self.order(id)?.queued() - self.claimable_steps(id)?)
    }

    /// Matched steps not yet dispatched as chunks: `sat(claimable - claimed)`.
    pub fn pending_steps(&self, id: RestingOrderId) -> Option<u32> {
        Some(
            self.claimable_steps(id)?
                .saturating_sub(self.order(id)?.claimed),
        )
    }

    /// Sum of the weights of a level's live entries.
    fn weight_sum(&self, level: &Level) -> u64 {
        level.entries.iter().map(|id| self.weight(*id)).sum()
    }

    /// Steps of a level still open to takers: `sat(sum(queued) - L)`.
    pub fn open_depth(&self, tick: u32) -> u64 {
        self.level(tick).map_or(0, |level| {
            self.weight_sum(level).saturating_sub(level.live_frontier())
        })
    }
}
