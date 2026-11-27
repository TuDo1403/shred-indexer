//! The perps markets and the per-account settings the perps manager, the funding contract and the fee manager
//! emit: opening and config, lock, funding, fee tiers, leverage, margin mode, isolated balance, resting gaps and
//! liquidation markers.

use crate::{
    book::Book,
    gaps::Gaps,
    ids::WideOrderId,
    math::{MathError, WAD},
    perps::Perps,
    position::{MarginMode, to_uint112},
    reduce::{Applied, Inexact, ReduceError},
    shared::Shared,
    state::{CustomFee, FeeTier, Funding, Market},
};
use alloy::primitives::{Address, U256};
use risex_abi::RisexEvents;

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

impl Perps {
    /// A market opened: its config, its book on the grid the event names, and its feeds.
    pub(crate) fn open_market(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::OpenMarket_0,
    ) -> Result<Applied, ReduceError> {
        if self.markets.contains_key(&e.marketId) {
            return self.set_market_config(
                shared,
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
        shared.seed_market_oracle(e.marketId);
        self.opened_markets.push(e.marketId);
        Ok(Applied::Changed)
    }

    /// The market to write, reported as touched: the one way an event writes a market's fields, so that a new
    /// event that writes one is reported without anyone remembering to (see `touched.rs`).
    fn market_mut_or_err(
        &mut self,
        shared: &mut Shared,
        id: u16,
    ) -> Result<&mut Market, ReduceError> {
        shared.touch_market(id);
        self.markets
            .get_mut(&id)
            .ok_or(ReduceError::UnknownMarket(id))
    }

    pub(crate) fn set_market_config(
        &mut self,
        shared: &mut Shared,
        id: u16,
        max_leverage: u8,
        quote_token: Address,
        maintenance_margin_factor: U256,
    ) -> Result<Applied, ReduceError> {
        let market = self.market_mut_or_err(shared, id)?;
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
        shared: &mut Shared,
        e: &RisexEvents::UpdateLeverage,
    ) -> Result<Applied, ReduceError> {
        let user = shared.user_or_err(&e.account)?;
        // The event carries leverage in WAD; the position stores the whole number in a uint8.
        // @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:212 setLeverage
        // Diverges: a fraction of a whole leverage is an error where the contract truncates it
        // before the call; it then emits the stored whole number, so no event carries a fraction.
        let (whole, fraction) = e.newLeverage.div_rem(U256::from(WAD));
        let leverage = u8::try_from(whole)
            .ok()
            .filter(|_| fraction.is_zero())
            .ok_or(ReduceError::LeverageNotAByte(e.newLeverage))?;
        self.position_mut(shared, e.marketId, user).leverage = leverage;
        Ok(Applied::Changed)
    }

    pub(crate) fn update_margin_mode(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::UpdateMarginMode,
    ) -> Result<Applied, ReduceError> {
        let user = shared.user_or_err(&e.account)?;
        let mode = match e.newMarginMode {
            0 => MarginMode::Cross,
            1 => MarginMode::Isolated,
            other => return Err(ReduceError::UnknownMarginMode(other)),
        };
        // The isolated balance is not written here (R§2.11).
        self.position_mut(shared, e.marketId, user).margin_mode = mode;
        Ok(Applied::Changed)
    }

    pub(crate) fn update_isolated_margin_balance(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::UpdateIsolatedPositionMarginBalance,
    ) -> Result<Applied, ReduceError> {
        let user = shared.user_or_err(&e.account)?;
        let balance = to_uint112(e.newBalance)?;
        // An earmark only: collateral does not move (R§2.12).
        self.position_mut(shared, e.marketId, user).isolated_balance = balance;
        // The absolute balance: whatever credit was missed before is in it.
        self.set_isolated_unknown(shared, e.marketId, user, false);
        Ok(Applied::Changed)
    }

    /// The keeper backfill stores the struct it emits (M§4.7).
    pub(crate) fn resting_gaps_backfilled(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::RestingGapsBackfilled,
    ) -> Result<Applied, ReduceError> {
        let user = shared.user_or_err(&e.account)?;
        self.seed_gaps(
            shared,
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
        shared: &mut Shared,
        e: &RisexEvents::SettleFundingRate,
    ) -> Result<Applied, ReduceError> {
        let funding = Funding {
            accumulated: i128::try_from(e.newAccumulated).map_err(|_| MathError::Overflow)?,
            current_rate: i128::try_from(e.fundingRate).map_err(|_| MathError::Overflow)?,
            last_updated_at: u32::try_from(e.endTimestamp).map_err(|_| MathError::Overflow)?,
        };
        self.market_mut_or_err(shared, e.marketId)?.funding = funding;
        Ok(Applied::Changed)
    }

    pub(crate) fn set_dividend_yield(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::SetDividendYield,
    ) -> Result<Applied, ReduceError> {
        let funding = &mut self.market_mut_or_err(shared, e.marketId)?.funding;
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
        shared: &mut Shared,
        e: &RisexEvents::UpdateFeeTier,
    ) -> Result<Applied, ReduceError> {
        let user = shared.user_or_err(&e.account)?;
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
        shared: &mut Shared,
        e: &RisexEvents::SnapshotPremiumIndex,
    ) -> Result<Applied, ReduceError> {
        let start = u32::try_from(e.startTimestamp).map_err(|_| MathError::Overflow)?;
        if start != 0
            && self
                .markets
                .get(&e.marketId)
                .is_some_and(|market| market.funding.last_updated_at == 0)
        {
            self.market_mut_or_err(shared, e.marketId)?
                .funding
                .last_updated_at = start;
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
        shared: &mut Shared,
        e: &RisexEvents::SetMarketLock,
    ) -> Result<Applied, ReduceError> {
        // The contract locks and unlocks only a market it holds.
        self.market_or_err(e.marketId)?;
        if e.unlocked {
            let now = u32::try_from(shared.now).map_err(|_| MathError::Overflow)?;
            self.market_mut_or_err(shared, e.marketId)?
                .funding
                .restart(now);
        }
        shared.market_oracle_event(e.marketId).delisted = !e.unlocked;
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
