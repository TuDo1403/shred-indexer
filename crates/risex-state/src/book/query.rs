//! Read-only questions to the book: the boundary of a flipping taker level (Q§3).

use super::{Book, BookError, weight};
use crate::ids::{RestingOrderId, Side};

impl Book {
    /// `getCurrentFillBoundary`: the three runs of the level's tail segment around the maker that holds
    /// `trigger_step` (1-based within the segment), as `(before, maker, after)` in steps, and that maker's
    /// side. Call right after the [`Book::take`] that appended the segment.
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
