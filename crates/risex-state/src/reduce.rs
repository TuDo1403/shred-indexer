//! `State::apply`: one decoded log to its change of settled state (R§2).
//!
//! Two cases cannot be exact from events alone and are reported instead of guessed (R§5): a taker level that
//! takes a position through zero to the other side, whose split around a maker order is in no event, and the Isolated maker credit, which
//! depends on the maker's resting gap. Both mark the position [`Inexact`].
//!
//! On `Err` the state may hold part of the failed event's effect (an OTC match whose second party failed, for
//! example). An error means the reducer's model does not hold for that transaction: discard the state.

use crate::{
    book::{Book, BookError, Chunk},
    ids::{RestingOrderId, Side, WideOrderId, tick_price, to_wad},
    math::{MathError, WAD, fill_quote, mul_wad, trading_fee},
    position::{MarginMode, to_uint112},
    state::{CustomFee, FeeTier, Funding, Market, State},
};
use alloy::primitives::{Address, I256, U256};
use risex_abi::{Event, RisexEventsEvents as Ev};

/// Why a position is not exact.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Inexact {
    /// A taker placement crossed the position through zero to the other side and was not applied: the
    /// position, its owner's collateral balance and the market's open interest are all stale (R§5.1). Also set,
    /// with the placement applied, for a liquidation that bought a short exactly to zero in slices: there the
    /// fee totals are derived, not confirmed.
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
    /// `AccountRegistered` contradicts the registry: a second address for an id, or a second id for an address.
    #[error("registering {account} as user {user} conflicts with the registry")]
    RegistryConflict {
        /// The account in the event.
        account: Address,
        /// The user id in the event.
        user: u32,
    },
    /// A transaction ended with taker levels whose `PlaceOrder` never came.
    #[error("taker fill of user {user} in market {market} was never closed by a PlaceOrder")]
    DanglingTakerFill {
        /// Market of the placement.
        market: u16,
        /// Owner of the placement.
        user: u32,
    },
    /// The market's order-book mirror could not follow an event. The book is dropped from the state: later
    /// events of that market are reduced without one.
    #[error("order book of market {market}: {source}")]
    Book {
        /// The market whose book failed.
        market: u16,
        /// What the mirror found.
        source: BookError,
    },
    /// A maker chunk's fee is not the mirrored order's rate applied to the chunk's quote. The book is dropped.
    #[error("maker fee of {maker:?} in market {market}: mirrored {mirrored}, event {event}")]
    ChunkFee {
        /// The market.
        market: u16,
        /// The maker order.
        maker: RestingOrderId,
        /// `tradingFee(quote, order rate)`.
        mirrored: I256,
        /// `makerFee` of the event.
        event: I256,
    },
}

/// A fill size in steps. The contract only ever fills whole steps (`LibMatchingEngine.sol:339`).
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

/// A base rate plus the builder's, as the contract stores it in an `int16`.
fn composite_rate(base: i16, builder: u16) -> Result<i16, BookError> {
    i16::try_from(i32::from(base) + i32::from(builder))
        .map_err(|_| BookError::Inconsistent("composite fee rate does not fit int16"))
}

/// The generated `IFeeManager.FeeTier` as the state's own type.
macro_rules! fee_tier {
    ($t:expr) => {
        FeeTier {
            maker: CustomFee {
                fee_ppm: $t.maker.feeBps,
                is_set: $t.maker.isSet,
            },
            taker: CustomFee {
                fee_ppm: $t.taker.feeBps,
                is_set: $t.taker.isSet,
            },
        }
    };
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
    /// Steps taken so far, when the market has a book: `filledSteps` of the order if it then rests.
    steps: u32,
    /// `(tick, match sequence)` of the segments this placement appended to the book. Their taker rate is
    /// known only at the `PlaceOrder`.
    segments: Vec<(u32, u32)>,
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
                let key = (e.marketId, id.owner(), id.side());
                let (filled, segments) = self
                    .taker_fills
                    .iter_mut()
                    .find(|f| (f.market, f.user, f.side) == key)
                    .map_or((0, Vec::new()), |f| {
                        (f.steps, std::mem::take(&mut f.segments))
                    });
                let booked = self.book_op(e.marketId, |book| {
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
                let flushed = self.flush_taker(e.marketId, id.owner(), id.side())?;
                Ok(if booked == Some(true) {
                    Applied::Changed
                } else {
                    flushed
                })
            }
            Ev::CancelOrder(e) if *emitter == c.orders_manager && e.protocol == c.perps_manager => {
                let id = WideOrderId(e.orderId.to());
                // An ephemeral id is a dropped remainder: nothing was on the book (Q§2.3).
                if !id.is_resting() {
                    return Ok(Applied::Ignored);
                }
                let cancelled =
                    self.book_op(e.marketId, |book| book.cancel(RestingOrderId(id.0 >> 1)))?;
                Ok(cancelled.map_or(Applied::Ignored, |_| Applied::Changed))
            }
            Ev::ReduceOnlyOrderAdjusted(e)
                if *emitter == c.orders_manager && e.protocol == c.perps_manager =>
            {
                let adjusted = self.book_op(e.marketId, |book| {
                    book.reduce_only_adjust(
                        RestingOrderId(e.orderId.to()),
                        e.oldOpenSteps,
                        e.newOpenSteps,
                    )
                })?;
                Ok(adjusted.map_or(Applied::Ignored, |_| Applied::Changed))
            }
            Ev::SettlementProgressed(e)
                if *emitter == c.orders_manager && e.protocol == c.perps_manager =>
            {
                let reconciled = self.book_op(e.marketId, |book| {
                    book.settlement_progressed(e.finalizedOrders, e.completedSegments)
                })?;
                Ok(reconciled.map_or(Applied::Ignored, |()| Applied::Changed))
            }
            Ev::OnSettleMakerChunk_1(e) if *emitter == c.perps_manager => {
                let id = RestingOrderId(e.makerOrderId.to());
                let (market, user, size) = (e.marketId, id.owner(), U256::from(e.claimSize));
                let price = tick_price(e.tickLevel.to(), self.market_or_err(market)?.step_price);
                let quote = fill_quote(id.side(), size, price)?;
                // The chunk is a checkpoint: it must be the one the mirror predicted, at the order's rate.
                let predicted = self.book_op(market, |book| {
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
                    let mirrored = trading_fee(quote, i32::from(chunk.fee_ppm))?;
                    if mirrored != e.makerFee {
                        self.books.remove(&market);
                        return Err(ReduceError::ChunkFee {
                            market,
                            maker: id,
                            mirrored,
                            event: e.makerFee,
                        });
                    }
                }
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
            Ev::DepositedCollateral(e) if *emitter == c.collateral_manager => {
                self.move_collateral(&e.receiver, e.token, e.amount, false)
            }
            // The debited account is the sender, wherever the tokens went (R§2.9).
            Ev::WithdrawnCollateral(e) if *emitter == c.collateral_manager => {
                self.move_collateral(&e.sender, e.token, e.amount, true)
            }
            Ev::CollectedLiquidationFees(e) if *emitter == c.fee_manager => {
                // No receiver: the surcharge went to the protocol fee pool, which is not held here.
                if e.receiver != Address::ZERO {
                    let user = self.user_or_err(&e.receiver)?;
                    // Already WAD, unlike a deposit's token amount.
                    let amount = I256::try_from(e.amount).map_err(|_| MathError::Overflow)?;
                    self.credit(e.token, user, amount)?;
                }
                Ok(Applied::Changed)
            }
            Ev::UpdateLeverage(e) if *emitter == c.perps_manager => {
                let user = self.user_or_err(&e.account)?;
                // The event carries leverage in WAD; the position stores the whole number in a uint8.
                let (whole, fraction) = e.newLeverage.div_rem(U256::from(WAD));
                let leverage = u8::try_from(whole)
                    .ok()
                    .filter(|_| fraction.is_zero())
                    .ok_or(MathError::Overflow)?;
                self.positions
                    .entry((e.marketId, user))
                    .or_default()
                    .leverage = leverage;
                Ok(Applied::Changed)
            }
            Ev::UpdateMarginMode(e) if *emitter == c.perps_manager => {
                let user = self.user_or_err(&e.account)?;
                let mode = match e.newMarginMode {
                    0 => MarginMode::Cross,
                    1 => MarginMode::Isolated,
                    _ => return Err(MathError::Overflow.into()),
                };
                // The isolated balance is not written here (R§2.11).
                self.positions
                    .entry((e.marketId, user))
                    .or_default()
                    .margin_mode = mode;
                Ok(Applied::Changed)
            }
            Ev::UpdateIsolatedPositionMarginBalance(e) if *emitter == c.perps_manager => {
                let user = self.user_or_err(&e.account)?;
                let balance = to_uint112(e.newBalance)?;
                // An earmark only: collateral does not move (R§2.12).
                self.positions
                    .entry((e.marketId, user))
                    .or_default()
                    .isolated_balance = balance;
                Ok(Applied::Changed)
            }
            Ev::SettleFundingRate(e) if *emitter == c.funding => {
                let funding = Funding {
                    accumulated: i128::try_from(e.newAccumulated)
                        .map_err(|_| MathError::Overflow)?,
                    current_rate: i128::try_from(e.fundingRate).map_err(|_| MathError::Overflow)?,
                    last_updated_at: u32::try_from(e.endTimestamp)
                        .map_err(|_| MathError::Overflow)?,
                };
                self.market_mut_or_err(e.marketId)?.funding = funding;
                Ok(Applied::Changed)
            }
            Ev::SetDividendYield(e) if *emitter == c.funding => {
                let funding = &mut self.market_mut_or_err(e.marketId)?.funding;
                let dividend = i128::try_from(e.dividendYield).map_err(|_| MathError::Overflow)?;
                funding.accumulated = funding
                    .accumulated
                    .checked_sub(dividend)
                    .ok_or(MathError::Overflow)?;
                Ok(Applied::Changed)
            }
            Ev::AccountRegistered(e) if *emitter == c.account_registry => {
                let conflict = ReduceError::RegistryConflict {
                    account: e.account,
                    user: e.userId,
                };
                if self
                    .user_ids
                    .get(&e.account)
                    .is_some_and(|u| *u != e.userId)
                    || self
                        .accounts
                        .get(&e.userId)
                        .is_some_and(|a| *a != e.account)
                {
                    return Err(conflict);
                }
                self.register(e.account, e.userId);
                Ok(Applied::Changed)
            }
            // Fee tiers are stored per protocol; only the perps protocol's are held.
            Ev::UpdateFeeTier(e) if *emitter == c.fee_manager && e.protocol == c.perps_manager => {
                let user = self.user_or_err(&e.account)?;
                self.fee_tiers.insert(user, fee_tier!(e.newFeeTier));
                Ok(Applied::Changed)
            }
            Ev::UpdateRelayerFeeTier(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                self.relayer_fee_tiers
                    .insert(e.relayer, fee_tier!(e.newFeeTier));
                Ok(Applied::Changed)
            }
            Ev::UpdateMarketFeeTier(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                self.market_fee_tiers
                    .insert(e.marketId, fee_tier!(e.newFeeTier));
                Ok(Applied::Changed)
            }
            Ev::UpdateDefaultMakerFee(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                self.default_maker_fee = e.newDefaultMakerFeeBps;
                Ok(Applied::Changed)
            }
            Ev::UpdateDefaultTakerFee(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                self.default_taker_fee = e.newDefaultTakerFeeBps;
                Ok(Applied::Changed)
            }
            // The stored step size and step price come from the book config, which emits nothing (R§5.3):
            // they are never taken from these events, so a market that was not seeded cannot be built here.
            Ev::OpenMarket_0(e) if *emitter == c.perps_manager => {
                self.set_market_config(e.marketId, e.perpsConfig.maxLeverage, e.perpsConfig.quote)
            }
            Ev::UpdateMarketConfig_0(e) if *emitter == c.perps_manager => {
                self.set_market_config(e.marketId, e.newConfig.maxLeverage, e.newConfig.quote)
            }
            // A marker after the liquidation order's own events. The liquidation flush refunds the excess of the
            // raw surcharge that each slice charged; that its total equals the event fees is derived from the
            // code (R§2.1) and confirmed on mainnet only for liquidations applied as one fill. One that closed
            // a short in slices is therefore reported.
            Ev::Liquidate(e) if *emitter == c.perps_manager => {
                let closed = (e.marketId, WideOrderId(e.orderId.to()).owner());
                if !self.sliced_closes.contains(&closed) {
                    return Ok(Applied::Ignored);
                }
                self.mark_inexact(closed.0, closed.1, Inexact::TakerFlip);
                Ok(Applied::Changed)
            }
            // Takeover, ADL and RiskResolution are markers after the events that carry the change;
            // CollectedFees, DeductedFees, CollectedBuilderFees and CollateralTransferred touch no state held
            // here (R§2.4 to R§2.6, R§2.10). Not yet reduced: SnapshotPremiumIndex, SetMarketLock,
            // SetInterestRate, SetFundingDampener, SetFundingClamp.
            _ => Ok(Applied::Ignored),
        }
    }

    fn market_mut_or_err(&mut self, id: u16) -> Result<&mut Market, ReduceError> {
        self.markets
            .get_mut(&id)
            .ok_or(ReduceError::UnknownMarket(id))
    }

    fn set_market_config(
        &mut self,
        id: u16,
        max_leverage: u8,
        quote_token: Address,
    ) -> Result<Applied, ReduceError> {
        let market = self.market_mut_or_err(id)?;
        market.max_leverage = max_leverage;
        market.quote_token = quote_token;
        Ok(Applied::Changed)
    }

    fn credit(&mut self, token: Address, user: u32, amount: I256) -> Result<(), ReduceError> {
        let balance = self.balances.entry((token, user)).or_default();
        *balance = balance.checked_add(amount).ok_or(MathError::Overflow)?;
        Ok(())
    }

    /// A deposit or withdrawal: the token amount, scaled to WAD, added to or taken from the account's balance.
    fn move_collateral(
        &mut self,
        account: &Address,
        token: Address,
        raw: U256,
        debit: bool,
    ) -> Result<Applied, ReduceError> {
        let user = self.user_or_err(account)?;
        let decimals = *self
            .token_decimals
            .get(&token)
            .ok_or(ReduceError::UnknownTokenDecimals(token))?;
        let amount = I256::try_from(to_wad(raw, decimals)?).map_err(|_| MathError::Overflow)?;
        self.credit(
            token,
            user,
            if debit {
                amount.checked_neg().ok_or(MathError::Overflow)?
            } else {
                amount
            },
        )?;
        Ok(Applied::Changed)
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
        self.sliced_closes.clear();
        dangling.map_or(Ok(()), Err)
    }

    fn market_or_err(&self, id: u16) -> Result<&Market, ReduceError> {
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

    /// Runs `op` on the market's book. `None` when the market has no book: its book events are then ignored.
    /// A failed `op` drops the book, so one error is reported once instead of compounding.
    fn book_op<T>(
        &mut self,
        market: u16,
        op: impl FnOnce(&mut Book) -> Result<T, BookError>,
    ) -> Result<Option<T>, ReduceError> {
        let Some(book) = self.books.get_mut(&market) else {
            return Ok(None);
        };
        match op(book) {
            Ok(value) => Ok(Some(value)),
            Err(source) => {
                self.books.remove(&market);
                Err(ReduceError::Book { market, source })
            }
        }
    }

    /// One taker level, summed into its placement's accumulator. Nothing is written until the placement's
    /// `PlaceOrder`: the stored position does not move between the levels of one placement, so whether a
    /// level flipped it can be decided there, from the totals.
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
        let taken = self.book_op(market, |book| {
            let steps = whole_steps(size, book.step_size())?;
            Ok((steps, book.take(tick, steps, funding)?))
        })?;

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
                steps: 0,
                segments: Vec::new(),
            });
            self.taker_fills.len() - 1
        });
        let acc = &mut self.taker_fills[at];
        if let Some((steps, match_seq)) = taken {
            acc.steps = acc.steps.checked_add(steps).ok_or(MathError::Overflow)?;
            acc.segments.push((tick, match_seq));
        }
        acc.size = acc.size.checked_add(size).ok_or(MathError::Overflow)?;
        acc.quote = acc.quote.checked_add(quote).ok_or(MathError::Overflow)?;
        acc.fees = acc.fees.checked_add(fees).ok_or(MathError::Overflow)?;
        Ok(Applied::Changed)
    }

    /// The placement's `PlaceOrder`: its accumulated levels become one fill, unless the placement took the
    /// position through zero.
    ///
    /// The contract applies a placement as one fill only while no level flips the position (R§2.1). A level
    /// that does is settled in slices split around a maker order, and no event carries the split:
    ///
    /// - The placement ends on the other side of zero. What the slices realize depends on the split, so the
    ///   placement is not applied and the position is marked [`Inexact::TakerFlip`].
    /// - A short is bought exactly to zero, which the contract also counts as a flip. Every slice is then a
    ///   reduction or the close, quote and fees add up, and the result equals one aggregate fill whatever the
    ///   split. It is applied like any other placement (confirmed on mainnet,
    ///   `docs/audit/2026-11-reducer-verification.md`), and remembered in case it turns out to be a
    ///   liquidation: see `Liquidate` in [`State::apply`].
    fn flush_taker(&mut self, market: u16, user: u32, side: Side) -> Result<Applied, ReduceError> {
        let Some(at) = self
            .taker_fills
            .iter()
            .position(|f| (f.market, f.user, f.side) == (market, user, side))
        else {
            return Ok(Applied::Ignored);
        };
        let acc = self.taker_fills.swap_remove(at);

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
