//! The fills of the perps protocol: a placement's flush and its slices, a delisted market's settlement, an OTC
//! match, and the tail every fill shares.

use crate::{
    ids::Side,
    math::MathError,
    perps::Perps,
    perps::TakerFill,
    position::Position,
    reduce::{Applied, Inexact, ReduceError},
    shared::Shared,
    sol::FixedPointMathLib::{mulWad, mulWadUp},
    taker::{self, settle_placement},
};
use alloy::primitives::{I256, U256};
use risex_abi::RisexEvents;

impl Perps {
    /// The placement's `PlaceOrder`: its accumulated levels are settled.
    ///
    /// The contract applies a placement as one fill only while no level flips the position (R§2.1). A level
    /// that does is settled in slices split around a maker order. In a market with a book the split is known
    /// and the placement is settled exactly: see [`Perps::settle_sliced`]. Without one, no event carries it:
    ///
    /// - The placement ends on the other side of zero. What the slices realize depends on the split, so the
    ///   placement is not applied and the position is marked [`Inexact::TakerFlip`].
    /// - A short is bought exactly to zero, which the contract also counts as a flip. Every slice is then a
    ///   reduction or the close, quote and fees add up, and the result equals one aggregate fill whatever the
    ///   split. It is applied like any other placement (confirmed on mainnet,
    ///   `docs/audit/2026-11-reducer-verification.md`), and remembered in case it turns out to be a
    ///   liquidation: see [`Perps::liquidate`].
    pub(crate) fn flush_taker(
        &mut self,
        shared: &mut Shared,
        market: u16,
        user: u32,
        side: Side,
        taker_fee_ppm: i32,
    ) -> Result<Applied, ReduceError> {
        let Some(at) = self
            .taker_fills
            .iter()
            .position(|f| (f.market, f.user, f.side) == (market, user, side))
        else {
            return Ok(Applied::Ignored);
        };
        let acc = self.taker_fills.swap_remove(at);
        if self.books.contains_key(&market) {
            return self.settle_sliced(shared, &acc, taker_fee_ppm);
        }

        let stored = I256::unchecked_from(self.position(market, user).size);
        let filled = I256::try_from(acc.size).map_err(|_| MathError::Overflow)?;
        let ends = match side {
            Side::Buy => stored.checked_add(filled),
            Side::Sell => stored.checked_sub(filled),
        }
        .ok_or(MathError::Overflow)?;
        if !stored.is_zero() && !ends.is_zero() && stored.is_negative() != ends.is_negative() {
            self.mark_inexact(market, user, Inexact::TakerFlip);
            return Ok(Applied::Changed);
        }
        // A long sold exactly to zero is not a flip in the contract (zero counts as non-negative), so only
        // the short is settled in slices.
        if stored.is_negative() && ends.is_zero() {
            self.sliced_closes.push((market, user));
        }
        self.fill(
            shared,
            market,
            user,
            acc.funding,
            acc.size,
            acc.quote,
            acc.fees,
            side,
        )?;
        Ok(Applied::Changed)
    }

    /// A placement in a market with a book, settled as the contract does: level by level, a flipping level
    /// in the slices the book gave at its `OnTakeLevel`. The slices' trading fees must add up to the event's.
    fn settle_sliced(
        &mut self,
        shared: &mut Shared,
        acc: &TakerFill,
        taker_fee_ppm: i32,
    ) -> Result<Applied, ReduceError> {
        let (market_id, user) = (acc.market, acc.user);
        for (level, event) in acc.levels.iter().zip(&acc.taker_fees) {
            let mirrored = taker::sliced_taker_fee(level, taker_fee_ppm)?;
            if let Some(mirrored) = mirrored.filter(|mirrored| mirrored != event) {
                self.drop_book(shared, market_id);
                return Err(ReduceError::SliceFee {
                    market: market_id,
                    user,
                    mirrored,
                    event: *event,
                });
            }
        }
        let max_leverage = self.market_or_err(market_id)?.max_leverage;
        let mut position = self
            .positions
            .get(&(market_id, user))
            .copied()
            .unwrap_or_default();
        let before = position.size.unsigned_abs();
        let pnl = settle_placement(
            &mut position,
            &acc.levels,
            acc.funding,
            acc.side,
            taker_fee_ppm,
            max_leverage,
        )?;
        self.commit_fill(shared, market_id, user, position, before, pnl)?;
        // Remembered in case the placement turns out to be a liquidation: see `Liquidate`.
        if acc.levels.iter().any(|level| level.runs.is_some()) {
            self.sliced_closes.push((market_id, user));
        }
        Ok(Applied::Changed)
    }

    /// A delisted market's settlement: the user's whole position closed at the settlement price with no fee and
    /// funding up to the market's accumulated, as one fill. A long sells for `mulWad(|size|, P_s)`, a short buys
    /// back for `mulWadUp`. The profit goes to the user's balance in the quote token, whatever the margin mode, as
    /// for any fill. The fill is tried on a copy first: a profit that is not the event's writes nothing.
    ///
    /// @sol src/protocols/exchanges/perps/engine/extensions/PerpsRiskManagement.sol:109 settleDelisted
    /// @sol src/libraries/exchanges/perps/engine/trade/LibPerpsOtc.sol:208 closeAtPrice
    pub(crate) fn settle_delisted(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::DelistedPositionSettled,
    ) -> Result<Applied, ReduceError> {
        let error = |mirrored| ReduceError::DelistSettlement {
            market: e.marketId,
            user: e.userId,
            mirrored,
            event: e.realizedPnl,
        };
        // While delisted both impact prices hold the settlement price, which every price read serves.
        let price = match shared.oracle.market(e.marketId) {
            Some(m) if m.delisted => m.impact_bid,
            _ => return Err(error(None)),
        };
        let market = self
            .markets
            .get(&e.marketId)
            .ok_or(ReduceError::UnknownMarket(e.marketId))?;
        let size = e.size.unsigned_abs();
        let (side, quote) = if e.size.is_negative() {
            (Side::Buy, mulWadUp(size, price)?)
        } else {
            (Side::Sell, mulWad(size, price)?)
        };
        let funding = market.funding.accumulated;
        let mut position = self
            .positions
            .get(&(e.marketId, e.userId))
            .copied()
            .unwrap_or_default();
        let outcome =
            position.apply_fill(funding, size, quote, I256::ZERO, side, market.max_leverage)?;
        if outcome.pnl != e.realizedPnl {
            return Err(error(Some(outcome.pnl)));
        }
        self.commit_fill(
            shared,
            e.marketId,
            e.userId,
            position,
            outcome.open_interest_before,
            outcome.pnl,
        )?;
        Ok(Applied::Changed)
    }

    /// One `applyFill` with its two side effects: open interest and the realized-profit credit (R§2.0 step 7, R§3).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn fill(
        &mut self,
        shared: &mut Shared,
        market_id: u16,
        user: u32,
        funding: i128,
        size: U256,
        quote: U256,
        fees: I256,
        side: Side,
    ) -> Result<(), ReduceError> {
        let max_leverage = self.market_or_err(market_id)?.max_leverage;
        let mut position = self
            .positions
            .get(&(market_id, user))
            .copied()
            .unwrap_or_default();
        let outcome = position.apply_fill(funding, size, quote, fees, side, max_leverage)?;
        self.commit_fill(
            shared,
            market_id,
            user,
            position,
            outcome.open_interest_before,
            outcome.pnl,
        )
    }

    /// The tail every fill shares: the market's open interest moves from `size_before` to the new position's
    /// size, the realized `pnl` is credited to the user's balance in the market's quote token, and the position
    /// is written. Everything is computed first, so an error writes nothing.
    fn commit_fill(
        &mut self,
        shared: &mut Shared,
        market_id: u16,
        user: u32,
        position: Position,
        size_before: u128,
        pnl: I256,
    ) -> Result<(), ReduceError> {
        let market = self
            .markets
            .get_mut(&market_id)
            .ok_or(ReduceError::UnknownMarket(market_id))?;
        let open_interest = market
            .open_interest
            .checked_sub(size_before)
            .and_then(|oi| oi.checked_add(position.size.unsigned_abs()))
            .ok_or(MathError::Overflow)?;
        let quote_token = market.quote_token;
        let balance = shared
            .balances
            .get(&(quote_token, user))
            .copied()
            .unwrap_or_default()
            .checked_add(pnl)
            .ok_or(MathError::Overflow)?;

        market.open_interest = open_interest;
        if !pnl.is_zero() {
            shared.set_balance(quote_token, user, balance);
        }
        self.write_position(shared, market_id, user, position);
        Ok(())
    }

    /// An OTC match: both parties fill at the event's price, the maker on `makerSide`, the taker opposite.
    pub(crate) fn match_otc_order(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::MatchOtcOrder,
    ) -> Result<Applied, ReduceError> {
        let maker = shared.user_or_err(&e.maker)?;
        let taker = shared.user_or_err(&e.taker)?;
        let maker_side = if e.makerSide == 0 {
            Side::Buy
        } else {
            Side::Sell
        };
        // Floored for both parties, whatever their side: not the directional rounding of a book fill.
        // @sol src/libraries/exchanges/perps/engine/trade/LibPerpsOtc.sol:97 place
        let quote = mulWad(e.size, e.price)?;
        let funding = e.accumulatedFundingPayment;
        self.fill(
            shared,
            e.marketId,
            maker,
            funding,
            e.size,
            quote,
            I256::ZERO,
            maker_side,
        )?;
        self.fill(
            shared,
            e.marketId,
            taker,
            funding,
            e.size,
            quote,
            I256::ZERO,
            maker_side.opposite(),
        )?;
        Ok(Applied::Changed)
    }
}
