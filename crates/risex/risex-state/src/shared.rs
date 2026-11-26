use crate::{
    math::MathError,
    reduce::{Applied, ReduceError},
    state::State,
};
use alloy::primitives::{I256, U256};
use risex_abi::RisexEvents;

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
