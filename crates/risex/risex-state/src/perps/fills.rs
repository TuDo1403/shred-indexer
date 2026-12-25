//! The fills of the perps protocol: a placement's flush and its slices, a delisted market's settlement, an OTC
//! match, and the tail every fill shares.

use crate::{
    ids::{Side, WideOrderId},
    math::MathError,
    perps::{Perps, Release, TakerFill},
    position::{Position, to_uint112},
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
        order: WideOrderId,
        taker_fee_ppm: i32,
    ) -> Result<Applied, ReduceError> {
        let (user, side) = (order.owner(), order.side());
        let Some(at) = self
            .taker_fills
            .iter()
            .position(|f| (f.market, f.user, f.side) == (market, user, side))
        else {
            return Ok(Applied::Ignored);
        };
        let acc = self.taker_fills.swap_remove(at);
        let before = self.position(market, user);
        if self.books.contains_key(&market) {
            let pnl = self.settle_sliced(shared, &acc, taker_fee_ppm)?;
            self.note_release(market, user, Some(order), &before, pnl);
            return Ok(Applied::Changed);
        }

        let stored = I256::unchecked_from(before.size);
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
        let pnl = self.fill(
            shared,
            market,
            user,
            acc.funding,
            acc.size,
            acc.quote,
            acc.fees,
            side,
        )?;
        self.note_release(market, user, Some(order), &before, pnl);
        Ok(Applied::Changed)
    }

    /// Remembers what a fill of this transaction realized and released from a partly reduced Isolated position,
    /// also when that is nothing (the slice was under water): the marker of a forced close comes after its fills,
    /// and takes it back ([`Perps::take_back`]). `before` is the position before the fill.
    fn note_release(
        &mut self,
        market: u16,
        user: u32,
        order: Option<WideOrderId>,
        before: &Position,
        pnl: I256,
    ) {
        let after = self.position(market, user);
        if self.isolated_release && before.partly_reduced_isolated(&after) {
            self.releases.push(Release {
                market,
                user,
                order,
                pnl,
                // A release only lowers the balance, and a taker or OTC fill earns no credit.
                margin: before.isolated_balance - after.isolated_balance,
            });
        }
    }

    /// Undoes the releases at `taken` (indices into `releases`, all of one position): the contract keeps the
    /// reserve and the quote of a forced close in the position. Nothing when the position closed: a full close
    /// realizes the same total however its steps were settled.
    fn take_back(
        &mut self,
        shared: &mut Shared,
        market: u16,
        user: u32,
        taken: impl Iterator<Item = usize>,
    ) -> Result<Applied, ReduceError> {
        let mut position = self.position(market, user);
        if position.size == 0 {
            return Ok(Applied::Ignored);
        }
        let overflow = || MathError::Overflow;
        let (mut quote, mut pnl) = (I256::unchecked_from(position.quote), I256::ZERO);
        let mut margin = U256::from(position.isolated_balance);
        for release in taken.map(|at| &self.releases[at]) {
            quote = quote.checked_add(release.pnl).ok_or_else(overflow)?;
            pnl = pnl.checked_add(release.pnl).ok_or_else(overflow)?;
            margin += U256::from(release.margin);
        }
        position.quote = i128::try_from(quote).map_err(|_| overflow())?;
        position.isolated_balance = to_uint112(margin)?;
        let token = self.market_or_err(market)?.quote_token;
        let balance = shared
            .balances
            .get(&(token, user))
            .copied()
            .unwrap_or_default()
            .checked_sub(pnl)
            .ok_or_else(overflow)?;
        if !pnl.is_zero() {
            shared.set_balance(token, user, balance);
        }
        self.write_position(shared, market, user, position);
        Ok(Applied::Changed)
    }

    /// The marker of a liquidation, after its order's `PlaceOrder`: the order's fill released nothing.
    ///
    /// @sol src/libraries/exchanges/perps/engine/trade/LibPerpsTradeSettlement.sol:359 `_settleAccumulated`
    pub(crate) fn take_back_liquidation(
        &mut self,
        shared: &mut Shared,
        market: u16,
        order: WideOrderId,
    ) -> Result<Applied, ReduceError> {
        let taken = self
            .releases
            .iter()
            .position(|r| (r.market, r.order) == (market, Some(order)));
        match taken {
            Some(at) => self.take_back(shared, market, order.owner(), std::iter::once(at)),
            None => Ok(Applied::Ignored),
        }
    }

    /// The marker of an auto-deleveraging, after one `MatchOtcOrder` for each counterparty that took a part: the
    /// target is the maker of each and released nothing, the counterparties did. The matches are the target's last
    /// ones, one for each non-zero size of the event.
    ///
    /// @sol src/libraries/exchanges/perps/engine/risk/LibPerpsADL.sol:50 executeADL
    /// @sol src/libraries/exchanges/perps/engine/risk/LibPerpsADL.sol:174 `_executeADLLoop`
    pub(crate) fn auto_deleverage(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::ADL,
    ) -> Result<Applied, ReduceError> {
        let target = shared.user_or_err(&e.account)?;
        let steps = e.sizes.iter().filter(|size| !size.is_zero()).count();
        let taken: Vec<usize> = self
            .releases
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, r)| (r.market, r.user, r.order) == (e.marketId, target, None))
            .map(|(at, _)| at)
            .take(steps)
            .collect();
        if taken.is_empty() {
            return Ok(Applied::Ignored);
        }
        self.take_back(shared, e.marketId, target, taken.into_iter())
    }

    /// A placement in a market with a book, settled as the contract does: level by level, a flipping level
    /// in the slices the book gave at its `OnTakeLevel`. The slices' trading fees must add up to the event's.
    /// Returns what the placement realized.
    fn settle_sliced(
        &mut self,
        shared: &mut Shared,
        acc: &TakerFill,
        taker_fee_ppm: i32,
    ) -> Result<I256, ReduceError> {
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
            self.isolated_release,
        )?;
        self.commit_fill(shared, market_id, user, position, before, pnl)?;
        // Remembered in case the placement turns out to be a liquidation: see `Liquidate`.
        if acc.levels.iter().any(|level| level.runs.is_some()) {
            self.sliced_closes.push((market_id, user));
        }
        Ok(pnl)
    }

    /// A delisted market's settlement: the user's whole position closed at the settlement price with no fee and
    /// funding up to the market's accumulated, as one fill. A long sells for `mulWad(|size|, P_s)`, a short buys
    /// back for `mulWadUp`. The profit goes to the user's balance in the quote token, whatever the margin mode, as
    /// for any fill. The fill is tried on a copy first: a profit that is not the event's writes nothing.
    ///
    /// @sol src/protocols/exchanges/perps/engine/extensions/PerpsRiskManagement.sol:112 settleDelisted
    /// @sol src/libraries/exchanges/perps/engine/trade/LibPerpsOtc.sol:202 closeAtPrice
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
        // A full close: it releases the whole reserve whatever the flag says.
        let outcome = position.apply_fill(
            funding,
            size,
            quote,
            I256::ZERO,
            side,
            market.max_leverage,
            false,
        )?;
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
    /// A partly reduced Isolated position releases as the state's rule says; a forced close is corrected at its
    /// marker. Returns what the fill realized.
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
    ) -> Result<I256, ReduceError> {
        let max_leverage = self.market_or_err(market_id)?.max_leverage;
        let mut position = self
            .positions
            .get(&(market_id, user))
            .copied()
            .unwrap_or_default();
        let outcome = position.apply_fill(
            funding,
            size,
            quote,
            fees,
            side,
            max_leverage,
            self.isolated_release,
        )?;
        self.commit_fill(
            shared,
            market_id,
            user,
            position,
            outcome.open_interest_before,
            outcome.pnl,
        )?;
        Ok(outcome.pnl)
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
        // Whether a slice under water realizes its loss depends on the reserve it would release, which is not known
        // here: the quote and the balance may be wrong too, not only the margin.
        if self.isolated_release
            && self.isolated_unknown.contains(&(market_id, user))
            && self
                .position(market_id, user)
                .partly_reduced_isolated(&position)
        {
            self.mark_inexact(market_id, user, Inexact::TakerFlip);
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
        // @sol src/libraries/exchanges/perps/engine/trade/LibPerpsOtc.sol:96 place
        let quote = mulWad(e.size, e.price)?;
        let funding = e.accumulatedFundingPayment;
        let before = self.position(e.marketId, maker);
        let pnl = self.fill(
            shared,
            e.marketId,
            maker,
            funding,
            e.size,
            quote,
            I256::ZERO,
            maker_side,
        )?;
        // The maker is the target of an auto-deleveraging, if this is one.
        self.note_release(e.marketId, maker, None, &before, pnl);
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
