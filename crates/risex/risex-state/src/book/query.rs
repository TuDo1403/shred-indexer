//! Read-only questions to the book: the boundary of a flipping taker level (Q§3) and a user's projected
//! chunks (Q§4.1).

use super::{Book, BookError, Level, Order, Orders, weight};
use crate::ids::{RestingOrderId, Side};
use std::collections::BTreeMap;

/// Each maker's pending fills: what the settlement walk would dispatch, grouped by the owner of each chunk's
/// maker, in dispatch order; or the error the walk stopped at.
pub(super) type ByMaker = Result<crate::HashMap<u32, Vec<ProjectedChunk>>, BookError>;

impl Book {
    /// The user's resting size on one side, in steps: what is still open to takers of every order they
    /// hold there, reduce-only orders included (M§4.6). Looks at the user's orders, not every order.
    pub fn resting_steps(&self, user: u32, side: Side) -> u64 {
        self.user_orders(user)
            .filter(|(id, _)| id.side() == side)
            .filter_map(|(id, _)| self.open_steps(id))
            .map(u64::from)
            .sum()
    }

    /// Whether [`Self::resting_steps`] is not zero, without summing: stops at the first order with size
    /// open. The reducer asks this for every resting placement.
    pub fn has_resting(&self, user: u32, side: Side) -> bool {
        self.user_orders(user)
            .any(|(id, _)| id.side() == side && self.open_steps(id).is_some_and(|steps| steps != 0))
    }

    /// The user's resting orders, both sides, in no particular order: from an index, no scan of the book and
    /// no probe of the user's slots.
    pub fn user_orders(&self, user: u32) -> impl Iterator<Item = (RestingOrderId, &Order)> + '_ {
        self.orders
            .ids_of(user)
            .iter()
            .filter_map(|id| Some((RestingOrderId(*id), self.orders.get(id)?)))
    }

    /// Whether the user holds any order here, whatever its size: one lookup.
    pub fn has_orders(&self, user: u32) -> bool {
        !self.orders.ids_of(user).is_empty()
    }

    /// The owner of every resting order, once per order.
    pub(crate) fn owners(&self) -> impl Iterator<Item = u32> + '_ {
        self.orders.keys().map(|id| RestingOrderId(*id).owner())
    }

    /// The three runs of the level's tail segment around the maker that holds
    /// `trigger_step` (1-based within the segment), as `(before, maker, after)` in steps, and that maker's
    /// side. Call right after the [`Book::take`] that appended the segment.
    ///
    /// @sol src/protocols/order-book/extensions/OrderBookViews.sol:58 getCurrentFillBoundary
    /// @sol src/protocols/order-book/extensions/OrderBookViews.sol:78 `_computeCurrentFillBoundary`
    /// @sol src/protocols/order-book/extensions/OrderBookViews.sol:119 `_quoteCurrentFillBoundary`
    pub fn fill_boundary(
        &self,
        tick: u32,
        trigger_step: u32,
    ) -> Result<(u32, u32, u32, Side), BookError> {
        let level = self.level(tick);
        let segment = level
            .and_then(|level| level.segments.back())
            .filter(|segment| (1..=segment.size_steps).contains(&trigger_step))
            .ok_or(BookError::Inconsistent(
                "fill boundary outside the level's tail segment",
            ))?;
        let net_end = level.map_or(0, super::Level::live_frontier);
        let net_start =
            net_end
                .checked_sub(u64::from(segment.size_steps))
                .ok_or(BookError::Inconsistent(
                    "tail segment is larger than the live frontier",
                ))?;
        let target = net_start + u64::from(trigger_step);

        // The boundary maker is the first order whose cumulative weight reaches the target. Weights are
        // `queued`, so a maker with claimed steps counts in full.
        let mut prefix = 0;
        for id in level.map_or(&[][..], |level| &level.entries) {
            let end = prefix + weight(&self.orders, *id);
            if end > prefix && end >= target {
                let slice_start = prefix.max(net_start);
                let slice_end = end.min(net_end);
                // Each run lies inside the segment, whose size is a `u32`.
                return Ok((
                    (slice_start - net_start) as u32,
                    (slice_end - slice_start) as u32,
                    (net_end - slice_end) as u32,
                    RestingOrderId(*id).side(),
                ));
            }
            prefix = end;
        }
        Err(BookError::Inconsistent(
            "trigger step lies beyond the level's orders",
        ))
    }
}

/// One chunk a complete settlement would dispatch to a user's order (Q§4.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProjectedChunk {
    /// Side of the maker order.
    pub side: Side,
    /// Its level.
    pub tick: u32,
    /// Steps of the chunk.
    pub steps: u32,
    /// The funding snapshot of the segment the chunk lies in.
    pub funding: i128,
    /// The order's composite maker rate, parts per million.
    pub fee_ppm: i16,
    /// Match sequence of that segment: the dispatch order over the whole book.
    pub match_seq: u32,
}

impl Book {
    /// Every chunk a complete settlement would dispatch, with its maker, in dispatch order, without
    /// changing the book.
    pub fn projected_fills(&self) -> Result<Vec<(RestingOrderId, ProjectedChunk)>, BookError> {
        // The walk runs on a copy, so that it is the walk by construction. Only a level with a pending
        // segment takes part in it (`next_operation` looks at nothing else), so only those are copied, with
        // their orders: the cost follows the pending fills, not the size of the book.
        let Some(mut book) = self.pending_copy() else {
            return Ok(Vec::new());
        };
        let mut fills = Vec::new();
        while let Some((chunk, match_seq)) = book.next_chunk_of_segment()? {
            book.apply_chunk(&chunk);
            let projected = ProjectedChunk {
                side: chunk.maker.side(),
                tick: chunk.tick,
                steps: chunk.steps,
                funding: chunk.funding,
                fee_ppm: chunk.fee_ppm,
                match_seq,
            };
            fills.push((chunk.maker, projected));
        }
        Ok(fills)
    }

    /// A book of the levels that have a pending segment and the orders in them, or `None` when no level has
    /// one. What the settlement walk reads and writes is all in it.
    fn pending_copy(&self) -> Option<Self> {
        let levels: BTreeMap<u32, Level> = self
            .levels
            .iter()
            .filter(|(_, level)| !level.segments.is_empty())
            .map(|(tick, level)| (*tick, level.clone()))
            .collect();
        if levels.is_empty() {
            return None;
        }
        let mut orders = crate::HashMap::default();
        for id in levels.values().flat_map(|level| &level.entries) {
            if let Some(order) = self.orders.get(id) {
                orders.insert(*id, *order);
            }
        }
        Some(Self {
            levels,
            orders: Orders::without_index(orders),
            ..Self::new(self.step_size, self.step_price, self.next_match_seq)
        })
    }

    /// The chunks a complete settlement would dispatch for `user`, in dispatch order:
    /// `getProjectedFillChunksV2`. From the book's view of its pending fills by maker, built from
    /// the levels that have a pending segment and the orders in them and dropped by every change of such a level
    /// or of one of its orders (see `Book::pending`): a lookup while nothing that is pending has changed, equal to
    /// [`Self::projected_chunks_from_scratch`] always.
    pub fn projected_chunks(&self, user: u32) -> Result<Vec<ProjectedChunk>, BookError> {
        self.projected_chunks_in(user).map(<[_]>::to_vec)
    }

    ///
    /// The view is dropped and rebuilt, not kept right by each change as the order totals are. A chunk's place
    /// in the dispatch order depends on the whole walk (it takes steps from each segment of a level in FIFO
    /// order, across makers), so one changed order or segment can move other makers' chunks, and keeping the
    /// view right would be running the walk. A rebuild runs it once over the levels that have a pending
    /// segment, and a book nobody asks pays nothing.
    ///
    /// [`Self::projected_chunks`] borrowed from the view: no copy of the chunks, `&[]` for a user with none.
    pub fn projected_chunks_in(&self, user: u32) -> Result<&[ProjectedChunk], BookError> {
        match self.pending.get_or_build(|| {
            let mut by_maker: crate::HashMap<u32, Vec<ProjectedChunk>> = crate::HashMap::default();
            for (maker, chunk) in self.projected_fills()? {
                by_maker.entry(maker.owner()).or_default().push(chunk);
            }
            Ok(by_maker)
        }) {
            Ok(by_maker) => Ok(by_maker.get(&user).map_or(&[][..], Vec::as_slice)),
            Err(error) => Err(*error),
        }
    }

    /// [`Self::projected_chunks`] by the walk of a copy of the pending levels, every time: what the view
    /// must equal, kept as the reference for the tests and the audit tools.
    pub fn projected_chunks_from_scratch(
        &self,
        user: u32,
    ) -> Result<Vec<ProjectedChunk>, BookError> {
        let fills = self.projected_fills()?;
        Ok(fills
            .into_iter()
            .filter(|(maker, _)| maker.owner() == user)
            .map(|(_, chunk)| chunk)
            .collect())
    }

    /// How many times the view of pending fills was built since this book was made or cloned.
    pub fn pending_view_builds(&self) -> u32 {
        self.pending.builds()
    }
}
