//! A delisted market (contracts v0.1.31): `SetMarketLock(m, false)` freezes its oracle at the settlement price
//! the delist wrote into both impact prices, and `SetMarketLock(m, true)` relists it and restarts its funding.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::U256;
use common::*;
use risex_state::{
    oracle::Prices,
    reduce::Applied,
    state::{Funding, State},
};

fn e18(n: u64) -> U256 {
    U256::from(n) * U256::from(10u64.pow(18))
}

/// Market 21's settlement price on mainnet, block 27,529,181.
fn settlement() -> U256 {
    U256::from(744_326_747_909_999_000_000_u128)
}

fn frozen() -> Prices {
    let p = settlement();
    Prices {
        index: p,
        mark: p,
        bid: p,
        ask: p,
    }
}

/// Market 1 bound to two feeds at 100 and 100.2 (stamped 850 s), impact prices 99 and 102, EMA +1: at
/// block time 1000 the mark is 100.5.
fn seeded() -> State {
    let mut s = state();
    seed_oracle(&mut s);
    for event in [
        feeds_configured(M, MARK_FEED, INDEX_FEED),
        impact(M, e18(99), e18(102)),
        premium_ema(M, W),
    ] {
        assert_eq!(s.apply(&ORACLE, &event), Ok(Applied::Changed));
    }
    for event in [
        value_update(INDEX_FEED, 850 * NS, 100 * W),
        value_update(MARK_FEED, 850 * NS, 1002 * W / 10),
    ] {
        assert_eq!(s.apply(&STORK, &event), Ok(Applied::Changed));
    }
    s.begin_block(1000);
    s
}

/// The delist as mainnet's transaction emits it: the settlement price into both impact prices, then the lock.
fn delisted() -> State {
    let mut s = seeded();
    let p = settlement();
    assert_eq!(s.apply(&ORACLE, &impact(M, p, p)), Ok(Applied::Changed));
    assert_eq!(
        s.apply(&PM, &set_market_lock(M, false)),
        Ok(Applied::Changed)
    );
    s
}

#[test]
fn delisted_prices_are_the_settlement_price() {
    let s = delisted();
    assert!(s.oracle().market(M).unwrap().delisted);
    assert_eq!(s.prices(M), Some(frozen()));
}

#[test]
fn delisted_prices_ignore_halted_feeds() {
    let mut s = delisted();
    assert_eq!(
        s.apply(&ORACLE, &halt(INDEX_FEED, true)),
        Ok(Applied::Changed)
    );
    // The mark feed's observation (850 s) is long past its 150 s limit, and it has no fallback.
    s.begin_block(100_000);
    assert_eq!(s.prices(M), Some(frozen()));
}

#[test]
fn oracle_data_of_a_delisted_market_passes() {
    let mut s = delisted();
    s.begin_block(100_000);
    let p = settlement();
    assert_eq!(
        s.apply(&ORACLE, &oracle_data(M, p, p)),
        Ok(Applied::Ignored)
    );
}

#[test]
fn relist_uses_live_prices_again() {
    let mut s = delisted();
    assert_eq!(
        s.apply(&PM, &set_market_lock(M, true)),
        Ok(Applied::Changed)
    );
    assert!(!s.oracle().market(M).unwrap().delisted);
    // The relist's `syncImpactPriceCache` writes live impact prices after the lock event.
    assert_eq!(
        s.apply(&ORACLE, &impact(M, e18(99), e18(102))),
        Ok(Applied::Changed)
    );
    let prices = s.prices(M).unwrap();
    assert_eq!(prices.mark, tenths(1005));
    assert_eq!(prices.index, e18(100));
}

#[test]
fn relist_restarts_funding_at_block_time() {
    let mut s = delisted();
    let mut market = s.market(M).unwrap().clone();
    market.funding = Funding {
        accumulated: 5 * W,
        current_rate: 7,
        last_updated_at: 900,
    };
    s.set_market(M, market);
    s.begin_block(5_000);
    assert_eq!(
        s.apply(&PM, &set_market_lock(M, true)),
        Ok(Applied::Changed)
    );
    // `restartFunding` seeds both cursors at the block time and keeps `accumulated` (and the rate).
    assert_eq!(
        s.market(M).unwrap().funding,
        Funding {
            accumulated: 5 * W,
            current_rate: 7,
            last_updated_at: 5_000,
        }
    );
}

#[test]
fn set_market_lock_of_another_emitter_is_ignored() {
    let mut s = seeded();
    assert_eq!(
        s.apply(&STRANGER, &set_market_lock(M, false)),
        Ok(Applied::Ignored)
    );
    assert!(!s.oracle().market(M).unwrap().delisted);
}

#[test]
fn delisted_round_trips_in_a_snapshot() {
    let s = delisted();
    let (_, back) = risex_store::decode(&encoded(&s)).unwrap();
    assert!(back.oracle().market(M).unwrap().delisted);
    assert_eq!(back, s);
}
