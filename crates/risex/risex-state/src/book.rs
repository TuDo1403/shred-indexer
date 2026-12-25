//! One market's order-book queue as contracts v0.1.30 to v0.1.32 store it: per tick a FIFO of resting orders, the
//! counters that say how far takers consumed it, and the fill segments not yet settled.
//!
//! Every rule follows `docs/research/2026-11-order-book-queue.md` (cited as Q§x). All arithmetic is in size
//! steps. A taker fill writes nothing per maker: which order was filled is derived from FIFO prefix sums
//! against the level's live frontier (Q§1.9).

pub(crate) mod event;
mod orders;
mod query;
mod settle;
mod totals;

use crate::derived::Derived;
use orders::Orders;
use query::ByMaker;
pub use query::ProjectedChunk;
pub use settle::Chunk;
use totals::ByUser;
pub use totals::{Contribution, RestingTotals, contribution};

use crate::{ids::RestingOrderId, sol::LibStepMath::saturatingSub, touched::Report};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

use crate::HashMap;

/// The longest a level's entry array may grow before it is compacted (Q§2.1).
pub const MAX_SEQ_ID: usize = 32_768;

/// Why the mirror cannot follow the contract. After any of these the book is unusable.
#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
pub enum BookError {
    /// A seed or an event contradicts an invariant of the model.
    #[error("order book inconsistent: {0}")]
    Inconsistent(&'static str),
    /// A taker took more steps at a level than the mirror has open there.
    #[error("take of {steps} steps at tick {tick} exceeds the open depth {depth}")]
    TakeExceedsDepth {
        /// The level.
        tick: u32,
        /// Steps the event took.
        steps: u32,
        /// Open steps the mirror holds.
        depth: u64,
    },
    /// `ReduceOnlyOrderAdjusted.oldOpenSteps` is not the mirror's open steps of that order.
    #[error("order {id:?} has {mirrored} open steps, the event says {event}")]
    OpenStepsMismatch {
        /// The adjusted order.
        id: RestingOrderId,
        /// Open steps the mirror holds.
        mirrored: u32,
        /// `oldOpenSteps` of the event.
        event: u32,
    },
    /// An `OnSettleMakerChunk` is not the chunk the walk dispatches next.
    #[error("maker chunk {event:?} is not the predicted {predicted:?}")]
    ChunkMismatch {
        /// The mirror's next chunk; `None` when it has nothing pending.
        predicted: Option<Chunk>,
        /// The event's chunk.
        event: Chunk,
    },
    /// The counters of a `SettlementProgressed` cannot be reached by the walk's silent operations.
    #[error(
        "settlement call finalized {event_finalized} orders and completed {event_completed} segments, \
         the walk stops at {finalized} and {completed}"
    )]
    ProgressMismatch {
        /// Orders the mirror finalized in this call before it could go no further.
        finalized: u32,
        /// Segments the mirror completed in this call.
        completed: u32,
        /// `finalizedOrders` of the event.
        event_finalized: u32,
        /// `completedSegments` of the event.
        event_completed: u32,
    },
    /// A `CancelOrder` names a resting order the mirror does not hold. The contract cancels only an order
    /// that exists, except right after a reduce-only adjustment removed it (Q§2.3): the mirror lost one.
    #[error("cancel of order {id:?}, which the mirror does not hold")]
    UnknownCancel {
        /// The cancelled order.
        id: RestingOrderId,
    },
    /// An entry whose metadata has `sizeSteps == 0`, left by code older than v0.1.30 (Q§2.8). Not ported.
    #[error("legacy entry at tick {tick}, index {index}")]
    LegacyEntry {
        /// The level.
        tick: u32,
        /// 0-based index in the level's entries.
        index: usize,
    },
}

/// What a cancel did with the order (Q§2.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cancelled {
    /// The book holds no order with that id: nothing changed.
    Unknown,
    /// The order keeps its entry and slot until its matched steps are claimed.
    Retained,
    /// The order left the book and its slot is free.
    Removed,
}

/// One resting order's metadata (Q§1.5). `claimed` is the decoded value, not the stored plus-one.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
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
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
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
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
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
        saturatingSub(self.claimable, self.settled)
    }
}

/// The order's weight if it is live. A tombstone and an id the book does not hold weigh nothing.
fn weight(orders: &HashMap<u64, Order>, id: u64) -> u64 {
    orders.get(&id).map_or(0, |o| u64::from(o.queued()))
}

/// Sum of the weights of a level's live entries.
fn weight_sum(orders: &HashMap<u64, Order>, level: &Level) -> u64 {
    level.entries.iter().map(|id| weight(orders, *id)).sum()
}

/// `trimTrailingTombstonesViaTree`: the array ends at its last entry with weight. A level with no weight is
/// left alone (the reset handles it).
fn trim(orders: &HashMap<u64, Order>, level: &mut Level) {
    if let Some(last) = level
        .entries
        .iter()
        .rposition(|id| weight(orders, *id) != 0)
    {
        level.entries.truncate(last + 1);
    }
}

/// One market's book.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Book {
    step_size: u64,
    step_price: u64,
    next_match_seq: u32,
    levels: BTreeMap<u32, Level>,
    orders: Orders,
    /// Orders finalized and segments completed by the settlement walk since the last
    /// `SettlementProgressed`: the running totals of the current cleaner call.
    pub(crate) call_finalized: u32,
    pub(crate) call_completed: u32,
    /// Owners of the orders the mutations since the last [`Book::take_noted`] changed, while the reducer
    /// asked for them. Not state: not encoded, not compared, not cloned.
    #[serde(skip)]
    noted: Report<Vec<u32>>,
    /// Each maker's pending fills, derived from the pending levels (`query.rs`), and each user's running totals
    /// of resting steps and notional (`totals.rs`). Not state: not encoded, not compared, not cloned.
    #[serde(skip)]
    pending: Derived<ByMaker>,
    #[serde(skip)]
    totals: Derived<ByUser>,
}

impl Book {
    /// An empty book on this grid whose last assigned match sequence is `next_match_seq`.
    pub fn new(step_size: u64, step_price: u64, next_match_seq: u32) -> Self {
        Self {
            step_size,
            step_price,
            next_match_seq,
            levels: BTreeMap::new(),
            orders: Orders::default(),
            call_finalized: 0,
            call_completed: 0,
            noted: Report::default(),
            pending: Derived::default(),
            totals: Derived::default(),
        }
    }

    // A change of a level that has a pending segment, or of one of its orders, can alter what the settlement
    // walk dispatches: the view of pending fills is dropped (`self.pending.forget()`). A level with no
    // pending segment takes no part in the walk (`next_operation` looks at nothing else), so a change there
    // leaves the view right. Each mutator checks this where it already holds the level.

    /// Turns the noting of owners on or off for the mutations that follow.
    pub(crate) const fn report(&mut self, on: bool) {
        self.noted.on = on;
    }

    /// Removes and returns the owners noted since the last call. The buffer stays, so that noting does not
    /// allocate once it has grown.
    pub(crate) fn drain_noted(&mut self) -> std::vec::Drain<'_, u32> {
        self.noted.lists.drain(..)
    }

    /// Notes the owner of an order the mutation in progress changed: its resting size, its claimed steps, or
    /// its presence. May repeat.
    fn note(&mut self, id: u64) {
        if self.noted.on {
            self.noted.lists.push(RestingOrderId(id).owner());
        }
    }

    /// Base WAD per size step.
    pub const fn step_size(&self) -> u64 {
        self.step_size
    }

    /// Quote WAD per price tick.
    pub const fn step_price(&self) -> u64 {
        self.step_price
    }

    /// The last match sequence assigned to a fill segment.
    pub const fn next_match_seq(&self) -> u32 {
        self.next_match_seq
    }

    /// Every level the book holds, by ascending tick.
    pub fn levels(&self) -> impl Iterator<Item = (u32, &Level)> {
        self.levels.iter().map(|(tick, level)| (*tick, level))
    }

    /// Every order the book holds, in no particular order.
    pub fn orders(&self) -> impl Iterator<Item = (RestingOrderId, &Order)> {
        self.orders
            .iter()
            .map(|(id, order)| (RestingOrderId(*id), order))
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
    ///
    /// A limit: a `segment_offset` equal to the head segment's size is accepted, and only one past it is
    /// refused. That leaves a head segment with no step left to walk; the seed does not check that the
    /// contract can be in that state, so an importer that reads one has read it from storage as it is.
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
            if order.size_steps == 0 {
                return Err(BookError::LegacyEntry { tick, index });
            }
            if order.filled_steps >= order.size_steps {
                return Err(BookError::Inconsistent("seeded order has no queued steps"));
            }
            if order.claimed > order.queued() {
                return Err(BookError::Inconsistent(
                    "seeded order claimed more than it has queued",
                ));
            }
            if self.orders.contains_key(id) {
                return Err(BookError::Inconsistent("seeded order id is already held"));
            }
        }
        // The walk subtracts the offset from the head segment's size.
        if level.segment_offset > level.segments.front().map_or(0, |s| s.size_steps) {
            return Err(BookError::Inconsistent(
                "seeded segment offset is past the head segment",
            ));
        }
        self.pending.forget();
        self.totals.forget();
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

    /// Sum of the weights in front of `order` in its level: `P` of Q§1.9.
    fn prefix(&self, order: &Order) -> u64 {
        self.level(order.tick).map_or(0, |level| {
            level
                .entries
                .iter()
                .take(usize::from(order.seq_id).saturating_sub(1))
                .map(|id| weight(&self.orders, *id))
                .sum()
        })
    }

    fn claimable_of(&self, order: &Order) -> u32 {
        let frontier = self.live_frontier(order.tick);
        // Nothing taken in the level: finding what lies in front of the order is a scan, and not needed.
        if frontier == 0 {
            return 0;
        }
        totals::claimable(frontier, self.prefix(order), order.queued())
    }

    /// Steps of the order that takers consumed: `overlap(L, P, queued)`.
    pub fn claimable_steps(&self, id: RestingOrderId) -> Option<u32> {
        self.order(id).map(|o| self.claimable_of(o))
    }

    /// Steps of the order still open to takers: `queued - claimable`.
    pub fn open_steps(&self, id: RestingOrderId) -> Option<u32> {
        self.order(id).map(|o| o.queued() - self.claimable_of(o))
    }

    /// Matched steps not yet dispatched as chunks: `sat(claimable - claimed)`.
    pub fn pending_steps(&self, id: RestingOrderId) -> Option<u32> {
        self.order(id)
            .map(|o| self.claimable_of(o).saturating_sub(o.claimed))
    }

    /// Steps of a level still open to takers: `sat(sum(queued) - L)`.
    pub fn open_depth(&self, tick: u32) -> u64 {
        self.level(tick).map_or(0, |level| {
            weight_sum(&self.orders, level).saturating_sub(level.live_frontier())
        })
    }

    /// A new resting order, appended to its level (Q§2.1): trailing tombstones are trimmed first, and a
    /// full array is compacted. `filled_steps` are the steps the placement took before it rested.
    ///
    /// @sol src/libraries/order-book/price-level-queue/LibPriceLevelQueue.sol:550 add
    /// @sol src/libraries/order-book/price-level-queue/LibPriceLevelCompaction.sol:37 tryMakeRoom
    /// @sol src/libraries/order-book/price-level-queue/LibPriceLevelCompaction.sol:57 trimTrailingTombstonesViaTree
    pub fn rest(
        &mut self,
        id: RestingOrderId,
        size_steps: u32,
        filled_steps: u32,
        tick: u32,
        fee_ppm: i16,
        reduce_only: bool,
    ) -> Result<(), BookError> {
        if filled_steps >= size_steps {
            return Err(BookError::Inconsistent("rested order has no queued steps"));
        }
        if self.orders.contains_key(&id.0) {
            return Err(BookError::Inconsistent("rested order id is already held"));
        }
        let live = |level: &Level| level.entries.iter().filter(|id| **id != 0).count();
        // A level full of live orders reverts the placement, so no event can ask for it.
        if self
            .level(tick)
            .is_some_and(|level| live(level) >= MAX_SEQ_ID)
        {
            return Err(BookError::Inconsistent("rest on a full level"));
        }
        let level = self.levels.entry(tick).or_default();
        if !level.segments.is_empty() {
            self.pending.forget();
        }
        if level.entries.last() == Some(&0) {
            trim(&self.orders, level);
        }
        if level.entries.len() >= MAX_SEQ_ID {
            // `tryMakeRoom`: trim again, then move the live entries down in order.
            trim(&self.orders, level);
            if level.entries.len() >= MAX_SEQ_ID {
                level.entries.retain(|id| *id != 0);
                for (index, id) in level.entries.iter().enumerate() {
                    if let Some(order) = self.orders.get_mut(id) {
                        order.seq_id = (index + 1) as u16;
                    }
                }
            }
        }
        level.entries.push(id.0);
        let order = Order {
            size_steps,
            filled_steps,
            claimed: 0,
            fee_ppm,
            tick,
            // At most MAX_SEQ_ID, which fits.
            seq_id: level.entries.len() as u16,
            reduce_only,
        };
        self.orders.insert(id.0, order);
        self.note(id.0);
        if self.totals.is_built() {
            let open = self.open_steps(id).unwrap_or(0);
            self.totals_add(id, &order, open);
        }
        Ok(())
    }

    /// One level visit of a taker (Q§2.2): the frontier moves over the next `steps` steps of the FIFO and one
    /// segment is appended. No order is touched. Returns the segment's match sequence.
    pub fn take(&mut self, tick: u32, steps: u32, funding: i128) -> Result<u32, BookError> {
        let depth = self.open_depth(tick);
        if steps == 0 {
            return Err(BookError::Inconsistent("take of zero steps"));
        }
        let (Some(level), true) = (self.levels.get_mut(&tick), u64::from(steps) <= depth) else {
            return Err(BookError::TakeExceedsDepth { tick, steps, depth });
        };
        let match_seq = self
            .next_match_seq
            .checked_add(1)
            .ok_or(BookError::Inconsistent("match sequence overflow"))?;
        self.next_match_seq = match_seq;
        // No order is written, but every order whose queued steps lie in the steps claimed now has a new
        // pending fill: its owner's projected position changes, and no event names that owner. The same orders
        // are the ones whose open steps change, and so their owners' running totals.
        if self.noted.on || self.totals.is_built() {
            let from = level.live_frontier();
            let to = from + u64::from(steps);
            let (step_size, step_price) = (self.step_size, self.step_price);
            let mut prefix = 0;
            for id in &level.entries {
                let end = prefix + weight(&self.orders, *id);
                if end > prefix && end > from && prefix < to {
                    let maker = RestingOrderId(*id);
                    if self.noted.on {
                        self.noted.lists.push(maker.owner());
                    }
                    if let (Some(by_user), Some(order)) =
                        (self.totals.built_mut(), self.orders.get(id))
                    {
                        let queued = order.queued();
                        let before = queued - totals::claimable(from, prefix, queued);
                        let after = queued - totals::claimable(to, prefix, queued);
                        let drop = contribution(step_size, step_price, maker, order, before);
                        totals::apply(by_user, maker.owner(), drop, false);
                        let keep = contribution(step_size, step_price, maker, order, after);
                        totals::apply(by_user, maker.owner(), keep, true);
                    }
                }
                prefix = end;
            }
        }
        level.claimable += u64::from(steps);
        level.segments.push_back(Segment {
            size_steps: steps,
            match_seq,
            funding,
            taker_fee_ppm: None,
        });
        self.pending.forget();
        Ok(match_seq)
    }

    /// The taker's composite fee rate of a pending segment, known only at the placement's `PlaceOrder`.
    pub fn set_taker_fee(
        &mut self,
        tick: u32,
        match_seq: u32,
        fee_ppm: i16,
    ) -> Result<(), BookError> {
        let segment = self
            .levels
            .get_mut(&tick)
            .and_then(|level| level.segments.iter_mut().find(|s| s.match_seq == match_seq))
            .ok_or(BookError::Inconsistent(
                "taker fee for a segment that is not pending",
            ))?;
        // Not in a projected chunk: the pending view stays.
        segment.taker_fee_ppm = Some(fee_ppm);
        Ok(())
    }

    /// A cancel (Q§2.3): the open part is dropped, then the order is retained for its unclaimed matched
    /// steps or removed.
    ///
    /// @sol src/libraries/order-book/LibOrderRemoval.sol:34 remove
    pub fn cancel(&mut self, id: RestingOrderId) -> Result<Cancelled, BookError> {
        self.cancel_open(id).map(|(cancelled, _)| cancelled)
    }

    /// [`Self::cancel`], and the open steps the cancel dropped: 0 when the book held no such order.
    pub(crate) fn cancel_open(
        &mut self,
        id: RestingOrderId,
    ) -> Result<(Cancelled, u32), BookError> {
        let Some(open) = self.open_steps(id) else {
            return Ok((Cancelled::Unknown, 0));
        };
        // The cancel drops every open step: the order's open steps are zero after it, whether it stays for its
        // matched steps or goes (see `totals.rs`).
        if open != 0
            && self.totals.is_built()
            && let Some(order) = self.orders.get(&id.0).copied()
        {
            self.totals_sub(id, &order, open);
        }
        if let Some(order) = self.orders.get_mut(&id.0) {
            if self
                .levels
                .get(&order.tick)
                .is_some_and(|level| !level.segments.is_empty())
            {
                self.pending.forget();
            }
            // A cancel raises `filledSteps`; the order's weight becomes its matched part.
            order.filled_steps =
                order
                    .filled_steps
                    .checked_add(open)
                    .ok_or(BookError::Inconsistent(
                        "cancel raises the filled steps past the range",
                    ))?;
        }
        self.note(id.0);
        Ok((self.finalize_or_retain(id)?, open))
    }

    /// `ReduceOnlyOrderAdjusted` (Q§2.4): the order's size shrinks by the open steps it lost, then it is
    /// retained or removed as after a cancel.
    pub fn reduce_only_adjust(
        &mut self,
        id: RestingOrderId,
        old_open: u32,
        new_open: u32,
    ) -> Result<Cancelled, BookError> {
        let mirrored = self.open_steps(id).ok_or(BookError::Inconsistent(
            "reduce-only adjustment of an order the book does not hold",
        ))?;
        if mirrored != old_open {
            return Err(BookError::OpenStepsMismatch {
                id,
                mirrored,
                event: old_open,
            });
        }
        if new_open > old_open {
            return Err(BookError::Inconsistent(
                "reduce-only adjustment raises the open steps",
            ));
        }
        if self.totals.is_built()
            && let Some(order) = self.orders.get(&id.0).copied()
        {
            self.totals_sub(id, &order, old_open);
            self.totals_add(id, &order, new_open);
        }
        if let Some(order) = self.orders.get_mut(&id.0) {
            if self
                .levels
                .get(&order.tick)
                .is_some_and(|level| !level.segments.is_empty())
            {
                self.pending.forget();
            }
            order.size_steps = order.size_steps.checked_sub(old_open - new_open).ok_or(
                BookError::Inconsistent("reduce-only adjustment shrinks the order below zero"),
            )?;
        }
        self.note(id.0);
        self.finalize_or_retain(id)
    }

    /// An order with unclaimed matched steps stays; any other leaves the FIFO now, and up to 16 fully
    /// claimed heads behind it are finalized with it.
    ///
    /// @sol src/libraries/order-book/LibOrderRemoval.sol:85 finalizeOrRetain
    fn finalize_or_retain(&mut self, id: RestingOrderId) -> Result<Cancelled, BookError> {
        let broken = BookError::Inconsistent("order has no entry in its level");
        let order = *self.orders.get(&id.0).ok_or(broken)?;
        let queued = order.queued();
        if queued != 0 && order.claimed < queued {
            return Ok(Cancelled::Retained);
        }
        // Its two callers dropped the view of pending fills before they changed the order.
        let index = usize::from(order.seq_id).wrapping_sub(1);
        let level = self.levels.get_mut(&order.tick).ok_or(broken)?;
        let entry = level
            .entries
            .get_mut(index)
            .filter(|e| **e == id.0)
            .ok_or(broken)?;
        *entry = 0;
        // Fully claimed and not yet finalized: its steps are retired here.
        level.settled += u64::from(queued);
        self.orders.remove(&id.0);
        if index + 1 == level.entries.len() {
            trim(&self.orders, level);
        }
        self.reset_if_empty(order.tick);
        for _ in 0..16 {
            match self.head(order.tick) {
                Some((_, head)) if head.queued() == head.claimed => self.finalize_head(&head)?,
                _ => break,
            }
        }
        Ok(Cancelled::Removed)
    }

    /// The first order of a level with weight, and its raw id.
    fn head(&self, tick: u32) -> Option<(u64, Order)> {
        self.level(tick)?.entries.iter().find_map(|id| {
            let order = self.orders.get(id).filter(|o| o.queued() != 0)?;
            Some((*id, *order))
        })
    }

    /// Finalization of a fully claimed head (Q§2.6): its steps are retired, its entry becomes a tombstone
    /// and its slot is free. The array is not trimmed here.
    fn finalize_head(&mut self, head: &Order) -> Result<(), BookError> {
        let broken = BookError::Inconsistent("head order has no entry in its level");
        let level = self.levels.get_mut(&head.tick).ok_or(broken)?;
        if !level.segments.is_empty() {
            self.pending.forget();
        }
        let entry = level
            .entries
            .get_mut(usize::from(head.seq_id).wrapping_sub(1))
            .ok_or(broken)?;
        let finalized = *entry;
        self.orders.remove(entry);
        *entry = 0;
        // A head is fully claimed and adds nothing to the totals; if it did, they would be told.
        let open = head.queued() - totals::claimable(level.live_frontier(), 0, head.queued());
        if let Some(by_user) = self.totals.built_mut() {
            let id = RestingOrderId(finalized);
            let leaves = contribution(self.step_size, self.step_price, id, head, open);
            totals::apply(by_user, id.owner(), leaves, false);
        }
        level.settled += u64::from(head.queued());
        self.note(finalized);
        self.reset_if_empty(head.tick);
        Ok(())
    }

    /// `clearTickLevelIfEmpty` (Q§2.8): a level with no weight and no live entry is dropped, counters and
    /// segment cursors with it.
    fn reset_if_empty(&mut self, tick: u32) {
        if self.level(tick).is_some_and(|level| {
            weight_sum(&self.orders, level) == 0 && level.entries.iter().all(|id| *id == 0)
        }) {
            self.levels.remove(&tick);
        }
    }
}
