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
    book::BookError, ids::RestingOrderId, limits::Bucket, math::MathError, oracle::Prices,
    spot::Spot, state::State,
};
use alloy::primitives::{Address, I256, Log, U256};
use risex_abi::{Event, RisexEventsEvents as Ev};
use serde::{Deserialize, Serialize};

/// Why a position is not exact.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Inexact {
    /// A taker placement crossed the position through zero to the other side and was not applied: the
    /// position, its owner's collateral balance and the market's open interest are all stale (R§5.1). Also set,
    /// with the placement applied, for a liquidation that bought a short exactly to zero in slices: there the
    /// fee totals are derived, not confirmed. And, with the fill applied, for a partial reduce of an Isolated
    /// position whose margin balance is unknown: what it realizes may depend on that balance.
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
    /// A spot `BalanceUpdated` whose old balance is not the mirror's: an event that moved it was missed or booked
    /// wrong. The event's new balance is taken, so the error is reported once.
    #[error("spot balance of user {user} in {token}: mirrored {mirrored}, event {event}")]
    SpotBalance {
        /// The token.
        token: Address,
        /// The account's user id.
        user: u32,
        /// What the mirror held.
        mirrored: I256,
        /// `oldBalance` of the event.
        event: I256,
    },
    /// The spot protocol gives back more trading fees than the mirror holds: a collection was missed.
    #[error("spot fees collected in {token} are {mirrored}, the event takes {event}")]
    SpotFees {
        /// The token.
        token: Address,
        /// What the mirror holds.
        mirrored: U256,
        /// What the event takes, WAD.
        event: U256,
    },
}

impl State {
    /// Applies one decoded log. `emitter` is the log's address: an event is acted on only when it comes from the
    /// contract that owns it. This is the event table: each arm names the emitter that owns the event and calls
    /// the method that holds its rule, grouped below by the file it belongs to. What is left goes to the spot
    /// part's own table (`Spot::apply`).
    #[expect(
        clippy::too_many_lines,
        reason = "the event table: one arm per event, each calling the method that holds its rule"
    )]
    pub fn apply(&mut self, emitter: &Address, event: &Event) -> Result<Applied, ReduceError> {
        let c = self.shared.contracts;
        let (shared, perps, spot) = (&mut self.shared, &mut self.perps, &mut self.spot);
        let event = match event {
            Event::Risex(event) => event,
            Event::Stork(e) => {
                if *emitter != c.stork {
                    return Ok(Applied::Ignored);
                }
                return Ok(shared.stork_value_updated(e));
            }
            Event::Transfer(e) => return shared.token_transfer(emitter, e),
        };
        match event {
            Ev::FallbackPriceUpdated(e) if *emitter == c.oracle => {
                Ok(shared.fallback_price_updated(e))
            }
            Ev::FeedHaltUpdated(e) if *emitter == c.oracle => Ok(shared.feed_halt_updated(e)),
            Ev::FeedFallbackOnlyUpdated(e) if *emitter == c.oracle => {
                Ok(shared.feed_fallback_only_updated(e))
            }
            Ev::FeedConfigured(e) if *emitter == c.oracle => Ok(shared.feed_configured(e)),
            Ev::PerpsFeedsConfigured(e) if *emitter == c.oracle => {
                Ok(shared.perps_feeds_configured(e))
            }
            Ev::PerpsImpactPricesUpdated(e) if *emitter == c.oracle => {
                Ok(shared.perps_impact_prices_updated(e))
            }
            Ev::PerpsPremiumEmaUpdated(e) if *emitter == c.oracle => {
                shared.perps_premium_ema_updated(e)
            }
            Ev::TradingHaltUpdated(e) if *emitter == c.oracle => Ok(shared.trading_halt_updated(e)),
            Ev::FeedRegistered(e) if *emitter == c.oracle => Ok(shared.feed_registered(e)),
            Ev::OracleData(e) if *emitter == c.oracle => shared.oracle_data(e),
            Ev::OnTakeLevel_1(e) if *emitter == c.perps_manager => perps.on_take_level(shared, e),
            Ev::PlaceOrder(e) if *emitter == c.orders_manager && e.protocol == c.perps_manager => {
                perps.place_order(shared, e)
            }
            Ev::CancelOrder(e) if *emitter == c.orders_manager && e.protocol == c.perps_manager => {
                perps.cancel_order(shared, e)
            }
            Ev::ReduceOnlyOrderAdjusted(e)
                if *emitter == c.orders_manager && e.protocol == c.perps_manager =>
            {
                perps.reduce_only_order_adjusted(shared, e)
            }
            Ev::SettlementProgressed(e)
                if *emitter == c.orders_manager && e.protocol == c.perps_manager =>
            {
                perps.settlement_progressed(shared, e)
            }
            Ev::OnSettleMakerChunk_1(e) if *emitter == c.perps_manager => {
                perps.settle_maker_chunk(shared, e)
            }
            Ev::MatchOtcOrder(e) if *emitter == c.perps_manager => perps.match_otc_order(shared, e),
            Ev::DepositedCollateral(e) if *emitter == c.collateral_manager => {
                shared.move_collateral(&e.receiver, e.token, e.amount, false)
            }
            // The debited account is the sender, wherever the tokens went (R§2.9).
            Ev::WithdrawnCollateral(e) if *emitter == c.collateral_manager => {
                shared.move_collateral(&e.sender, e.token, e.amount, true)
            }
            // Which bucket it is, `limits_synced` says.
            Ev::ConfigUpdated(e) if *emitter == c.collateral_manager => Ok(shared
                .bucket_configured(Bucket {
                    enabled: e.config.enabled,
                    capacity: e.config.capacity,
                    refill_per_block: e.config.refillPerBlock,
                })),
            Ev::SupportedCollateralToken(e) if *emitter == c.collateral_manager => {
                shared.collateral_token_listed(e.token, e.isSupported)
            }
            Ev::PolicyUpdated(e) if *emitter == c.collateral_limit_keeper => {
                Ok(shared.policy_updated(e))
            }
            Ev::LimitsSynced(e) if *emitter == c.collateral_limit_keeper => {
                shared.limits_synced(e.tvl)
            }
            Ev::CollectedLiquidationFees(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                shared.collect_liquidation_fees(e)
            }
            Ev::UpdateLeverage(e) if *emitter == c.perps_manager => {
                perps.update_leverage(shared, e)
            }
            Ev::UpdateMarginMode(e) if *emitter == c.perps_manager => {
                perps.update_margin_mode(shared, e)
            }
            Ev::UpdateIsolatedPositionMarginBalance(e) if *emitter == c.perps_manager => {
                perps.update_isolated_margin_balance(shared, e)
            }
            Ev::RestingGapsBackfilled(e) if *emitter == c.perps_manager => {
                perps.resting_gaps_backfilled(shared, e)
            }
            Ev::SettleFundingRate(e) if *emitter == c.funding => {
                perps.settle_funding_rate(shared, e)
            }
            Ev::SetDividendYield(e) if *emitter == c.funding => perps.set_dividend_yield(shared, e),
            Ev::AccountRegistered(e) if *emitter == c.account_registry => {
                shared.account_registered(e)
            }
            Ev::UpdateFeeTier(e) if *emitter == c.fee_manager && e.protocol == c.perps_manager => {
                perps.update_fee_tier(shared, e)
            }
            Ev::UpdateRelayerFeeTier(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                Ok(perps.update_relayer_fee_tier(e))
            }
            Ev::UpdateMarketFeeTier(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                Ok(perps.update_market_fee_tier(e))
            }
            Ev::UpdateDefaultMakerFee(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                Ok(perps.update_default_maker_fee(e))
            }
            Ev::UpdateDefaultTakerFee(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                Ok(perps.update_default_taker_fee(e))
            }
            Ev::UpdateGrowthDiscount(e)
                if *emitter == c.fee_manager && e.protocol == c.perps_manager =>
            {
                perps.set_growth_discount(e.marketId, e.newDiscountBps);
                Ok(Applied::Changed)
            }
            Ev::SnapshotPremiumIndex(e) if *emitter == c.funding => {
                perps.snapshot_premium_index(shared, e)
            }
            // A market the state holds keeps its grid: the stored step size and step price come from the
            // book config, which emits nothing (R§5.3), so the event's are not taken over a seeded pair.
            Ev::OpenMarket_0(e) if *emitter == c.perps_manager => perps.open_market(shared, e),
            Ev::SetMarketLock(e) if *emitter == c.perps_manager => perps.set_market_lock(shared, e),
            Ev::DelistedPositionSettled(e) if *emitter == c.perps_manager => {
                perps.settle_delisted(shared, e)
            }
            Ev::UpdateMarketConfig_0(e) if *emitter == c.perps_manager => perps.set_market_config(
                shared,
                e.marketId,
                e.newConfig.maxLeverage,
                e.newConfig.quote,
                e.newConfig.maintenanceMarginFactor.to(),
            ),
            Ev::Liquidate(e) if *emitter == c.perps_manager => perps.liquidate(shared, e),
            Ev::ADL(e) if *emitter == c.perps_manager => perps.auto_deleverage(shared, e),
            Ev::Upgraded(e) if *emitter == c.perps_manager => Ok(perps.upgraded(e)),
            Ev::SetTrustedMaker(e) if *emitter == c.perps_manager => {
                Ok(perps.set_trusted_maker(shared, e))
            }
            Ev::SetMakerMarginScale(e) if *emitter == c.perps_manager => {
                perps.set_maker_scale(shared, e.userId, e.scale);
                Ok(Applied::Changed)
            }
            // Takeover and RiskResolution are markers after the events that carry the change: a takeover closes
            // the target's whole position, which realizes the same whether or not its steps release;
            // CollectedFees and DeductedFees of perps, CollectedBuilderFees and CollateralTransferred touch no state
            // held here (R§2.4 to R§2.6, R§2.10). Not yet reduced:
            // SetInterestRate, SetFundingDampener, SetFundingClamp.
            // Last, so that a perps event pays nothing for spot.
            _ => spot.as_mut().map_or(Ok(Applied::Ignored), |spot| {
                spot.apply(shared, emitter, event)
            }),
        }
    }

    /// Call after the last log of a transaction. A taker accumulator still open is `DanglingTakerFill`; it is
    /// dropped either way, so one bad transaction does not poison the next.
    pub fn end_tx(&mut self) -> Result<(), ReduceError> {
        let perps = self.perps.end_tx();
        let spot = self.spot.as_mut().and_then(Spot::end_tx);
        self.shared.end_limits();
        perps.or(spot).map_or(Ok(()), Err)
    }

    /// Decodes and applies every log of one transaction in order, then ends the transaction. A log that
    /// does not decode is not an event of ours: it is skipped, and its position is reported, so that a caller that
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
        std::mem::take(&mut self.perps.inexact)
    }
}
