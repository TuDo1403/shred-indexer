//! `State::apply`: one decoded log to its change of settled state (R§2).
//!
//! Two cases cannot be exact from events alone and are reported instead of guessed (R§5): a taker level that
//! flips a position, whose split around a maker order is in no event, and the Isolated maker credit, which
//! depends on the maker's resting gap. Both mark the position [`Inexact`].
//!
//! On `Err` the state may hold part of the failed event's effect (an OTC match whose second party failed, for
//! example). An error means the reducer's model does not hold for that transaction: discard the state.

use crate::{
    ids::{RestingOrderId, Side, WideOrderId, tick_price},
    math::{MathError, fill_quote, mul_wad},
    position::MarginMode,
    state::State,
};
use alloy::primitives::{Address, I256, U256};
use risex_abi::{Event, RisexEventsEvents as Ev};

/// Why a position is not exact.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Inexact {
    /// A taker level crossed the position through zero; its placement was not applied (R§5.1).
    TakerFlip,
    /// An Isolated maker's resting-gap credit was not added to its margin balance (R§2.2 step 3).
    IsolatedMakerCredit,
}

/// What [`State::apply`] did with a log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Applied {
    /// The reducer acted on the event.
    Changed,
    /// Not an event this reducer acts on, or not from the contract that owns it.
    Ignored,
}

/// Why an event could not be applied.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReduceError {
    /// Arithmetic the contract would have reverted on: the state the event was applied to is wrong.
    #[error(transparent)]
    Math(#[from] MathError),
    /// An event names a market the state does not hold.
    #[error("unknown market {0}")]
    UnknownMarket(u16),
    /// An event names an account with no registered user id.
    #[error("account {0} has no user id")]
    UnknownAccount(Address),
    /// A deposit or withdrawal in a token whose decimals were never seeded.
    #[error("token {0} has no known decimals")]
    UnknownTokenDecimals(Address),
    /// A transaction ended with taker levels whose `PlaceOrder` never came.
    #[error("taker fill of user {user} in market {market} was never closed by a PlaceOrder")]
    DanglingTakerFill {
        /// Market of the placement.
        market: u16,
        /// Owner of the placement.
        user: u32,
    },
}

/// One taker placement's levels, summed until its `PlaceOrder` (the contract's transient accumulator, R§2.1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct TakerFill {
    market: u16,
    user: u32,
    side: Side,
    size: U256,
    quote: U256,
    fees: I256,
    /// The same for every level of a placement.
    funding: i128,
    /// A level flipped the position: nothing of this placement is applied.
    flipped: bool,
}

impl State {
    /// Applies one decoded log. `emitter` is the log's address: an event is acted on only when it comes from the
    /// contract that owns it.
    pub fn apply(&mut self, emitter: &Address, event: &Event) -> Result<Applied, ReduceError> {
        let Event::Risex(event) = event else {
            return Ok(Applied::Ignored);
        };
        let c = self.contracts;
        match event {
            Ev::OnTakeLevel_1(e) if *emitter == c.perps_manager => {
                let id = WideOrderId(e.takerOrderId.to());
                self.take_level(
                    e.marketId,
                    id.owner(),
                    id.side(),
                    e.tickLevel.to(),
                    U256::from(e.matchedSize),
                    // The event's liquidation fee stands in for the raw surcharge minus the flush's excess
                    // (R§2.1, "derived shortcut").
                    e.takerFee
                        .checked_add(e.liquidationFee)
                        .ok_or(MathError::Overflow)?,
                    e.accumulatedFundingPayment,
                )
            }
            Ev::PlaceOrder(e) if *emitter == c.orders_manager && e.protocol == c.perps_manager => {
                let id = WideOrderId(e.orderId.to());
                self.flush_taker(e.marketId, id.owner(), id.side())
            }
            Ev::OnSettleMakerChunk_1(e) if *emitter == c.perps_manager => {
                let id = RestingOrderId(e.makerOrderId.to());
                let (market, user, size) = (e.marketId, id.owner(), U256::from(e.claimSize));
                let price = tick_price(e.tickLevel.to(), self.market_or_err(market)?.step_price);
                let quote = fill_quote(id.side(), size, price)?;
                self.fill(
                    market,
                    user,
                    e.accumulatedFundingPayment,
                    size,
                    quote,
                    e.makerFee,
                    id.side(),
                )?;
                let position = self.position(market, user);
                if position.margin_mode == MarginMode::Isolated && position.size != 0 {
                    self.mark_inexact(market, user, Inexact::IsolatedMakerCredit);
                }
                Ok(Applied::Changed)
            }
            Ev::MatchOtcOrder(e) if *emitter == c.perps_manager => {
                let maker = self.user_or_err(&e.maker)?;
                let taker = self.user_or_err(&e.taker)?;
                let maker_side = if e.makerSide == 0 {
                    Side::Buy
                } else {
                    Side::Sell
                };
                // Floored for both parties, whatever their side: not the directional rounding of a book fill.
                let quote = mul_wad(e.size, e.price)?;
                let funding = e.accumulatedFundingPayment;
                self.fill(
                    e.marketId,
                    maker,
                    funding,
                    e.size,
                    quote,
                    I256::ZERO,
                    maker_side,
                )?;
                self.fill(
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
            // Liquidate, Takeover, ADL and RiskResolution are markers after the events that carry the change;
            // CollectedFees, DeductedFees, CollectedBuilderFees and CollateralTransferred touch no state held
            // here (R§2.4 to R§2.6, R§2.10).
            _ => Ok(Applied::Ignored),
        }
    }

    /// Call after the last log of a transaction. A taker accumulator still open is `DanglingTakerFill`; it is
    /// dropped either way, so one bad transaction does not poison the next.
    pub fn end_tx(&mut self) -> Result<(), ReduceError> {
        let dangling = self
            .taker_fills
            .first()
            .map(|f| ReduceError::DanglingTakerFill {
                market: f.market,
                user: f.user,
            });
        self.taker_fills.clear();
        dangling.map_or(Ok(()), Err)
    }

    fn market_or_err(&self, id: u16) -> Result<&crate::state::Market, ReduceError> {
        self.markets.get(&id).ok_or(ReduceError::UnknownMarket(id))
    }

    fn user_or_err(&self, account: &Address) -> Result<u32, ReduceError> {
        self.user_id(account)
            .ok_or(ReduceError::UnknownAccount(*account))
    }

    fn mark_inexact(&mut self, market: u16, user: u32, why: Inexact) {
        if !self.inexact.contains(&(market, user, why)) {
            self.inexact.push((market, user, why));
        }
    }

    /// One taker level: summed into its placement's accumulator, or, if it flips the position, the whole
    /// placement is marked inexact.
    #[allow(clippy::too_many_arguments)]
    fn take_level(
        &mut self,
        market: u16,
        user: u32,
        side: Side,
        tick: u32,
        size: U256,
        fees: I256,
        funding: i128,
    ) -> Result<Applied, ReduceError> {
        let price = tick_price(tick, self.market_or_err(market)?.step_price);
        // The level's resting side is the opposite of the taker's.
        let quote = fill_quote(side.opposite(), size, price)?;
        let stored = I256::unchecked_from(self.position(market, user).size);

        let at = self
            .taker_fills
            .iter()
            .position(|f| (f.market, f.user, f.side) == (market, user, side));
        let at = at.unwrap_or_else(|| {
            self.taker_fills.push(TakerFill {
                market,
                user,
                side,
                size: U256::ZERO,
                quote: U256::ZERO,
                fees: I256::ZERO,
                funding,
                flipped: false,
            });
            self.taker_fills.len() - 1
        });
        let acc = &mut self.taker_fills[at];
        if acc.flipped {
            return Ok(Applied::Ignored);
        }

        // The flip test of R§2.1 on the effective size: what is stored plus what is pending.
        let signed = |x: U256| I256::try_from(x).map_err(|_| MathError::Overflow);
        let toward = |from: I256, by: I256| match side {
            Side::Buy => from.checked_add(by),
            Side::Sell => from.checked_sub(by),
        };
        let effective = toward(stored, signed(acc.size)?).ok_or(MathError::Overflow)?;
        let flips = if effective.is_zero() {
            acc.size > U256::ZERO
        } else {
            // Zero counts as non-negative: a short bought exactly to zero flips, a long sold to zero does not.
            let after = toward(effective, signed(size)?).ok_or(MathError::Overflow)?;
            effective.is_negative() != after.is_negative()
        };
        if flips {
            acc.flipped = true;
            self.mark_inexact(market, user, Inexact::TakerFlip);
            return Ok(Applied::Changed);
        }
        acc.size = acc.size.checked_add(size).ok_or(MathError::Overflow)?;
        acc.quote = acc.quote.checked_add(quote).ok_or(MathError::Overflow)?;
        acc.fees = acc.fees.checked_add(fees).ok_or(MathError::Overflow)?;
        Ok(Applied::Changed)
    }

    /// The placement's `PlaceOrder`: its accumulated levels become one fill.
    fn flush_taker(&mut self, market: u16, user: u32, side: Side) -> Result<Applied, ReduceError> {
        let Some(at) = self
            .taker_fills
            .iter()
            .position(|f| (f.market, f.user, f.side) == (market, user, side))
        else {
            return Ok(Applied::Ignored);
        };
        let acc = self.taker_fills.swap_remove(at);
        if !acc.flipped {
            self.fill(
                market,
                user,
                acc.funding,
                acc.size,
                acc.quote,
                acc.fees,
                side,
            )?;
        }
        Ok(Applied::Changed)
    }

    /// One `applyFill` with its two side effects: open interest and the realized-profit credit (R§2.0 step 7, R§3).
    #[allow(clippy::too_many_arguments)]
    fn fill(
        &mut self,
        market_id: u16,
        user: u32,
        funding: i128,
        size: U256,
        quote: U256,
        fees: I256,
        side: Side,
    ) -> Result<(), ReduceError> {
        let market = self
            .markets
            .get_mut(&market_id)
            .ok_or(ReduceError::UnknownMarket(market_id))?;
        let mut position = self
            .positions
            .get(&(market_id, user))
            .copied()
            .unwrap_or_default();
        let outcome = position.apply_fill(funding, size, quote, fees, side, market.max_leverage)?;
        let open_interest = market
            .open_interest
            .checked_sub(outcome.open_interest_before)
            .and_then(|oi| oi.checked_add(outcome.open_interest_after))
            .ok_or(MathError::Overflow)?;
        let balance = self
            .balances
            .get(&(market.quote_token, user))
            .copied()
            .unwrap_or_default();
        let balance = balance
            .checked_add(outcome.pnl)
            .ok_or(MathError::Overflow)?;

        // Everything is computed; nothing above wrote.
        market.open_interest = open_interest;
        if !outcome.pnl.is_zero() {
            self.balances.insert((market.quote_token, user), balance);
        }
        self.positions.insert((market_id, user), position);
        Ok(())
    }
}
