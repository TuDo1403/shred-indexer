//! Oracle events through the reducer: the mark follows them, and `OracleData` checks it (M§2).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::U256;
use common::*;
use risex_state::reduce::{Applied, ReduceError};

fn e18(n: u64) -> U256 {
    U256::from(n) * U256::from(10u64.pow(18))
}
fn tenths(n: u64) -> U256 {
    U256::from(n) * U256::from(10u64.pow(17))
}

/// Market 1 bound to two feeds at 100 and 100.2 (stamped 850 s), impact prices 99 and 102, EMA +1: at
/// block time 1000 the mark is 100.5.
fn seeded() -> risex_state::state::State {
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

#[test]
fn mark_follows_the_events() {
    let prices = seeded().prices(M).unwrap();
    assert_eq!(prices.mark, tenths(1005));
    assert_eq!(prices.index, e18(100));
}

#[test]
fn oracle_data_checkpoint_passes() {
    let mut s = seeded();
    assert_eq!(
        s.apply(&ORACLE, &oracle_data(M, tenths(1005), e18(100))),
        Ok(Applied::Ignored)
    );
}

#[test]
fn oracle_data_checkpoint_fails() {
    let mut s = seeded();
    let mirrored = s.prices(M).map(Box::new);
    let mark = tenths(1005) + U256::from(1);
    assert_eq!(
        s.apply(&ORACLE, &oracle_data(M, mark, e18(100))),
        Err(ReduceError::MarkCheckpoint {
            market: M,
            mirrored,
            mark,
            index: e18(100),
        })
    );
}

#[test]
fn oracle_data_of_a_seeded_market_with_no_price_fails() {
    let mut s = seeded();
    s.begin_block(1001);
    assert!(matches!(
        s.apply(&ORACLE, &oracle_data(M, tenths(1005), e18(100))),
        Err(ReduceError::MarkCheckpoint { mirrored: None, .. })
    ));
}

#[test]
fn oracle_data_before_any_seed_is_ignored() {
    let mut s = state();
    s.begin_block(1000);
    let data = oracle_data(M, tenths(1005), e18(100));
    assert_eq!(s.apply(&ORACLE, &data), Ok(Applied::Ignored));
    // Inputs of the market have appeared, but not its feeds: still not seeded.
    s.apply(&ORACLE, &impact(M, e18(99), e18(102))).unwrap();
    assert_eq!(s.apply(&ORACLE, &data), Ok(Applied::Ignored));
    s.apply(&ORACLE, &feeds_configured(M, MARK_FEED, INDEX_FEED))
        .unwrap();
    s.apply(&STORK, &value_update(INDEX_FEED, 850 * NS, 100 * W))
        .unwrap();
    assert_eq!(s.apply(&ORACLE, &data), Ok(Applied::Ignored));
}

#[test]
fn value_update_from_another_contract_is_ignored() {
    let mut s = seeded();
    let before = s.clone();
    assert_eq!(
        s.apply(&STRANGER, &value_update(INDEX_FEED, 900 * NS, 7 * W)),
        Ok(Applied::Ignored)
    );
    assert_eq!(
        s.apply(&STRANGER, &impact(M, e18(1), e18(2))),
        Ok(Applied::Ignored)
    );
    assert_eq!(s, before);
}

#[test]
fn stale_feed_after_a_later_block() {
    let mut s = seeded();
    s.begin_block(1001);
    assert_eq!(s.prices(M), None);
}

#[test]
fn feed_policy_events_are_applied() {
    let mut s = seeded();
    s.apply(&ORACLE, &fallback(INDEX_FEED, e18(99), 990 * NS))
        .unwrap();
    s.apply(&ORACLE, &fallback_only(INDEX_FEED, true)).unwrap();
    assert_eq!(s.prices(M).unwrap().index, e18(99));
    s.apply(&ORACLE, &halt(INDEX_FEED, true)).unwrap();
    assert_eq!(s.prices(M), None);
    s.apply(&ORACLE, &halt(INDEX_FEED, false)).unwrap();
    s.apply(&ORACLE, &fallback_only(INDEX_FEED, false)).unwrap();
    // Ten seconds of freshness: the Stork stamp of 850 s is stale and the fallback of 990 s is served.
    s.apply(&ORACLE, &feed_configured(INDEX_FEED, 10)).unwrap();
    assert_eq!(s.prices(M).unwrap().index, e18(99));
}

#[test]
fn a_negative_stork_value_is_kept_signed() {
    let mut s = seeded();
    s.apply(&STORK, &value_update(INDEX_FEED, 850 * NS, -W))
        .unwrap();
    assert_eq!(s.oracle().feed(&INDEX_FEED).unwrap().stork_value, i(-W));
}

#[test]
fn events_alone_do_not_seed_a_market() {
    // Every input of the mark has appeared in an event, but the market's and the feeds' earlier state was
    // never read: no mark, and the checkpoint has nothing to be checked against.
    let mut s = state();
    for event in [
        feeds_configured(M, MARK_FEED, INDEX_FEED),
        impact(M, e18(99), e18(102)),
        premium_ema(M, W),
    ] {
        s.apply(&ORACLE, &event).unwrap();
    }
    for feed in [INDEX_FEED, MARK_FEED] {
        s.apply(&STORK, &value_update(feed, 850 * NS, 100 * W))
            .unwrap();
    }
    s.begin_block(1000);
    assert_eq!(s.prices(M), None);
    assert!(!s.oracle().is_seeded(M));
    assert_eq!(
        s.apply(&ORACLE, &oracle_data(M, e18(1), e18(1))),
        Ok(Applied::Ignored)
    );
}

#[test]
fn a_registered_feed_is_known() {
    // `FeedRegistered` announces a new feed, whose policy is all zero: it is known from then on.
    let x = alloy::primitives::B256::repeat_byte(9);
    let mut s = seeded();
    let registered = risex_abi::Event::Risex(risex_abi::RisexEventsEvents::FeedRegistered(
        risex_abi::RisexEvents::FeedRegistered { priceId: x },
    ));
    s.apply(&ORACLE, &registered).unwrap();
    s.apply(&STORK, &value_update(x, 850 * NS, 100 * W))
        .unwrap();
    s.apply(&ORACLE, &feeds_configured(M, x, INDEX_FEED))
        .unwrap();
    assert!(s.prices(M).is_some());
}

const NEW_FEED: alloy::primitives::B256 = alloy::primitives::B256::repeat_byte(9);

/// The seeded market, its mark feed rebound to a feed that was only just registered.
fn rebound_to_a_registered_feed() -> risex_state::state::State {
    let mut s = seeded();
    let registered = risex_abi::Event::Risex(risex_abi::RisexEventsEvents::FeedRegistered(
        risex_abi::RisexEvents::FeedRegistered { priceId: NEW_FEED },
    ));
    s.apply(&ORACLE, &registered).unwrap();
    s.apply(&ORACLE, &feeds_configured(M, NEW_FEED, INDEX_FEED))
        .unwrap();
    s
}

#[test]
fn a_registered_feed_without_a_stork_observation_is_not_seeded() {
    // Registration says the policy is zero, not what Stork holds for the id: a mark from a Stork value of
    // zero would be the fallback's or none, and the checkpoint would fail on a guess.
    let mut s = rebound_to_a_registered_feed();
    assert!(!s.oracle().is_seeded(M));
    assert_eq!(s.prices(M), None);
    assert_eq!(
        s.apply(&ORACLE, &oracle_data(M, e18(1), e18(1))),
        Ok(Applied::Ignored)
    );
    s.apply(&STORK, &value_update(NEW_FEED, 850 * NS, 100 * W))
        .unwrap();
    assert!(s.oracle().is_seeded(M));
    assert!(s.prices(M).is_some());
}

#[test]
fn a_fallback_price_does_not_seed_a_registered_feed() {
    let mut s = rebound_to_a_registered_feed();
    s.apply(&ORACLE, &fallback(NEW_FEED, e18(100), 990 * NS))
        .unwrap();
    assert!(!s.oracle().is_seeded(M));
}

#[test]
fn a_registered_fallback_only_feed_is_seeded() {
    let mut s = rebound_to_a_registered_feed();
    s.apply(&ORACLE, &fallback_only(NEW_FEED, true)).unwrap();
    assert!(s.oracle().is_seeded(M));
}

#[test]
fn a_registered_halted_feed_is_seeded() {
    let mut s = rebound_to_a_registered_feed();
    s.apply(&ORACLE, &halt(NEW_FEED, true)).unwrap();
    assert!(s.oracle().is_seeded(M));
}
