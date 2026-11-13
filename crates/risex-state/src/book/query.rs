//! Read-only questions to the book: the boundary of a flipping taker level (Q§3) and a user's projected
//! chunks (Q§4.1).

use super::{Book, BookError, Order, weight};
use crate::ids::{RestingOrderId, Side};

/// Order slots of one user per side of a book: the slot is seven bits of the order id.
const SLOTS: u8 = 128;

impl Book {
    /// The user's resting size on one side, in steps: what is still open to takers of every order they
    /// hold there, reduce-only orders included (M§4.6). Looks up the user's slots, not every order.
    pub fn resting_steps(&self, user: u32, side: Side) -> u64 {
        (0..SLOTS)
            .filter_map(|slot| self.open_steps(RestingOrderId::new(side, user, slot)))
            .map(u64::from)
            .sum()
    }

    /// Whether [`Self::resting_steps`] is not zero, without summing: stops at the first order with size
    /// open. The reducer asks this for every resting placement.
    pub fn has_resting(&self, user: u32, side: Side) -> bool {
        (0..SLOTS).any(|slot| {
            self.open_steps(RestingOrderId::new(side, user, slot))
                .is_some_and(|steps| steps != 0)
        })
    }

    /// The user's resting orders, both sides: a lookup per slot, no scan of the book.
    pub fn user_orders(&self, user: u32) -> impl Iterator<Item = (RestingOrderId, &Order)> + '_ {
        [Side::Buy, Side::Sell].into_iter().flat_map(move |side| {
            (0..SLOTS).filter_map(move |slot| {
                let id = RestingOrderId::new(side, user, slot);
                self.order(id).map(|order| (id, order))
            })
        })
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
        // shortcut: runs the whole walk on a copy of the book, the simplest form that is the walk by
        // construction; scan only the dirty ticks as the contract does if this is ever on a hot path.
        let mut book = self.clone();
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

    /// The chunks a complete settlement would dispatch for `user`, in dispatch order:
    /// `getProjectedFillChunksV2`.
    pub fn projected_chunks(&self, user: u32) -> Result<Vec<ProjectedChunk>, BookError> {
        let fills = self.projected_fills()?;
        Ok(fills
            .into_iter()
            .filter(|(maker, _)| maker.owner() == user)
            .map(|(_, chunk)| chunk)
            .collect())
    }
}
