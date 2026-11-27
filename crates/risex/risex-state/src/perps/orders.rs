//! The order-book events of the perps protocol: placements, cancels, reduce-only adjustments, settlement progress,
//! taker levels and maker chunks, and the book steps they drive.

use crate::{
    book::{Book, BookError, Cancelled, Chunk},
    gaps::{Gaps, credit_maker_chunk, staged_gaps},
    ids::{RestingOrderId, Side, WideOrderId},
    math::MathError,
    perps::Perps,
    position::MarginMode,
    reduce::{Applied, Inexact, ReduceError},
    shared::Shared,
    sol::{LibOrderBookQuote::quoteMakerFill, LibPerpsFee::tradingFee, LibTick::toPriceUnchecked},
    taker::{self, TakenLevel, trigger_step},
};
use alloy::primitives::{I256, U256};
use risex_abi::RisexEvents;
use serde::{Deserialize, Serialize};

/// A fill size in steps. The contract only ever fills whole steps.
///
/// @sol src/libraries/order-book/LibMatchingEngine.sol:332 `_settleTakeLevel`
fn whole_steps(size: U256, step_size: u64) -> Result<u32, BookError> {
    let broken = BookError::Inconsistent("fill size is not a whole number of steps");
    if step_size == 0 {
        return Err(broken);
    }
    let (steps, rest) = size.div_rem(U256::from(step_size));
    if !rest.is_zero() {
        return Err(broken);
    }
    u32::try_from(steps).map_err(|_| broken)
}

/// A base rate plus the builder's, as the contract stores it in an `int16`: above that it reverts.
///
/// @sol src/protocols/fee/FeeManager.sol:847 `_addBuilderFeeBps`
/// @sol src/protocols/order-book/OrdersManager.sol:561 `_emitPlaceOrder`
fn composite_rate(base: i16, builder: u16) -> Result<i16, BookError> {
    i16::try_from(i32::from(base) + i32::from(builder))
        .map_err(|_| BookError::Inconsistent("composite fee rate does not fit int16"))
}

/// One taker placement's levels, summed until its `PlaceOrder` (the contract's transient accumulator, R§2.1).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) struct TakerFill {
    pub(crate) market: u16,
    pub(crate) user: u32,
    pub(crate) side: Side,
    pub(crate) size: U256,
    pub(crate) quote: U256,
    pub(crate) fees: I256,
    /// The same for every level of a placement.
    pub(crate) funding: i128,
    /// Steps taken so far, when the market has a book: `filledSteps` of the order if it then rests.
    pub(crate) steps: u32,
    /// `(tick, match sequence)` of the segments this placement appended to the book. Their taker rate is
    /// known only at the `PlaceOrder`.
    pub(crate) segments: Vec<(u32, u32)>,
    /// The levels one by one, when the market has a book, each with its event's trading fee.
    pub(crate) levels: Vec<TakenLevel>,
    pub(crate) taker_fees: Vec<I256>,
}

impl Perps {
    /// A placement (Q§2.1): the taker fills the event closes, the resting gap, the book step and the taker fee.
    pub(crate) fn place_order(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::PlaceOrder,
    ) -> Result<Applied, ReduceError> {
        let id = WideOrderId(e.orderId.to());
        let key = (e.marketId, id.owner(), id.side());
        let (filled, segments) = self
            .taker_fills
            .iter_mut()
            .find(|f| (f.market, f.user, f.side) == key)
            .map_or((0, Vec::new()), |f| {
                (f.steps, std::mem::take(&mut f.segments))
            });
        if id.is_resting() {
            // Before the order enters the book: the rule reads the sizes it was admitted with.
            self.rest_gap(
                shared,
                e.marketId,
                id.owner(),
                id.side(),
                e.orderParams.priceTicks.to(),
            )?;
        }
        let booked = self.book_op(shared, e.marketId, |book| {
            for (tick, match_seq) in &segments {
                let rate = composite_rate(e.fee.takerFeeBps, e.fee.builderFeeBps)?;
                book.set_taker_fee(*tick, *match_seq, rate)?;
            }
            if id.is_resting() {
                // The event's size is the request; what the placement took first is not queued (Q§2.1).
                book.rest(
                    RestingOrderId(id.0 >> 1),
                    e.orderParams.sizeSteps,
                    filled,
                    e.orderParams.priceTicks.to(),
                    composite_rate(e.fee.makerFeeBps, e.fee.builderFeeBps)?,
                    e.orderParams.reduceOnly,
                )?;
            }
            Ok(id.is_resting() || !segments.is_empty())
        })?;
        if booked.is_some() && id.is_resting() {
            self.note_user_market(e.marketId, id.owner());
        }
        // The rate the contract charged, which it formed under the same `int16` bound: the event
        // carries the base rate. Checked here too, for a market without a book.
        let taker_fee_ppm = composite_rate(e.fee.takerFeeBps, e.fee.builderFeeBps)
            .map(i32::from)
            .map_err(|_| MathError::Overflow)?;
        let flushed = self.flush_taker(shared, e.marketId, id.owner(), id.side(), taker_fee_ppm)?;
        Ok(if booked == Some(true) {
            Applied::Changed
        } else {
            flushed
        })
    }

    /// A cancel (Q§2.3).
    pub(crate) fn cancel_order(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::CancelOrder,
    ) -> Result<Applied, ReduceError> {
        let id = WideOrderId(e.orderId.to());
        // An ephemeral id is a dropped remainder: nothing was on the book (Q§2.3).
        if !id.is_resting() {
            return Ok(Applied::Ignored);
        }
        let order = RestingOrderId(id.0 >> 1);
        let removed_by_adjust = self
            .adjust_removed
            .iter()
            .position(|removed| *removed == (e.marketId, order.0));
        let cancelled = self.book_op(shared, e.marketId, |book| {
            match book.cancel_open(order)? {
                (Cancelled::Unknown, _) if removed_by_adjust.is_none() => {
                    Err(BookError::UnknownCancel { id: order })
                }
                outcome => Ok(outcome),
            }
        })?;
        if cancelled.is_some_and(|(_, open)| open != 0) {
            self.own_cancels
                .push((e.marketId, order.owner(), order.side()));
        }
        let cancelled = cancelled.map(|(outcome, _)| outcome);
        Ok(match (cancelled, removed_by_adjust) {
            // The cancel the reduce-only site emits after its own removal: nothing left to do.
            (Some(Cancelled::Unknown), Some(at)) => {
                self.adjust_removed.swap_remove(at);
                Applied::Ignored
            }
            (Some(_), _) => Applied::Changed,
            (None, _) => Applied::Ignored,
        })
    }

    /// A reduce-only adjustment of a resting order's open steps.
    pub(crate) fn reduce_only_order_adjusted(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::ReduceOnlyOrderAdjusted,
    ) -> Result<Applied, ReduceError> {
        let adjusted = self.book_op(shared, e.marketId, |book| {
            book.reduce_only_adjust(
                RestingOrderId(e.orderId.to()),
                e.oldOpenSteps,
                e.newOpenSteps,
            )
        })?;
        if adjusted == Some(Cancelled::Removed) {
            self.adjust_removed.push((e.marketId, e.orderId.to()));
        }
        Ok(adjusted.map_or(Applied::Ignored, |_| Applied::Changed))
    }

    /// A settlement call's progress: the book reconciles its finalized orders and completed segments.
    pub(crate) fn settlement_progressed(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::SettlementProgressed,
    ) -> Result<Applied, ReduceError> {
        let reconciled = self.book_op(shared, e.marketId, |book| {
            book.settlement_progressed(e.finalizedOrders, e.completedSegments)
        })?;
        Ok(reconciled.map_or(Applied::Ignored, |()| Applied::Changed))
    }

    /// A taker level of the perps manager.
    pub(crate) fn on_take_level(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::OnTakeLevel_1,
    ) -> Result<Applied, ReduceError> {
        let id = WideOrderId(e.takerOrderId.to());
        self.take_level(
            shared,
            e.marketId,
            id.owner(),
            id.side(),
            e.tickLevel.to(),
            U256::from(e.matchedSize),
            e.takerFee,
            // The event's liquidation fee stands in for the raw surcharge minus the flush's excess
            // (R§2.1, "derived shortcut").
            e.liquidationFee,
            e.accumulatedFundingPayment,
        )
    }

    /// A maker chunk of a settlement call.
    pub(crate) fn settle_maker_chunk(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::OnSettleMakerChunk_1,
    ) -> Result<Applied, ReduceError> {
        let id = RestingOrderId(e.makerOrderId.to());
        let (market, user, size) = (e.marketId, id.owner(), U256::from(e.claimSize));
        let price = toPriceUnchecked(e.tickLevel.to(), self.market_or_err(market)?.step_price);
        let quote = quoteMakerFill(id.side(), size, price)?;
        // The chunk is a checkpoint: it must be the one the mirror predicted, at the order's rate.
        let predicted = self.book_op(shared, market, |book| {
            book.settle_chunk(Chunk {
                maker: id,
                tick: e.tickLevel.to(),
                steps: whole_steps(size, book.step_size())?,
                funding: e.accumulatedFundingPayment,
                fee_ppm: 0,
                fully_claimed: e.makerFullyClaimed,
            })
        })?;
        if let Some(chunk) = predicted {
            let mirrored = tradingFee(quote, i32::from(chunk.fee_ppm))?;
            if mirrored != e.makerFee {
                self.drop_book(shared, market);
                return Err(ReduceError::ChunkFee {
                    market,
                    maker: id,
                    mirrored,
                    event: e.makerFee,
                });
            }
        }
        let before = self.position(market, user).size;
        self.fill(
            shared,
            market,
            user,
            e.accumulatedFundingPayment,
            size,
            quote,
            e.makerFee,
            id.side(),
        )?;
        // The resting-gap credit of an Isolated maker (M§4.8): from the stored gap, read now.
        let mut position = self.position(market, user);
        if position.margin_mode == MarginMode::Isolated && position.size != 0 {
            if let Some(gaps) = self.gaps(market, user) {
                credit_maker_chunk(&mut position, before, size, id.side(), gaps)?;
                self.write_position(shared, market, user, position);
            } else {
                self.mark_inexact(market, user, Inexact::IsolatedMakerCredit);
                self.set_isolated_unknown(shared, market, user, true);
            }
        }
        Ok(Applied::Changed)
    }

    /// The gap write of a resting placement (M§4.3, M§4.5), from the mark at this log and the account's
    /// resting sizes before the order entered the book. Reported and left unknown, never guessed, when the
    /// mark, the stored gaps or the book is missing, or when a cancel of the account's own order earlier
    /// in the transaction left a side with a gap empty: whether the contract admitted the placement before
    /// or after that removal is in no log, and only there does it change the result.
    fn rest_gap(
        &mut self,
        shared: &mut Shared,
        market: u16,
        user: u32,
        side: Side,
        tick: u32,
    ) -> Result<(), ReduceError> {
        let inputs = self.books.get(&market).and_then(|book| {
            let mark = shared.prices(market)?.mark;
            let (has_buy, has_sell) = (
                book.has_resting(user, Side::Buy),
                book.has_resting(user, Side::Sell),
            );
            let has = |side| if side == Side::Buy { has_buy } else { has_sell };
            // `_liveGaps` reads the slot only when a side has resting size: an account with none stages
            // from zero whatever the slot holds, so gaps that were unknown are known again. Not after a
            // cancel of its own order in this transaction: the sizes the placement was admitted with may
            // have included that order.
            let stored = self.gaps(market, user).or_else(|| {
                let own_cancel = self
                    .own_cancels
                    .iter()
                    .any(|&(m, u, _)| (m, u) == (market, user));
                (!has_buy && !has_sell && !own_cancel).then(Gaps::default)
            })?;
            let ambiguous = self.own_cancels.iter().any(|&(m, u, cancelled)| {
                (m, u) == (market, user) && !has(cancelled) && stored.side(cancelled) != 0
            });
            let price = toPriceUnchecked(tick, book.step_price());
            (!ambiguous).then_some((stored, has_buy, has_sell, price, mark))
        });
        if let Some((stored, has_buy, has_sell, price, mark)) = inputs {
            let staged = staged_gaps(stored, has_buy, has_sell, side, price, mark)?;
            self.seed_gaps(shared, market, user, staged);
        } else {
            self.mark_inexact(market, user, Inexact::RestingGap);
            self.forget_gaps(shared, market, user);
        }
        Ok(())
    }

    /// Runs `op` on the market's book. `None` when the market has no book: its book events are then ignored.
    /// A failed `op` drops the book, so one error is reported once instead of compounding.
    fn book_op<T>(
        &mut self,
        shared: &mut Shared,
        market: u16,
        op: impl FnOnce(&mut Book) -> Result<T, BookError>,
    ) -> Result<Option<T>, ReduceError> {
        let on = shared.touch.on;
        let Some(book) = self.books.get_mut(&market) else {
            return Ok(None);
        };
        book.report(on);
        let result = op(book);
        // What the book changed for whom: the owners of the orders it touched, however it got to them.
        if on {
            shared.touch_users(book.drain_noted());
        }
        match result {
            Ok(value) => Ok(Some(value)),
            Err(source) => {
                self.drop_book(shared, market);
                Err(ReduceError::Book { market, source })
            }
        }
    }

    /// One taker level, summed into its placement's accumulator. Nothing is written until the placement's
    /// `PlaceOrder`. In a market with a book the level also moves the book, and a level that takes the
    /// position through zero gets its three runs from the book now, while its segment is the level's tail.
    #[allow(clippy::too_many_arguments)]
    fn take_level(
        &mut self,
        shared: &mut Shared,
        market: u16,
        user: u32,
        side: Side,
        tick: u32,
        size: U256,
        taker_fee: I256,
        liquidation_fee: I256,
        funding: i128,
    ) -> Result<Applied, ReduceError> {
        let m = self.market_or_err(market)?;
        let (step_size, max_leverage) = (m.step_size, m.max_leverage);
        let price = toPriceUnchecked(tick, m.step_price);
        // The level's resting side is the opposite of the taker's.
        let quote = quoteMakerFill(side.opposite(), size, price)?;
        let fees = taker_fee
            .checked_add(liquidation_fee)
            .ok_or(MathError::Overflow)?;

        let at = self
            .taker_fills
            .iter()
            .position(|f| (f.market, f.user, f.side) == (market, user, side));
        let trigger = if self.books.contains_key(&market) {
            let earlier = at.map_or(&[][..], |at| &self.taker_fills[at].levels);
            let (stored, pending) = taker::pending(
                self.position(market, user),
                earlier,
                funding,
                side,
                max_leverage,
            )?;
            trigger_step(stored, pending, size, side, step_size)
        } else {
            None
        };
        let taken = self.book_op(shared, market, |book| {
            let steps = whole_steps(size, book.step_size())?;
            let match_seq = book.take(tick, steps, funding)?;
            let boundary = trigger
                .map(|trigger| book.fill_boundary(tick, trigger))
                .transpose()?;
            Ok((steps, match_seq, boundary))
        })?;

        let at = at.unwrap_or_else(|| {
            self.taker_fills.push(TakerFill {
                market,
                user,
                side,
                size: U256::ZERO,
                quote: U256::ZERO,
                fees: I256::ZERO,
                funding,
                steps: 0,
                segments: Vec::new(),
                levels: Vec::new(),
                taker_fees: Vec::new(),
            });
            self.taker_fills.len() - 1
        });
        let acc = &mut self.taker_fills[at];
        if let Some((steps, match_seq, boundary)) = taken {
            acc.steps = acc.steps.checked_add(steps).ok_or(MathError::Overflow)?;
            acc.segments.push((tick, match_seq));
            // A `u32` times a `u64` is below 2^96: it cannot wrap.
            let run = |steps: u32| U256::from(steps) * U256::from(step_size);
            acc.levels.push(TakenLevel {
                price,
                size,
                quote,
                fees,
                runs: boundary
                    .map(|(before, maker, after, _)| [run(before), run(maker), run(after)]),
                maker_side: boundary.map_or(side.opposite(), |(.., maker_side)| maker_side),
            });
            acc.taker_fees.push(taker_fee);
        }
        acc.size = acc.size.checked_add(size).ok_or(MathError::Overflow)?;
        acc.quote = acc.quote.checked_add(quote).ok_or(MathError::Overflow)?;
        acc.fees = acc.fees.checked_add(fees).ok_or(MathError::Overflow)?;
        Ok(Applied::Changed)
    }
}
