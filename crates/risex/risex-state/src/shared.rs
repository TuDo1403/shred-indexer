//! What every protocol's part of the state shares, and the handlers of the oracle events.
//!
//! [`Shared`] holds the contracts, the block's time, the mirrored oracle, the account registry, the collateral
//! balances and the manager's limits, and the report of what a transaction touched. A protocol's handlers get
//! `&mut Shared` beside their own part and write these fields through its setters, which report what the
//! margin fold reads (`tests/touched.rs`); the fields are `pub(crate)`, so a direct write is not reported.

use crate::{
    HashMap,
    limits::{Limits, Token},
    math::MathError,
    oracle::{Feed, MarketOracle, Oracle, Prices},
    reduce::{Applied, ReduceError},
    state::Contracts,
    touched::{Collected, Report},
    wire::ordered_map,
};
use alloy::primitives::{Address, B256, I256, U256};
use risex_abi::RisexEvents;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The fields every protocol's part reaches (see the module header).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) struct Shared {
    pub(crate) contracts: Contracts,
    /// Timestamp of the block being reduced, seconds: the one input of the mark no event carries.
    pub(crate) now: u64,
    /// The mirrored oracle inputs of the mark.
    pub(crate) oracle: Oracle,
    #[serde(serialize_with = "ordered_map")]
    pub(crate) user_ids: HashMap<Address, u32>,
    /// The registry's other direction, to reject a second address for one id.
    #[serde(serialize_with = "ordered_map")]
    pub(crate) accounts: HashMap<u32, Address>,
    #[serde(serialize_with = "ordered_map")]
    pub(crate) balances: HashMap<(Address, u32), I256>,
    /// Every token a balance was ever written in: what an account's collateral is summed over, without
    /// a pass over all balances. Ordered, so that its encoding is the same on every run.
    pub(crate) balance_tokens: BTreeSet<Address>,
    /// The collateral tokens followed: each one's decimals, and the manager's balance of it.
    #[serde(serialize_with = "ordered_map")]
    pub(crate) tokens: HashMap<Address, Token>,
    /// The manager's withdrawal limits and the policy they are derived from.
    pub(crate) limits: Limits,
    /// What the transactions applied since the last [`crate::state::State::take_touched`] touched, while a
    /// caller asked for it. Not state: not encoded, not compared, not cloned.
    #[serde(skip)]
    pub(crate) touch: Report<Collected>,
}

impl Shared {
    pub(crate) fn new(contracts: Contracts) -> Self {
        Self {
            contracts,
            now: 0,
            oracle: Oracle::default(),
            user_ids: HashMap::default(),
            accounts: HashMap::default(),
            balances: HashMap::default(),
            balance_tokens: BTreeSet::new(),
            tokens: HashMap::default(),
            limits: Limits::default(),
            touch: Report::default(),
        }
    }

    pub(crate) fn touch_user(&mut self, user: u32) {
        if self.touch.on {
            self.touch.lists.touched.users.push(user);
        }
    }

    /// Reports a user whose spot balance or order changed.
    pub(crate) fn touch_spot(&mut self, user: u32) {
        if self.touch.on {
            self.touch.lists.touched.spot.push(user);
        }
    }

    /// Reports every user of `users`, while reporting is on.
    pub(crate) fn touch_users(&mut self, users: impl IntoIterator<Item = u32>) {
        if self.touch.on {
            self.touch.lists.touched.users.extend(users);
        }
    }

    pub(crate) fn touch_market(&mut self, market: u16) {
        if self.touch.on {
            self.touch.lists.touched.markets.push(market);
        }
    }

    const fn touch_oracle(&mut self) {
        if self.touch.on {
            self.touch.lists.touched.oracle = true;
        }
    }

    /// Notes that a feed was written. Its markets are named when the lists are taken ([`Shared::resolve_feeds`]).
    fn touch_feed(&mut self, id: &B256) {
        if self.touch.on {
            let feeds = &mut self.touch.lists.feeds;
            if feeds.last() != Some(id) {
                feeds.push(*id);
            }
        }
    }

    /// Adds to the touched markets those bound, now, to the feeds written since the last take. The result is
    /// the one a lookup at each write gives: a market's feeds are written only through `market_oracle_event`
    /// and `seed_market_oracle`, which report the market itself, or through `oracle_mut`, which sets the oracle
    /// flag, so a market bound or unbound between a feed's write and here is reported either way.
    pub(crate) fn resolve_feeds(&mut self) {
        let collected = &mut self.touch.lists;
        if !collected.feeds.is_empty() {
            collected
                .touched
                .markets
                .extend(self.oracle.markets_of_any(&collected.feeds));
            collected.feeds.clear();
        }
    }

    /// The feed an event names, reported as touching the markets bound to it.
    fn feed_event(&mut self, id: B256) -> &mut Feed {
        self.touch_feed(&id);
        self.oracle.feed_event(id)
    }

    /// The feed, for seeding, reported as touching the markets bound to it.
    fn seed_feed(&mut self, id: B256) -> &mut Feed {
        self.touch_feed(&id);
        self.oracle.feed_mut(id)
    }

    /// The market's oracle inputs an event names, reported as touching the market.
    pub(crate) fn market_oracle_event(&mut self, market: u16) -> &mut MarketOracle {
        self.touch_market(market);
        self.oracle.market_event(market)
    }

    /// The market's oracle inputs, for seeding, reported as touching the market.
    pub(crate) fn seed_market_oracle(&mut self, market: u16) -> &mut MarketOracle {
        self.touch_market(market);
        self.oracle.market_mut(market)
    }

    /// Sets the timestamp of the block whose logs are applied next (see `State::begin_block`).
    pub(crate) const fn begin_block(&mut self, timestamp: u64) {
        // The time is an input of every market's mark (a feed that is too old gives none).
        if timestamp != self.now {
            self.touch_oracle();
        }
        self.now = timestamp;
    }

    /// The mirrored oracle, to write: every write to it goes through here, so that it is reported.
    pub(crate) const fn oracle_mut(&mut self) -> &mut Oracle {
        self.touch_oracle();
        &mut self.oracle
    }

    /// Index, mark and impact prices of a market at the current block's timestamp. `None` = no mark.
    pub(crate) fn prices(&self, market: u16) -> Option<Prices> {
        self.oracle.prices(market, self.now)
    }

    /// The price of the market's mark feed at the current block's timestamp (see [`Oracle::external_mark`]).
    pub(crate) fn external_mark(&self, market: u16) -> Option<U256> {
        self.oracle.external_mark(market, self.now)
    }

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

    /// Contracts v0.1.32: the impact check tripped or cleared. The mark is served as before; what a halted market
    /// changes is in [`crate::margin::market_facts`].
    pub(crate) fn trading_halt_updated(&mut self, e: &RisexEvents::TradingHaltUpdated) -> Applied {
        self.market_oracle_event(e.marketId).trading_halted = e.halted;
        Applied::Changed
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
