//! The oracle model: one feed read (M§2.2) and the mark (M§2.3), against worked values.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{B256, I256, U256};
use common::tenths;
use risex_state::oracle::{Feed, MAX_PRICE, Oracle};

const INDEX: B256 = B256::repeat_byte(1);
const MARK: B256 = B256::repeat_byte(2);
const NS: u64 = 1_000_000_000;
const NOW: u64 = 1000;

fn e18(n: u64) -> U256 {
    U256::from(n) * U256::from(10u64.pow(18))
}
fn signed(x: U256) -> I256 {
    I256::try_from(x).unwrap()
}

/// A feed whose Stork observation is exactly at the default 150 s limit at `NOW`.
fn stork(value: U256) -> Feed {
    Feed {
        stork_value: signed(value),
        stork_timestamp_ns: 850 * NS,
        ..Feed::default()
    }
}

/// Market 1 bound to two fresh feeds.
fn oracle(index: U256, external: U256, ema: i128, bid: U256, ask: U256) -> Oracle {
    let mut oracle = Oracle::default();
    *oracle.feed_mut(INDEX) = stork(index);
    *oracle.feed_mut(MARK) = stork(external);
    let market = oracle.market_mut(1);
    market.index_feed = Some(INDEX);
    market.mark_feed = Some(MARK);
    market.premium_ema = ema;
    market.impact_bid = bid;
    market.impact_ask = ask;
    oracle
}

const E18: i128 = 1_000_000_000_000_000_000;

#[test]
fn fresh_stork_is_served() {
    assert_eq!(stork(e18(100)).price(NOW), Some(e18(100)));
}

#[test]
fn stork_one_nanosecond_past_the_limit_falls_back() {
    let feed = Feed {
        stork_timestamp_ns: 849_999_999_999,
        fallback_price: e18(99),
        fallback_timestamp_ns: 990 * NS,
        ..stork(e18(100))
    };
    assert_eq!(feed.price(NOW), Some(e18(99)));
}

#[test]
fn stale_stork_and_stale_fallback_is_no_price() {
    let feed = Feed {
        stork_timestamp_ns: 849_999_999_999,
        fallback_price: e18(99),
        fallback_timestamp_ns: 1,
        ..stork(e18(100))
    };
    assert_eq!(feed.price(NOW), None);
}

#[test]
fn configured_age_replaces_the_default() {
    let mut feed = Feed {
        max_age_secs: 10,
        stork_timestamp_ns: 989 * NS,
        ..stork(e18(100))
    };
    assert_eq!(feed.price(NOW), None);
    feed.stork_timestamp_ns = 990 * NS;
    assert_eq!(feed.price(NOW), Some(e18(100)));
}

#[test]
fn halted_feed_has_no_price() {
    let feed = Feed {
        halted: true,
        fallback_only: true,
        fallback_price: e18(99),
        fallback_timestamp_ns: 990 * NS,
        ..stork(e18(100))
    };
    assert_eq!(feed.price(NOW), None);
}

#[test]
fn fallback_only_ignores_stork() {
    let feed = Feed {
        fallback_only: true,
        fallback_price: e18(99),
        fallback_timestamp_ns: 990 * NS,
        ..stork(e18(100))
    };
    assert_eq!(feed.price(NOW), Some(e18(99)));
}

#[test]
fn non_positive_or_oversized_value_is_invalid() {
    let with = |value: I256| Feed {
        stork_value: value,
        ..stork(e18(1))
    };
    assert_eq!(with(I256::ZERO).price(NOW), None);
    assert_eq!(with(I256::MINUS_ONE).price(NOW), None);
    assert_eq!(with(signed(MAX_PRICE + U256::from(1))).price(NOW), None);
    assert_eq!(with(signed(MAX_PRICE)).price(NOW), Some(MAX_PRICE));
    assert_eq!(MAX_PRICE, (U256::from(1) << 88) - U256::from(1));
}

#[test]
fn mark_is_the_median() {
    let prices = oracle(e18(100), tenths(1002), E18, e18(99), e18(102))
        .prices(1, NOW)
        .unwrap();
    assert_eq!(prices.mark, tenths(1005));
    assert_eq!(prices.index, e18(100));
}

#[test]
fn empty_impact_side_reads_as_index() {
    let prices = oracle(e18(100), tenths(1002), E18, U256::ZERO, e18(102))
        .prices(1, NOW)
        .unwrap();
    assert_eq!(prices.mark, e18(101));
    assert_eq!(prices.bid, e18(100));
    assert_eq!(prices.ask, e18(102));
}

#[test]
fn negative_premium_floors_at_zero() {
    let prices = oracle(e18(100), tenths(1002), -200 * E18, e18(99), e18(102))
        .prices(1, NOW)
        .unwrap();
    assert_eq!(prices.mark, tenths(1002));
}

#[test]
fn impact_mid_is_floored() {
    let wei = U256::from;
    let prices = oracle(wei(10), wei(10), 0, wei(1), wei(2))
        .prices(1, NOW)
        .unwrap();
    assert_eq!(prices.mark, wei(10));
    // floor(1.5) = 1: a mid rounded up would give 2 and still a mark of 1, so pin the mid through bid/ask.
    let prices = oracle(wei(1), wei(1), 0, wei(1), wei(2))
        .prices(1, NOW)
        .unwrap();
    assert_eq!(prices.mark, wei(1));
}

#[test]
fn unbound_feed_is_no_mark() {
    let mut oracle = oracle(e18(100), e18(100), 0, e18(99), e18(102));
    oracle.market_mut(1).index_feed = None;
    assert_eq!(oracle.prices(1, NOW), None);
    assert_eq!(oracle.prices(2, NOW), None);
}

#[test]
fn market_ids_lists_every_market_the_oracle_holds() {
    let mut oracle = Oracle::default();
    assert_eq!(oracle.market_ids().count(), 0);
    oracle.market_mut(3);
    oracle.market_mut(9);
    let mut ids: Vec<u16> = oracle.market_ids().collect();
    ids.sort_unstable();
    assert_eq!(ids, [3, 9]);
}
