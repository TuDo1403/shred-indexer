//! The oracle's mark price, from the five inputs its events announce.
//!
//! Follows `docs/research/2026-11-mark-price-margin.md` (M§2). The only input no event carries is the block
//! timestamp, which decides whether a feed observation is still fresh; it is a parameter here.
//!
//! @sol-file src/libraries/oracles/LibStorkFeed.sol

use crate::{
    HashMap, HashSet,
    sol::{FixedPointMathLib::avg, LibMarkPrice::median3},
    wire::{ordered_map, ordered_set},
};

use alloy::primitives::{B256, I256, U256};
use serde::{Deserialize, Serialize};

/// The freshness limit of a feed whose `maxAgeSeconds` is 0.
///
/// @sol :29 `DEFAULT_MAX_AGE_SECONDS`
const DEFAULT_MAX_AGE_SECS: u16 = 150;

/// The largest price a feed may serve: `type(uint88).max`.
pub const MAX_PRICE: U256 = U256::from_limbs([u64::MAX, (1 << 24) - 1, 0, 0]);

const NS_PER_SEC: u128 = 1_000_000_000;

/// One price feed: its Stork observation, the oracle's fallback observation, and the feed's policy.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Feed {
    /// Stork's `quantizedValue`, WAD.
    pub stork_value: I256,
    /// Stork's observation time, Unix nanoseconds.
    pub stork_timestamp_ns: u64,
    /// The fallback price, WAD.
    pub fallback_price: U256,
    /// The fallback's observation time, Unix nanoseconds.
    pub fallback_timestamp_ns: u64,
    /// Seconds an observation stays fresh. 0 selects `DEFAULT_MAX_AGE_SECS`.
    pub max_age_secs: u16,
    /// A halted feed serves nothing. Wins over `fallback_only`.
    pub halted: bool,
    /// Stork is not consulted.
    pub fallback_only: bool,
}

impl Feed {
    /// The price the feed serves at block time `now` (seconds), `None` where the contract reverts (M§2.2).
    ///
    /// @sol :326 getPrice
    /// @sol :334 getPrice
    /// @sol :422 `_orFallback`
    /// @sol :434 `_fallback`
    /// @sol :454 `_offPrimary`
    /// @sol :466 `_isFallbackOnly`
    /// @sol :531 `_ageNs`
    /// @sol :489 `_narrow`
    /// @sol :510 `_validate`
    /// @sol :524 resolveMaxAge
    /// @sol :538 `_secondsToNs`
    /// Diverges: the per-transaction pin is not modelled: a Stork update logged after a transaction's first
    /// oracle read is seen here and not by the contract. No recorded transaction carries both.
    pub fn price(&self, now: u64) -> Option<U256> {
        if self.halted {
            return None;
        }
        let limit = if self.max_age_secs == 0 {
            DEFAULT_MAX_AGE_SECS
        } else {
            self.max_age_secs
        };
        let valid = |price: U256, timestamp_ns: u64| {
            !price.is_zero()
                && price <= MAX_PRICE
                && u128::from(timestamp_ns) + u128::from(limit) * NS_PER_SEC
                    >= u128::from(now) * NS_PER_SEC
        };
        if !self.fallback_only
            && self.stork_value.is_positive()
            && valid(self.stork_value.into_raw(), self.stork_timestamp_ns)
        {
            return Some(self.stork_value.into_raw());
        }
        valid(self.fallback_price, self.fallback_timestamp_ns).then_some(self.fallback_price)
    }
}

/// The oracle's per-market inputs of the mark.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct MarketOracle {
    /// Stored impact bid, WAD. 0 = empty side.
    pub impact_bid: U256,
    /// Stored impact ask, WAD. 0 = empty side.
    pub impact_ask: U256,
    /// The premium EMA, a signed WAD price difference.
    pub premium_ema: i128,
    /// Price id of the index feed. `None` = not bound.
    pub index_feed: Option<B256>,
    /// Price id of the external mark feed. `None` = not bound.
    pub mark_feed: Option<B256>,
    /// Delisted (contracts v0.1.31, `price.delisted`): every price is the settlement price the delist wrote
    /// into both impact prices, and no feed is read.
    pub delisted: bool,
    /// Trading halted by the oracle's impact check (contracts v0.1.32, `price.tradingHalted`). No price reads it.
    pub trading_halted: bool,
}

/// What `getPerpsPrices` returns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Prices {
    /// The index price.
    pub index: U256,
    /// The mark price.
    pub mark: U256,
    /// The impact bid, the index when the side is empty.
    pub bid: U256,
    /// The impact ask, the index when the side is empty.
    pub ask: U256,
}

/// The mirrored oracle: feeds by price id, markets by id.
///
/// An event sets the fields it carries, but it does not say what the others held before it. So a feed or
/// a market is only *seeded* once its whole state is known: read from storage through [`Oracle::feed_mut`]
/// / [`Oracle::market_mut`], or, for a feed, announced as new by `FeedRegistered`. Without that there is no
/// mark: a price computed from a default age limit or default impact prices would be a guess. A feed's
/// Stork observation is not part of either: see [`Oracle::is_seeded`].
#[derive(Default, Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Oracle {
    #[serde(serialize_with = "ordered_map")]
    feeds: HashMap<B256, Feed>,
    #[serde(serialize_with = "ordered_map")]
    markets: HashMap<u16, MarketOracle>,
    #[serde(serialize_with = "ordered_set")]
    seeded_feeds: HashSet<B256>,
    #[serde(serialize_with = "ordered_set")]
    seeded_markets: HashSet<u16>,
}

impl Oracle {
    /// The id of every market the oracle holds inputs for, in no particular order.
    pub fn market_ids(&self) -> impl Iterator<Item = u16> + '_ {
        self.markets.keys().copied()
    }

    /// The feed with this price id, if any event or seed named it.
    pub fn feed(&self, id: &B256) -> Option<&Feed> {
        self.feeds.get(id)
    }

    /// The feed with this price id, for seeding: inserted empty when absent, and seeded from now on.
    pub fn feed_mut(&mut self, id: B256) -> &mut Feed {
        self.seeded_feeds.insert(id);
        self.feeds.entry(id).or_default()
    }

    /// The feed an event names, inserted empty when absent. Does not seed it.
    pub(crate) fn feed_event(&mut self, id: B256) -> &mut Feed {
        self.feeds.entry(id).or_default()
    }

    /// The markets whose index feed or mark feed is `feed`.
    // shortcut: a scan of every market's two feed ids, tens of nanoseconds at 54 markets; index it if markets
    // pass a few hundred.
    pub fn markets_of(&self, feed: &B256) -> impl Iterator<Item = u16> + '_ {
        let feed = *feed;
        self.markets
            .iter()
            .filter(move |(_, m)| m.index_feed == Some(feed) || m.mark_feed == Some(feed))
            .map(|(&id, _)| id)
    }

    /// The markets whose index feed or mark feed is any of `feeds`, found in one pass over the markets.
    pub(crate) fn markets_of_any<'a>(
        &'a self,
        feeds: &'a [B256],
    ) -> impl Iterator<Item = u16> + 'a {
        let bound = |feed: Option<B256>| feed.is_some_and(|feed| feeds.contains(&feed));
        self.markets
            .iter()
            .filter(move |(_, m)| bound(m.index_feed) || bound(m.mark_feed))
            .map(|(&id, _)| id)
    }

    /// The market's oracle inputs, if any event or seed named it.
    pub fn market(&self, id: u16) -> Option<&MarketOracle> {
        self.markets.get(&id)
    }

    /// Whether the market's trading is halted; false for a market the oracle does not hold.
    pub fn trading_halted(&self, id: u16) -> bool {
        self.market(id).is_some_and(|m| m.trading_halted)
    }

    /// The market's oracle inputs, for seeding: inserted empty when absent, and seeded from now on.
    pub fn market_mut(&mut self, id: u16) -> &mut MarketOracle {
        self.seeded_markets.insert(id);
        self.markets.entry(id).or_default()
    }

    /// The market an event names, inserted empty when absent. Does not seed it.
    pub(crate) fn market_event(&mut self, id: u16) -> &mut MarketOracle {
        self.markets.entry(id).or_default()
    }

    /// Whether everything the market's mark depends on is known: the market is seeded, and both feeds it
    /// is bound to are, each with its Stork observation. A delisted market reads no feed, so it needs none.
    pub fn is_seeded(&self, market: u16) -> bool {
        self.seeded_markets.contains(&market)
            && self.markets.get(&market).is_some_and(|m| {
                m.delisted
                    || [m.index_feed, m.mark_feed]
                        .iter()
                        .all(|id| id.is_some_and(|id| self.feed_known(&id)))
            })
    }

    /// A seeded feed whose Stork observation is known. Seeding a feed gives its policy, and a registered
    /// feed was never read: a real observation has a non-zero timestamp, so zero means none was imported
    /// and no `ValueUpdate` has come. A halted feed has no price and a fallback-only feed does not read
    /// Stork, so both are known without it.
    fn feed_known(&self, id: &B256) -> bool {
        self.seeded_feeds.contains(id)
            && self
                .feeds
                .get(id)
                .is_some_and(|f| f.stork_timestamp_ns != 0 || f.halted || f.fallback_only)
    }

    /// Index, mark and normalized impact prices at block time `now` (M§2.3). `None` when the market is not
    /// seeded (see [`Oracle::is_seeded`]), or a feed has no price: the contract's views revert there.
    ///
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:87 getPerpsPrices
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:247 `_viewFeeds`
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:294 `_prices`
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:307 `_mark`
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:319 `_median`
    /// @sol src/libraries/oracles/LibMarkPrice.sol:84 impactPrices
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:259 `_frozenPrices`
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:287 `_settlementPrice`
    pub fn prices(&self, market: u16, now: u64) -> Option<Prices> {
        if !self.is_seeded(market) {
            return None;
        }
        self.prices_of_seeded(market, now)
    }

    /// The price of the market's mark feed at block time `now` (`getPerpsExternalMarkPrice`); for a delisted
    /// market, the settlement price, with no feed read. `None` when the market's oracle is not seeded or the
    /// feed has no price.
    ///
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:363 getPerpsExternalMarkPrice
    /// @sol src/protocols/oracles/extensions/OraclePerps.sol:269 `_feedRead`
    pub fn external_mark(&self, market: u16, now: u64) -> Option<U256> {
        if !self.is_seeded(market) {
            return None;
        }
        let m = self.market(market)?;
        if m.delisted {
            return Some(m.impact_bid);
        }
        self.feed(&m.mark_feed?)?.price(now)
    }

    /// [`Oracle::prices`] for a market the caller has just found [`Oracle::is_seeded`]: the check is not
    /// made again.
    pub(crate) fn prices_of_seeded(&self, market: u16, now: u64) -> Option<Prices> {
        let m = self.markets.get(&market)?;
        if m.delisted {
            // The settlement price, which the delist wrote into both impact prices.
            let price = m.impact_bid;
            return Some(Prices {
                index: price,
                mark: price,
                bid: price,
                ask: price,
            });
        }
        let index = self.feeds.get(&m.index_feed?)?.price(now)?;
        let external = self.feeds.get(&m.mark_feed?)?.price(now)?;
        let or_index = |stored: U256| if stored.is_zero() { index } else { stored };
        let (bid, ask) = (or_index(m.impact_bid), or_index(m.impact_ask));
        // A served price is at most 2^88 - 1, so neither the signed sum nor its conversions can overflow.
        let p1 = I256::from_raw(index) + I256::unchecked_from(m.premium_ema);
        let p1 = if p1.is_negative() {
            U256::ZERO
        } else {
            p1.into_raw()
        };
        let p2 = avg(bid, ask);
        Some(Prices {
            index,
            mark: median3(p1, p2, external),
            bid,
            ask,
        })
    }
}
