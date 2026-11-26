//! `State::apply`: one decoded log to its change of settled state (R§2).
//!
//! What cannot be computed from the state held is reported instead of guessed (R§5, M§4): a taker level that
//! takes a position through zero in a market without a book, whose split around a maker order is in no
//! event; a resting placement's gap write when the mark, the stored gaps or the book is missing; and the
//! Isolated maker credit of an account whose gaps are unknown. Each marks the position [`Inexact`].
//!
//! On `Err` the state may hold part of the failed event's effect (an OTC match whose second party failed, for
//! example). An error means the reducer's model does not hold for that transaction: discard the state.

use crate::{
    book::{Book, BookError, Cancelled, Chunk},
    gaps::{Gaps, credit_maker_chunk, staged_gaps},
    ids::{RestingOrderId, Side, WideOrderId},
    limits::{Bucket, Policy},
    math::{MathError, WAD},
    oracle::Prices,
    position::{MarginMode, Position, to_uint112},
    sol::{
        FixedPointMathLib::{mulWad, mulWadUp},
        LibMathHelper::toWad,
        LibOrderBookQuote::quoteMakerFill,
        LibPerpsFee::tradingFee,
        LibTick::toPriceUnchecked,
    },
    state::{CustomFee, FeeTier, Funding, Market, State},
    taker::{self, TakenLevel, settle_placement, trigger_step},
};
use alloy::primitives::{Address, I256, Log, U256};
use risex_abi::{Event, RisexEvents, RisexEventsEvents as Ev};
use serde::{Deserialize, Serialize};

/// Why a position is not exact.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Inexact {
    /// A taker placement crossed the position through zero to the other side and was not applied: the
    /// position, its owner's collateral balance and the market's open interest are all stale (R§5.1). Also set,
    /// with the placement applied, for a liquidation that bought a short exactly to zero in slices: there the
    /// fee totals are derived, not confirmed.
    TakerFlip,
    /// An Isolated maker's resting-gap credit was not added to its margin balance, because the account's
    /// gaps are unknown (R§2.2 step 3, M§4.8).
    IsolatedMakerCredit,
    /// A resting placement's gap write could not be computed: no mark, unknown stored gaps, no book, or
    /// the account's own order was cancelled earlier in the transaction and left a side with a gap empty
    /// (M§4.5). The account's gaps in that market are unknown from here on. The position itself is exact.
    RestingGap,
}

impl Inexact {
    /// The variant's name, as `Debug` writes it: the key of a count and the text of a row, without building
    /// a string for each.
    pub const fn name(self) -> &'static str {
        match self {
            Self::TakerFlip => "TakerFlip",
            Self::IsolatedMakerCredit => "IsolatedMakerCredit",
            Self::RestingGap => "RestingGap",
        }
    }
}

/// What [`State::apply`] did with a log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Applied {
    /// The reducer acted on the event.
    Changed,
    /// Not an event this reducer acts on, or not from the contract that owns it.
    Ignored,
}

/// A reducer error of one transaction, and the log it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxError {
    /// The position of the log in the transaction; `None` for an error of the transaction's end.
    pub log: Option<usize>,
    /// The name of that log's event; `None` with `log`.
    pub event: Option<&'static str>,
    /// What went wrong.
    pub error: ReduceError,
}

impl std::fmt::Display for TxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.event, self.log) {
            (Some(event), Some(log)) => write!(f, "{event} (log {log}): {}", self.error),
            _ => write!(f, "{}", self.error),
        }
    }
}

/// What [`State::apply_tx`] found in one transaction.
#[derive(Debug, Default)]
pub struct TxReport {
    /// The reducer's errors, in log order, an error of the transaction's end last.
    pub errors: Vec<TxError>,
    /// The position and the decoder's complaint of each log that did not decode.
    pub undecodable: Vec<(usize, risex_abi::DecodeError)>,
}

impl TxReport {
    /// No error and no log that did not decode.
    pub const fn is_clean(&self) -> bool {
        self.errors.is_empty() && self.undecodable.is_empty()
    }
}

/// Why an event could not be applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReduceError {
    /// Arithmetic the contract would have reverted on: the state the event was applied to is wrong.
    #[error(transparent)]
    Math(#[from] MathError),
    /// A leverage in an event that is not a whole number that fits the byte the position stores it in.
    #[error("leverage {0} (WAD) is not a whole number of at most 255")]
    LeverageNotAByte(U256),
    /// A margin mode in an event that is neither cross (0) nor isolated (1).
    #[error("margin mode {0} is neither cross nor isolated")]
    UnknownMarginMode(u8),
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
    /// The market's order-book mirror could not follow an event. The book is dropped from the state, so the
    /// error is reported once: later events of that market are reduced without a book. Settled state may
    /// hold part of the failing transaction (the events before this one, and of a placement whatever was
    /// written before its book step), so as with every error the state is to be discarded.
    #[error("order book of market {market}: {source}")]
    Book {
        /// The market whose book failed.
        market: u16,
        /// What the mirror found.
        source: BookError,
    },
    /// The slices of a flipping taker level do not add up to the level's trading fee in the event: the
    /// taker's rate or the split is wrong. The book is dropped.
    #[error("taker fee of user {user} in market {market}: slices {mirrored}, event {event}")]
    SliceFee {
        /// The market.
        market: u16,
        /// The taker.
        user: u32,
        /// The trading fee of the slices' quotes at the taker's rate.
        mirrored: I256,
        /// `takerFee` of the level's event.
        event: I256,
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
    /// `OracleData` of a seeded market disagrees with the mirrored oracle: an oracle input was missed or
    /// the model of the mark is wrong. The oracle is left as it is.
    #[error("mark of market {market}: mirrored {mirrored:?}, event mark {mark} index {index}")]
    MarkCheckpoint {
        /// The market.
        market: u16,
        /// What the mirror computes at this log. `None` = no price. Boxed to keep the error small.
        mirrored: Option<Box<Prices>>,
        /// `markPrice` of the event.
        mark: U256,
        /// `indexPrice` of the event.
        index: U256,
    },
    /// A transfer out of the collateral manager of more than the mirror holds of the token: a transfer into it
    /// was missed, or the balance was seeded wrong.
    #[error("the manager's balance of {token} is {balance}, a transfer takes {value}")]
    ManagerBalanceBelowTransfer {
        /// The token.
        token: Address,
        /// What the mirror holds.
        balance: U256,
        /// What the transfer takes.
        value: U256,
    },
    /// `LimitsSynced` with no `ConfigUpdated` of the manager before it in the transaction: the keeper emits the
    /// global bucket's first.
    #[error("LimitsSynced of a transaction in which the manager configured no bucket")]
    SyncWithoutBucket,
    /// `LimitsSynced` carries a TVL other than the sum of the manager's balances the mirror holds: a transfer
    /// was missed, or a balance was seeded wrong.
    #[error("limits synced at TVL {event}, the mirror holds balances worth {mirrored:?}")]
    LimitsTvl {
        /// The sum of the mirrored balances at par, WAD. `None` = it cannot be summed.
        mirrored: Option<U256>,
        /// `tvl` of the event.
        event: U256,
    },
    /// A delisted market's settlement (`DelistedPositionSettled`, contracts v0.1.31) whose realized profit is not
    /// what the mirror's fill credits, or one in a market the mirror does not hold as delisted
    /// (`mirrored: None`). Nothing is written.
    #[error(
        "delisted settlement of user {user} in market {market}: the event credits {event}, the mirror {mirrored:?}"
    )]
    DelistSettlement {
        /// The market.
        market: u16,
        /// The user whose position was closed.
        user: u32,
        /// The profit the mirror's fill credits. `None` = the market is not delisted in the mirror.
        mirrored: Option<I256>,
        /// `realizedPnl` of the event.
        event: I256,
    },
}

impl State {
    /// Applies one decoded log. `emitter` is the log's address: an event is acted on only when it comes from the
    /// contract that owns it. This is the event table: each arm names the emitter that owns the event and calls
    /// the method that holds its rule, grouped below by the file it belongs to.
    #[expect(
        clippy::too_many_lines,
        reason = "the event table: one arm per event, each calling the method that holds its rule"
    )]
    pub fn apply(&mut self, emitter: &Address, event: &Event) -> Result<Applied, ReduceError> {
        let c = self.contracts;
        let event = match event {
            Event::Risex(event) => event,
            Event::Stork(e) => {
                if *emitter != c.stork {
                    return Ok(Applied::Ignored);
                }
                return Ok(self.stork_value_updated(e));
            }
            Event::Transfer(e) => return self.token_transfer(emitter, e),
        };
        match event {
            Ev::FallbackPriceUpdated(e) if *emitter == c.oracle => {
                Ok(self.fallback_price_updated(e))
            }
            Ev::FeedHaltUpdated(e) if *emitter == c.oracle => Ok(self.feed_halt_updated(e)),
            Ev::FeedFallbackOnlyUpdated(e) if *emitter == c.oracle => {
                Ok(self.feed_fallback_only_updated(e))
            }
            Ev::FeedConfigured(e) if *emitter == c.oracle => Ok(self.feed_configured(e)),
            Ev::PerpsFeedsConfigured(e) if *emitter == c.oracle => {
                Ok(self.perps_feeds_configured(e))
            }
            Ev::PerpsImpactPricesUpdated(e) if *emitter == c.oracle => {
                Ok(self.perps_impact_prices_updated(e))
            }
            Ev::PerpsPremiumEmaUpdated(e) if *emitter == c.oracle => {
                self.perps_premium_ema_updated(e)
            }
            Ev::FeedRegistered(e) if *emitter == c.oracle => Ok(self.feed_registered(e)),
            Ev::OracleData(e) if *emitter == c.oracle => self.oracle_data(e),
            Ev::OnTakeLevel_1(e) if *emitter == c.perps_manager => self.on_take_level(e),
            Ev::PlaceOrder(e) if *emitter == c.orders_manager && e.protocol == c.perps_manager => {
                self.place_order(e)
            }
            Ev::CancelOrder(e) if *emitter == c.orders_manager && e.protocol == c.perps_manager => {
                self.cancel_order(e)
            }
            Ev::ReduceOnlyOrderAdjusted(e)
                if *emitter == c.orders_manager && e.protocol == c.perps_manager =>
            {
                self.reduce_only_order_adjusted(e)
            }
            Ev::SettlementProgressed(e)
                if *emitter == c.orders_manager && e.protocol == c.perps_manager =>
            {
                self.settlement_progressed(e)
            }
            Ev::OnSettleMakerChunk_1(e) if *emitter == c.perps_manager => {
                self.settle_maker_chunk(e)
            }
            Ev::MatchOtcOrder(e) if *emitter == c.perps_manager => self.match_otc_order(e),
            Ev::DepositedCollateral(e) if *emitter == c.collateral_manager => {
                self.move_collateral(&e.receiver, e.token, e.amount, false)
            }
            // The debited account is the sender, wherever the tokens went (R§2.9).
            Ev::WithdrawnCollateral(e) if *emitter == c.collateral_manager => {
                self.move_collateral(&e.sender, e.token, e.amount, true)
            }
            // Which bucket it is, `limits_synced` says.
            Ev::ConfigUpdated(e) if *emitter == c.collateral_manager => {
                Ok(self.bucket_configured(Bucket {
                    enabled: e.config.enabled,
                    capacity: e.config.capacity,
                    refill_per_block: e.config.refillPerBlock,
                }))
            }
            Ev::SupportedCollateralToken(e) if *emitter == c.collateral_manager => {
                self.collateral_token_listed(e.token, e.isSupported)
            }
            Ev::PolicyUpdated(e) if *emitter == c.collateral_limit_keeper => {
                Ok(self.policy_updated(e))
            }
            Ev::LimitsSynced(e) if *emitter == c.collateral_limit_keeper => {
                self.limits_synced(e.tvl)
            }
            Ev::CollectedLiquidationFees(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                self.collect_liquidation_fees(e)
            }
            Ev::UpdateLeverage(e) if *emitter == c.perps_manager => self.update_leverage(e),
            Ev::UpdateMarginMode(e) if *emitter == c.perps_manager => self.update_margin_mode(e),
            Ev::UpdateIsolatedPositionMarginBalance(e) if *emitter == c.perps_manager => {
                self.update_isolated_margin_balance(e)
            }
            Ev::RestingGapsBackfilled(e) if *emitter == c.perps_manager => {
                self.resting_gaps_backfilled(e)
            }
            Ev::SettleFundingRate(e) if *emitter == c.funding => self.settle_funding_rate(e),
            Ev::SetDividendYield(e) if *emitter == c.funding => self.set_dividend_yield(e),
            Ev::AccountRegistered(e) if *emitter == c.account_registry => {
                self.account_registered(e)
            }
            Ev::UpdateFeeTier(e) if *emitter == c.fee_manager && e.protocol == c.perps_manager => {
                self.update_fee_tier(e)
            }
            Ev::UpdateRelayerFeeTier(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                Ok(self.update_relayer_fee_tier(e))
            }
            Ev::UpdateMarketFeeTier(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                Ok(self.update_market_fee_tier(e))
            }
            Ev::UpdateDefaultMakerFee(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                Ok(self.update_default_maker_fee(e))
            }
            Ev::UpdateDefaultTakerFee(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                Ok(self.update_default_taker_fee(e))
            }
            Ev::SnapshotPremiumIndex(e) if *emitter == c.funding => self.snapshot_premium_index(e),
            // A market the state holds keeps its grid: the stored step size and step price come from the
            // book config, which emits nothing (R§5.3), so the event's are not taken over a seeded pair.
            Ev::OpenMarket_0(e) if *emitter == c.perps_manager => self.open_market(e),
            Ev::SetMarketLock(e) if *emitter == c.perps_manager => self.set_market_lock(e),
            Ev::DelistedPositionSettled(e) if *emitter == c.perps_manager => {
                self.settle_delisted(e)
            }
            Ev::UpdateMarketConfig_0(e) if *emitter == c.perps_manager => self.set_market_config(
                e.marketId,
                e.newConfig.maxLeverage,
                e.newConfig.quote,
                e.newConfig.maintenanceMarginFactor.to(),
            ),
            Ev::Liquidate(e) if *emitter == c.perps_manager => Ok(self.liquidate(e)),
            // Takeover, ADL and RiskResolution are markers after the events that carry the change;
            // CollectedFees, DeductedFees, CollectedBuilderFees and CollateralTransferred touch no state held
            // here (R§2.4 to R§2.6, R§2.10). Not yet reduced:
            // SetInterestRate, SetFundingDampener, SetFundingClamp.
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
        self.sliced_closes.clear();
        self.adjust_removed.clear();
        self.own_cancels.clear();
        self.end_limits();
        dangling.map_or(Ok(()), Err)
    }

    /// Decodes and applies every log of one transaction in order, then ends the transaction. A log that
    /// does not decode is not one of ours: it is skipped, and its position is reported, so that a caller that
    /// knows which emitters are tracked can tell. An error does not stop the remaining logs: all of them are
    /// returned, a transaction left open (see [`State::end_tx`]) last.
    pub fn apply_tx(&mut self, logs: &[Log]) -> TxReport {
        let mut report = TxReport::default();
        for (at, log) in logs.iter().enumerate() {
            let event = match risex_abi::decode(log) {
                Ok(event) => event,
                Err(error) => {
                    report.undecodable.push((at, error));
                    continue;
                }
            };
            if let Err(error) = self.apply(&log.address, &event) {
                report.errors.push(TxError {
                    log: Some(at),
                    event: log.topics().first().and_then(risex_abi::event_name),
                    error,
                });
            }
        }
        if let Err(error) = self.end_tx() {
            report.errors.push(TxError {
                log: None,
                event: None,
                error,
            });
        }
        report
    }

    /// Removes and returns the positions reported as not exact since the last call, with why.
    pub fn take_inexact(&mut self) -> Vec<(u16, u32, Inexact)> {
        std::mem::take(&mut self.inexact)
    }
}

impl State {
    pub(crate) fn user_or_err(&self, account: &Address) -> Result<u32, ReduceError> {
        self.user_id(account)
            .ok_or(ReduceError::UnknownAccount(*account))
    }

    /// `AccountRegistered`: a second address for an id, or a second id for an address, is a conflict.
    pub(crate) fn account_registered(
        &mut self,
        e: &RisexEvents::AccountRegistered,
    ) -> Result<Applied, ReduceError> {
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
}

impl State {
    pub(crate) fn credit(
        &mut self,
        token: Address,
        user: u32,
        amount: I256,
    ) -> Result<(), ReduceError> {
        let balance = self
            .balance(token, user)
            .checked_add(amount)
            .ok_or(MathError::Overflow)?;
        self.set_balance(token, user, balance);
        Ok(())
    }

    /// A deposit or withdrawal: the token amount, scaled to WAD, added to or taken from the account's balance.
    pub(crate) fn move_collateral(
        &mut self,
        account: &Address,
        token: Address,
        raw: U256,
        debit: bool,
    ) -> Result<Applied, ReduceError> {
        let user = self.user_or_err(account)?;
        let decimals = self
            .tokens
            .get(&token)
            .ok_or(ReduceError::UnknownTokenDecimals(token))?
            .decimals;
        let amount = I256::try_from(toWad(raw, decimals)?).map_err(|_| MathError::Overflow)?;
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

    /// `CollectedLiquidationFees`: the surcharge is credited to its receiver.
    pub(crate) fn collect_liquidation_fees(
        &mut self,
        e: &RisexEvents::CollectedLiquidationFees,
    ) -> Result<Applied, ReduceError> {
        // No receiver: the surcharge went to the protocol fee pool, which is not held here.
        if e.receiver != Address::ZERO {
            let user = self.user_or_err(&e.receiver)?;
            // Already WAD, unlike a deposit's token amount.
            let amount = I256::try_from(e.amount).map_err(|_| MathError::Overflow)?;
            self.credit(e.token, user, amount)?;
        }
        Ok(Applied::Changed)
    }

    /// `PolicyUpdated` of the limit keeper.
    pub(crate) const fn policy_updated(&mut self, e: &RisexEvents::PolicyUpdated) -> Applied {
        self.set_limit_policy(Policy {
            token_cap_bps: e.policy.tokenCapBps,
            global_cap_bps: e.policy.globalCapBps,
            token_window_blocks: e.policy.tokenWindowBlocks,
            global_window_blocks: e.policy.globalWindowBlocks,
        });
        Applied::Changed
    }
}

impl State {
    /// A Stork `ValueUpdate`: the feed's observed value and time.
    pub(crate) fn stork_value_updated(&mut self, e: &risex_abi::ValueUpdate) -> Applied {
        let feed = self.feed_event(e.id);
        // Sign-extended from int192: a negative value is kept as it is stored, and is never served.
        let raw: U256 = e.quantizedValue.into_raw().to();
        feed.stork_value = I256::from_raw(if e.quantizedValue.is_negative() {
            raw | (U256::MAX << 192)
        } else {
            raw
        });
        feed.stork_timestamp_ns = e.timestampNs;
        Applied::Changed
    }

    pub(crate) fn fallback_price_updated(
        &mut self,
        e: &RisexEvents::FallbackPriceUpdated,
    ) -> Applied {
        let feed = self.feed_event(e.priceId);
        feed.fallback_price = e.price.to();
        feed.fallback_timestamp_ns = e.timestampNs;
        Applied::Changed
    }

    pub(crate) fn feed_halt_updated(&mut self, e: &RisexEvents::FeedHaltUpdated) -> Applied {
        self.feed_event(e.priceId).halted = e.halted;
        Applied::Changed
    }

    pub(crate) fn feed_fallback_only_updated(
        &mut self,
        e: &RisexEvents::FeedFallbackOnlyUpdated,
    ) -> Applied {
        self.feed_event(e.priceId).fallback_only = e.fallbackOnly;
        Applied::Changed
    }

    pub(crate) fn feed_configured(&mut self, e: &RisexEvents::FeedConfigured) -> Applied {
        self.feed_event(e.priceId).max_age_secs = e.config.maxAgeSeconds;
        Applied::Changed
    }

    pub(crate) fn perps_feeds_configured(
        &mut self,
        e: &RisexEvents::PerpsFeedsConfigured,
    ) -> Applied {
        let market = self.market_oracle_event(e.marketId);
        market.mark_feed = Some(e.markPriceId);
        market.index_feed = Some(e.indexPriceId);
        Applied::Changed
    }

    pub(crate) fn perps_impact_prices_updated(
        &mut self,
        e: &RisexEvents::PerpsImpactPricesUpdated,
    ) -> Applied {
        let market = self.market_oracle_event(e.marketId);
        market.impact_bid = e.impactBidPrice;
        market.impact_ask = e.impactAskPrice;
        Applied::Changed
    }

    pub(crate) fn perps_premium_ema_updated(
        &mut self,
        e: &RisexEvents::PerpsPremiumEmaUpdated,
    ) -> Result<Applied, ReduceError> {
        self.market_oracle_event(e.marketId).premium_ema =
            i128::try_from(e.premiumEma).map_err(|_| MathError::Overflow)?;
        Ok(Applied::Changed)
    }

    /// A new feed: its policy is all zero, so that is known from here on. Its Stork observation is
    /// not, until a `ValueUpdate` (see `Oracle::is_seeded`).
    pub(crate) fn feed_registered(&mut self, e: &RisexEvents::FeedRegistered) -> Applied {
        self.seed_feed(e.priceId);
        Applied::Changed
    }

    /// A checkpoint, not a write. A market that is not seeded has nothing to be checked against. A
    /// seeded market must agree, "no price" included.
    pub(crate) fn oracle_data(&self, e: &RisexEvents::OracleData) -> Result<Applied, ReduceError> {
        let seeded = self.oracle.is_seeded(e.marketId);
        let mirrored = if seeded {
            self.oracle.prices_of_seeded(e.marketId, self.now)
        } else {
            None
        };
        if seeded && mirrored.is_none_or(|p| p.mark != e.markPrice || p.index != e.indexPrice) {
            return Err(ReduceError::MarkCheckpoint {
                market: e.marketId,
                mirrored: mirrored.map(Box::new),
                mark: e.markPrice,
                index: e.indexPrice,
            });
        }
        Ok(Applied::Ignored)
    }
}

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

impl State {
    /// A placement (Q§2.1): the taker fills the event closes, the resting gap, the book step and the taker fee.
    pub(crate) fn place_order(
        &mut self,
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
                e.marketId,
                id.owner(),
                id.side(),
                e.orderParams.priceTicks.to(),
            )?;
        }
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
        if booked.is_some() && id.is_resting() {
            self.note_user_market(e.marketId, id.owner());
        }
        // The rate the contract charged, which it formed under the same `int16` bound: the event
        // carries the base rate. Checked here too, for a market without a book.
        let taker_fee_ppm = composite_rate(e.fee.takerFeeBps, e.fee.builderFeeBps)
            .map(i32::from)
            .map_err(|_| MathError::Overflow)?;
        let flushed = self.flush_taker(e.marketId, id.owner(), id.side(), taker_fee_ppm)?;
        Ok(if booked == Some(true) {
            Applied::Changed
        } else {
            flushed
        })
    }

    /// A cancel (Q§2.3).
    pub(crate) fn cancel_order(
        &mut self,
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
        let cancelled = self.book_op(e.marketId, |book| match book.cancel_open(order)? {
            (Cancelled::Unknown, _) if removed_by_adjust.is_none() => {
                Err(BookError::UnknownCancel { id: order })
            }
            outcome => Ok(outcome),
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
        e: &RisexEvents::ReduceOnlyOrderAdjusted,
    ) -> Result<Applied, ReduceError> {
        let adjusted = self.book_op(e.marketId, |book| {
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
        e: &RisexEvents::SettlementProgressed,
    ) -> Result<Applied, ReduceError> {
        let reconciled = self.book_op(e.marketId, |book| {
            book.settlement_progressed(e.finalizedOrders, e.completedSegments)
        })?;
        Ok(reconciled.map_or(Applied::Ignored, |()| Applied::Changed))
    }

    /// A taker level of the perps manager.
    pub(crate) fn on_take_level(
        &mut self,
        e: &RisexEvents::OnTakeLevel_1,
    ) -> Result<Applied, ReduceError> {
        let id = WideOrderId(e.takerOrderId.to());
        self.take_level(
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
        e: &RisexEvents::OnSettleMakerChunk_1,
    ) -> Result<Applied, ReduceError> {
        let id = RestingOrderId(e.makerOrderId.to());
        let (market, user, size) = (e.marketId, id.owner(), U256::from(e.claimSize));
        let price = toPriceUnchecked(e.tickLevel.to(), self.market_or_err(market)?.step_price);
        let quote = quoteMakerFill(id.side(), size, price)?;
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
            let mirrored = tradingFee(quote, i32::from(chunk.fee_ppm))?;
            if mirrored != e.makerFee {
                self.drop_book(market);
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
                self.write_position(market, user, position);
            } else {
                self.mark_inexact(market, user, Inexact::IsolatedMakerCredit);
                self.set_isolated_unknown(market, user, true);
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
        market: u16,
        user: u32,
        side: Side,
        tick: u32,
    ) -> Result<(), ReduceError> {
        let inputs = self.books.get(&market).and_then(|book| {
            let mark = self.prices(market)?.mark;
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
            self.seed_gaps(market, user, staged);
        } else {
            self.mark_inexact(market, user, Inexact::RestingGap);
            self.forget_gaps(market, user);
        }
        Ok(())
    }

    /// Runs `op` on the market's book. `None` when the market has no book: its book events are then ignored.
    /// A failed `op` drops the book, so one error is reported once instead of compounding.
    fn book_op<T>(
        &mut self,
        market: u16,
        op: impl FnOnce(&mut Book) -> Result<T, BookError>,
    ) -> Result<Option<T>, ReduceError> {
        let on = self.touch.on;
        let Some(book) = self.books.get_mut(&market) else {
            return Ok(None);
        };
        book.report(on);
        let result = op(book);
        // What the book changed for whom: the owners of the orders it touched, however it got to them.
        if on {
            self.touch.lists.users.extend(book.drain_noted());
        }
        match result {
            Ok(value) => Ok(Some(value)),
            Err(source) => {
                self.drop_book(market);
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
        let taken = self.book_op(market, |book| {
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

impl State {
    /// The placement's `PlaceOrder`: its accumulated levels are settled.
    ///
    /// The contract applies a placement as one fill only while no level flips the position (R§2.1). A level
    /// that does is settled in slices split around a maker order. In a market with a book the split is known
    /// and the placement is settled exactly: see [`State::settle_sliced`]. Without one, no event carries it:
    ///
    /// - The placement ends on the other side of zero. What the slices realize depends on the split, so the
    ///   placement is not applied and the position is marked [`Inexact::TakerFlip`].
    /// - A short is bought exactly to zero, which the contract also counts as a flip. Every slice is then a
    ///   reduction or the close, quote and fees add up, and the result equals one aggregate fill whatever the
    ///   split. It is applied like any other placement (confirmed on mainnet,
    ///   `docs/audit/2026-11-reducer-verification.md`), and remembered in case it turns out to be a
    ///   liquidation: see [`State::liquidate`].
    pub(crate) fn flush_taker(
        &mut self,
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
            return self.settle_sliced(&acc, taker_fee_ppm);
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
        acc: &TakerFill,
        taker_fee_ppm: i32,
    ) -> Result<Applied, ReduceError> {
        let (market_id, user) = (acc.market, acc.user);
        for (level, event) in acc.levels.iter().zip(&acc.taker_fees) {
            let mirrored = taker::sliced_taker_fee(level, taker_fee_ppm)?;
            if let Some(mirrored) = mirrored.filter(|mirrored| mirrored != event) {
                self.drop_book(market_id);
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
        self.commit_fill(market_id, user, position, before, pnl)?;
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
        e: &RisexEvents::DelistedPositionSettled,
    ) -> Result<Applied, ReduceError> {
        let error = |mirrored| ReduceError::DelistSettlement {
            market: e.marketId,
            user: e.userId,
            mirrored,
            event: e.realizedPnl,
        };
        // While delisted both impact prices hold the settlement price, which every price read serves.
        let price = match self.oracle.market(e.marketId) {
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
        let balance = self
            .balances
            .get(&(quote_token, user))
            .copied()
            .unwrap_or_default()
            .checked_add(pnl)
            .ok_or(MathError::Overflow)?;

        market.open_interest = open_interest;
        if !pnl.is_zero() {
            self.set_balance(quote_token, user, balance);
        }
        self.write_position(market_id, user, position);
        Ok(())
    }

    /// An OTC match: both parties fill at the event's price, the maker on `makerSide`, the taker opposite.
    pub(crate) fn match_otc_order(
        &mut self,
        e: &RisexEvents::MatchOtcOrder,
    ) -> Result<Applied, ReduceError> {
        let maker = self.user_or_err(&e.maker)?;
        let taker = self.user_or_err(&e.taker)?;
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

impl State {
    /// A market opened: its config, its book on the grid the event names, and its feeds.
    pub(crate) fn open_market(
        &mut self,
        e: &RisexEvents::OpenMarket_0,
    ) -> Result<Applied, ReduceError> {
        if self.markets.contains_key(&e.marketId) {
            return self.set_market_config(
                e.marketId,
                e.perpsConfig.maxLeverage,
                e.perpsConfig.quote,
                e.perpsConfig.maintenanceMarginFactor.to(),
            );
        }
        // A market opened after the seed. Its grid is the event's, which equals the book config
        // only if the caller passed the same numbers: whoever drives the reducer confirms it
        // (`State::opened_markets`). Nothing of the market can exist before this event: its book
        // is empty, no account has a gap, and its oracle words (impact prices, premium EMA) are
        // zero, because only orders and funding of an open market write them. Its feeds are known
        // only from a `PerpsFeedsConfigured` the reducer saw; until then it has no mark. Its funding is the
        // default, so `last_updated_at` is 0 until the first `SnapshotPremiumIndex` or a `SetMarketLock` unlock
        // sets the cursor (a seeded market has the cursor the import read): a reader of that field must not take
        // 0 for a time.
        let (step_size, step_price) = (e.perpsConfig.stepSize, e.perpsConfig.stepPrice);
        self.markets.insert(
            e.marketId,
            Market {
                step_size,
                step_price,
                max_leverage: e.perpsConfig.maxLeverage,
                maintenance_margin_factor: e.perpsConfig.maintenanceMarginFactor.to(),
                quote_token: e.perpsConfig.quote,
                open_interest: 0,
                funding: Funding::default(),
            },
        );
        self.books
            .insert(e.marketId, Book::new(step_size, step_price, 0));
        self.gaps.set_complete(e.marketId);
        self.seed_market_oracle(e.marketId);
        self.opened_markets.push(e.marketId);
        Ok(Applied::Changed)
    }

    /// The market to write, reported as touched: the one way an event writes a market's fields, so that a new
    /// event that writes one is reported without anyone remembering to (see `touched.rs`).
    fn market_mut_or_err(&mut self, id: u16) -> Result<&mut Market, ReduceError> {
        self.touch_market(id);
        self.markets
            .get_mut(&id)
            .ok_or(ReduceError::UnknownMarket(id))
    }

    pub(crate) fn set_market_config(
        &mut self,
        id: u16,
        max_leverage: u8,
        quote_token: Address,
        maintenance_margin_factor: U256,
    ) -> Result<Applied, ReduceError> {
        let market = self.market_mut_or_err(id)?;
        market.max_leverage = max_leverage;
        market.maintenance_margin_factor = maintenance_margin_factor;
        market.quote_token = quote_token;
        Ok(Applied::Changed)
    }

    pub(crate) fn market_or_err(&self, id: u16) -> Result<&Market, ReduceError> {
        self.markets.get(&id).ok_or(ReduceError::UnknownMarket(id))
    }

    pub(crate) fn mark_inexact(&mut self, market: u16, user: u32, why: Inexact) {
        if !self.inexact.contains(&(market, user, why)) {
            self.inexact.push((market, user, why));
        }
    }

    pub(crate) fn update_leverage(
        &mut self,
        e: &RisexEvents::UpdateLeverage,
    ) -> Result<Applied, ReduceError> {
        let user = self.user_or_err(&e.account)?;
        // The event carries leverage in WAD; the position stores the whole number in a uint8.
        // @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:212 setLeverage
        // Diverges: a fraction of a whole leverage is an error where the contract truncates it
        // before the call; it then emits the stored whole number, so no event carries a fraction.
        let (whole, fraction) = e.newLeverage.div_rem(U256::from(WAD));
        let leverage = u8::try_from(whole)
            .ok()
            .filter(|_| fraction.is_zero())
            .ok_or(ReduceError::LeverageNotAByte(e.newLeverage))?;
        self.position_mut(e.marketId, user).leverage = leverage;
        Ok(Applied::Changed)
    }

    pub(crate) fn update_margin_mode(
        &mut self,
        e: &RisexEvents::UpdateMarginMode,
    ) -> Result<Applied, ReduceError> {
        let user = self.user_or_err(&e.account)?;
        let mode = match e.newMarginMode {
            0 => MarginMode::Cross,
            1 => MarginMode::Isolated,
            other => return Err(ReduceError::UnknownMarginMode(other)),
        };
        // The isolated balance is not written here (R§2.11).
        self.position_mut(e.marketId, user).margin_mode = mode;
        Ok(Applied::Changed)
    }

    pub(crate) fn update_isolated_margin_balance(
        &mut self,
        e: &RisexEvents::UpdateIsolatedPositionMarginBalance,
    ) -> Result<Applied, ReduceError> {
        let user = self.user_or_err(&e.account)?;
        let balance = to_uint112(e.newBalance)?;
        // An earmark only: collateral does not move (R§2.12).
        self.position_mut(e.marketId, user).isolated_balance = balance;
        // The absolute balance: whatever credit was missed before is in it.
        self.set_isolated_unknown(e.marketId, user, false);
        Ok(Applied::Changed)
    }

    /// The keeper backfill stores the struct it emits (M§4.7).
    pub(crate) fn resting_gaps_backfilled(
        &mut self,
        e: &RisexEvents::RestingGapsBackfilled,
    ) -> Result<Applied, ReduceError> {
        let user = self.user_or_err(&e.account)?;
        self.seed_gaps(
            e.marketId,
            user,
            Gaps {
                bid: e.gaps.bid,
                ask: e.gaps.ask,
            },
        );
        Ok(Applied::Changed)
    }

    pub(crate) fn settle_funding_rate(
        &mut self,
        e: &RisexEvents::SettleFundingRate,
    ) -> Result<Applied, ReduceError> {
        let funding = Funding {
            accumulated: i128::try_from(e.newAccumulated).map_err(|_| MathError::Overflow)?,
            current_rate: i128::try_from(e.fundingRate).map_err(|_| MathError::Overflow)?,
            last_updated_at: u32::try_from(e.endTimestamp).map_err(|_| MathError::Overflow)?,
        };
        self.market_mut_or_err(e.marketId)?.funding = funding;
        Ok(Applied::Changed)
    }

    pub(crate) fn set_dividend_yield(
        &mut self,
        e: &RisexEvents::SetDividendYield,
    ) -> Result<Applied, ReduceError> {
        let funding = &mut self.market_mut_or_err(e.marketId)?.funding;
        let dividend = i128::try_from(e.dividendYield).map_err(|_| MathError::Overflow)?;
        funding.accumulated = funding
            .accumulated
            .checked_sub(dividend)
            .ok_or(MathError::Overflow)?;
        Ok(Applied::Changed)
    }

    /// Fee tiers are stored per protocol; only the perps protocol's are held.
    pub(crate) fn update_fee_tier(
        &mut self,
        e: &RisexEvents::UpdateFeeTier,
    ) -> Result<Applied, ReduceError> {
        let user = self.user_or_err(&e.account)?;
        self.fee_tiers.insert(user, fee_tier!(e.newFeeTier));
        Ok(Applied::Changed)
    }

    pub(crate) fn update_relayer_fee_tier(
        &mut self,
        e: &RisexEvents::UpdateRelayerFeeTier,
    ) -> Applied {
        self.relayer_fee_tiers
            .insert(e.relayer, fee_tier!(e.newFeeTier));
        Applied::Changed
    }

    pub(crate) fn update_market_fee_tier(
        &mut self,
        e: &RisexEvents::UpdateMarketFeeTier,
    ) -> Applied {
        self.market_fee_tiers
            .insert(e.marketId, fee_tier!(e.newFeeTier));
        Applied::Changed
    }

    pub(crate) const fn update_default_maker_fee(
        &mut self,
        e: &RisexEvents::UpdateDefaultMakerFee,
    ) -> Applied {
        self.default_maker_fee = e.newDefaultMakerFeeBps;
        Applied::Changed
    }

    pub(crate) const fn update_default_taker_fee(
        &mut self,
        e: &RisexEvents::UpdateDefaultTakerFee,
    ) -> Applied {
        self.default_taker_fee = e.newDefaultTakerFeeBps;
        Applied::Changed
    }

    /// The first funding call of a market sets its cursors to that block's time and emits nothing
    /// (R§5.5). The first premium snapshot starts at that time, and nothing but a settlement, which
    /// carries the cursor itself, moves it afterwards.
    pub(crate) fn snapshot_premium_index(
        &mut self,
        e: &RisexEvents::SnapshotPremiumIndex,
    ) -> Result<Applied, ReduceError> {
        let start = u32::try_from(e.startTimestamp).map_err(|_| MathError::Overflow)?;
        if start != 0
            && self
                .markets
                .get(&e.marketId)
                .is_some_and(|market| market.funding.last_updated_at == 0)
        {
            self.market_mut_or_err(e.marketId)?.funding.last_updated_at = start;
            Ok(Applied::Changed)
        } else {
            Ok(Applied::Ignored)
        }
    }

    /// Contracts v0.1.31 (`setMarketUnlocked`): locking delists the market, after the oracle wrote the
    /// settlement price into both impact prices (`PerpsImpactPricesUpdated`, the log before). Unlocking
    /// relists it and restarts its funding, which emits nothing. No market was locked under v0.1.30
    /// (docs/audit/2026-11-release-v0.1.31.md), so one rule holds for both labels.
    pub(crate) fn set_market_lock(
        &mut self,
        e: &RisexEvents::SetMarketLock,
    ) -> Result<Applied, ReduceError> {
        // The contract locks and unlocks only a market it holds.
        self.market_or_err(e.marketId)?;
        if e.unlocked {
            let now = u32::try_from(self.now).map_err(|_| MathError::Overflow)?;
            self.market_mut_or_err(e.marketId)?.funding.restart(now);
        }
        self.market_oracle_event(e.marketId).delisted = !e.unlocked;
        Ok(Applied::Changed)
    }

    /// A marker after the liquidation order's own events. The liquidation flush refunds the excess of the
    /// raw surcharge that each slice charged; that its total equals the event fees is derived from the
    /// code (R§2.1) and confirmed on mainnet only for liquidations applied as one fill. One that closed
    /// a short in slices is therefore reported.
    pub(crate) fn liquidate(&mut self, e: &RisexEvents::Liquidate) -> Applied {
        let closed = (e.marketId, WideOrderId(e.orderId.to()).owner());
        if !self.sliced_closes.contains(&closed) {
            return Applied::Ignored;
        }
        self.mark_inexact(closed.0, closed.1, Inexact::TakerFlip);
        Applied::Changed
    }
}
