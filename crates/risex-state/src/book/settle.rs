//! The settlement walk (Q§2.6, Q§2.7).
//!
//! A cleaner call's budgets and target user are in no event. But every call runs a prefix of one
//! deterministic sequence of operations on the book: finalize a head, dispatch a chunk, advance a segment.
//! Only the chunks are events, so the silent operations are applied lazily: before a chunk, those that must
//! precede it; at `SettlementProgressed`, those after the last chunk, as many as the event's counters say.

use super::{Book, BookError, Order};
use crate::ids::RestingOrderId;

/// One `OnSettleMakerChunk`, in steps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chunk {
    /// The maker order.
    pub maker: RestingOrderId,
    /// Its level.
    pub tick: u32,
    /// Steps claimed by this chunk.
    pub steps: u32,
    /// The funding snapshot of the segment the chunk lies in.
    pub funding: i128,
    /// The maker's composite rate, parts per million. Not in the event: always the mirror's.
    pub fee_ppm: i16,
    /// The order has no queued step left unclaimed after this chunk.
    pub fully_claimed: bool,
}

/// The next operation of the walk, on the level whose head segment is the book's earliest.
enum Operation {
    /// No level has a pending segment.
    Idle,
    /// The head maker's unclaimed matched steps inside the head segment.
    Chunk(Chunk, u32),
    /// The head order is fully claimed.
    Finalize(Order),
    /// The head segment is fully dispatched, or no order is left to receive it.
    Advance(u32),
    /// The head segment is fully dispatched and its last maker fully claimed: one step in the contract,
    /// because a call that may not finalize stops before both.
    FinalizeAndAdvance(Order),
}

impl Book {
    fn next_operation(&self) -> Result<Operation, BookError> {
        // shortcut: scans every level for the earliest head segment; index the dirty levels by match
        // sequence if a profile ever shows this.
        let Some((_, tick, level, segment)) = self
            .levels
            .iter()
            .filter_map(|(tick, level)| {
                let segment = level.segments.front()?;
                Some((segment.match_seq, *tick, level, segment))
            })
            .min_by_key(|(match_seq, ..)| *match_seq)
        else {
            return Ok(Operation::Idle);
        };
        let head = self.head(tick);
        let finalizable = |order: &Order| order.queued() == order.claimed;
        if level.segment_offset == segment.size_steps {
            return Ok(match head {
                Some((_, order)) if finalizable(&order) => Operation::FinalizeAndAdvance(order),
                _ => Operation::Advance(tick),
            });
        }
        let Some((id, order)) = head else {
            return Ok(Operation::Advance(tick));
        };
        if finalizable(&order) {
            return Ok(Operation::Finalize(order));
        }
        // The head's prefix is 0, so its claimable steps are `min(L, queued)`.
        let claimable = level.live_frontier().min(u64::from(order.queued())) as u32;
        let steps =
            claimable.saturating_sub(order.claimed).min(
                segment.size_steps.checked_sub(level.segment_offset).ok_or(
                    BookError::Inconsistent("segment offset is past the head segment"),
                )?,
            );
        if steps == 0 {
            return Err(BookError::Inconsistent(
                "head order has nothing pending in the head segment",
            ));
        }
        let chunk = Chunk {
            maker: RestingOrderId(id),
            tick,
            steps,
            funding: segment.funding,
            fee_ppm: order.fee_ppm,
            fully_claimed: order
                .claimed
                .checked_add(steps)
                .ok_or(BookError::Inconsistent("claimed steps past the range"))?
                == order.queued(),
        };
        Ok(Operation::Chunk(chunk, segment.match_seq))
    }

    /// The head segment is dropped.
    ///
    /// @sol src/libraries/order-book/price-level-queue/LibPriceLevelQueue.sol:448 advanceSegment
    fn advance_segment(&mut self, tick: u32) {
        // The head segment is the pending segment: the view of pending fills goes.
        self.pending.forget();
        // A finalization that emptied the level reset it, cursors included.
        if let Some(level) = self.levels.get_mut(&tick) {
            level.segments.pop_front();
            level.segment_head += 1;
            level.segment_offset = 0;
        }
    }

    /// Applies a silent operation and counts it for the current call.
    fn apply_silent(&mut self, operation: &Operation) -> Result<(), BookError> {
        match operation {
            Operation::Finalize(head) => {
                self.finalize_head(head)?;
                self.call_finalized += 1;
            }
            Operation::Advance(tick) => {
                self.advance_segment(*tick);
                self.call_completed += 1;
            }
            Operation::FinalizeAndAdvance(head) => {
                self.finalize_head(head)?;
                self.advance_segment(head.tick);
                self.call_finalized += 1;
                self.call_completed += 1;
            }
            Operation::Idle | Operation::Chunk(..) => {}
        }
        Ok(())
    }

    /// The next chunk with the match sequence of its segment, after the silent operations before it.
    pub(super) fn next_chunk_of_segment(&mut self) -> Result<Option<(Chunk, u32)>, BookError> {
        loop {
            match self.next_operation()? {
                Operation::Idle => return Ok(None),
                Operation::Chunk(chunk, match_seq) => return Ok(Some((chunk, match_seq))),
                silent => self.apply_silent(&silent)?,
            }
        }
    }

    /// The chunk the contract dispatches next. Applies the silent operations that precede it, and counts
    /// them for the current call, but not the chunk itself. `None` when no level has a pending segment.
    pub fn next_chunk(&mut self) -> Result<Option<Chunk>, BookError> {
        Ok(self.next_chunk_of_segment()?.map(|(chunk, _)| chunk))
    }

    /// Applies a chunk the walk predicted: the maker's claimed steps and the segment's offset advance.
    pub(super) fn apply_chunk(&mut self, chunk: &Chunk) {
        // A chunk is dispatched from a pending segment.
        self.pending.forget();
        if let Some(order) = self.orders.get_mut(&chunk.maker.0) {
            order.claimed += chunk.steps;
        }
        self.note(chunk.maker.0);
        if let Some(level) = self.levels.get_mut(&chunk.tick) {
            level.segment_offset += chunk.steps;
        }
    }

    /// Checks `event` against [`Book::next_chunk`] and applies it. `event.fee_ppm` is not compared: the
    /// returned chunk carries the mirror's rate, for the caller to check the fee amount with.
    pub fn settle_chunk(&mut self, event: Chunk) -> Result<Chunk, BookError> {
        let predicted = self.next_chunk()?;
        match predicted {
            Some(chunk)
                if Chunk {
                    fee_ppm: chunk.fee_ppm,
                    ..event
                } == chunk =>
            {
                self.apply_chunk(&chunk);
                Ok(chunk)
            }
            _ => Err(BookError::ChunkMismatch { predicted, event }),
        }
    }

    /// End of one cleaner call: applies the silent operations after its last chunk until the call's totals
    /// equal the event's, then starts a new call.
    pub fn settlement_progressed(
        &mut self,
        finalized_orders: u32,
        completed_segments: u32,
    ) -> Result<(), BookError> {
        while (self.call_finalized, self.call_completed) != (finalized_orders, completed_segments) {
            let operation = self.next_operation()?;
            let (finalized, completed) = match operation {
                Operation::Finalize(_) => (1, 0),
                Operation::Advance(_) => (0, 1),
                Operation::FinalizeAndAdvance(_) => (1, 1),
                // The call would need a chunk it did not emit, or work the book does not have.
                Operation::Idle | Operation::Chunk(..) => (u32::MAX, u32::MAX),
            };
            if self.call_finalized.saturating_add(finalized) > finalized_orders
                || self.call_completed.saturating_add(completed) > completed_segments
            {
                return Err(BookError::ProgressMismatch {
                    finalized: self.call_finalized,
                    completed: self.call_completed,
                    event_finalized: finalized_orders,
                    event_completed: completed_segments,
                });
            }
            self.apply_silent(&operation)?;
        }
        self.call_finalized = 0;
        self.call_completed = 0;
        Ok(())
    }
}
