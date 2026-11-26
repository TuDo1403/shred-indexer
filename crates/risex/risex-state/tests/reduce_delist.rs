//! A delisted market (contracts v0.1.31): `SetMarketLock(m, false)` freezes its oracle at the settlement price
//! the delist wrote into both impact prices, and `SetMarketLock(m, true)` relists it and restarts its funding.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{I256, U256};
use common::*;
use risex_state::{
    oracle::Prices,
    position::{MarginMode, Position},
    reduce::{Applied, ReduceError},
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

/// `getPerpsExternalMarkPrice` of a delisted market is the settlement price too (`_feedRead`), with the mark
/// feed halted and stale.
#[test]
fn delisted_external_mark_is_the_settlement_price() {
    let mut s = delisted();
    assert_eq!(
        s.apply(&ORACLE, &halt(MARK_FEED, true)),
        Ok(Applied::Changed)
    );
    s.begin_block(100_000);
    assert_eq!(s.external_mark(M), Some(settlement()));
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
fn locking_or_unlocking_a_market_the_state_does_not_hold_is_an_error() {
    for unlocked in [false, true] {
        let mut s = seeded();
        assert_eq!(
            s.apply(&PM, &set_market_lock(99, unlocked)),
            Err(ReduceError::UnknownMarket(99))
        );
        assert!(s.oracle().market(99).is_none());
    }
}

#[test]
fn delisted_round_trips_in_a_snapshot() {
    let s = delisted();
    let (_, back) =
        rise_store::decode::<State>(&encoded(&s), &risex_state::reducer_version()).unwrap();
    assert!(back.oracle().market(M).unwrap().delisted);
    assert_eq!(back, s);
}

// Settling a delisted market's positions (`settleDelisted`): each closes at the settlement price with no fee.

/// The market's accumulated funding, which the settlement charges up to.
const FUNDING_NOW: i128 = 3_000_000_000_000_000;

/// [`delisted`] with funding accumulated to [`FUNDING_NOW`] and `p` held by ALICE (user 7).
fn delisted_holding(p: Position) -> State {
    let mut s = delisted();
    let mut market = s.market(M).unwrap().clone();
    market.funding.accumulated = FUNDING_NOW;
    s.set_market(M, market);
    seed(&mut s, 7, p);
    s
}

/// A long of 2 bought for 1,000 is sold at `P_s`: quote `mulWad(2e18, P_s)` = 1,488.653495819998, so the
/// realized profit is 488.653495819998. Its funding is settled up to now, so none is owed.
#[test]
fn settled_long_closes_at_the_settlement_price() {
    let mut s = delisted_holding(Position {
        size: 2 * W,
        quote: -1_000 * W,
        last_funding: FUNDING_NOW,
        ..Position::default()
    });
    let pnl: i128 = 488_653_495_819_998_000_000;
    assert_eq!(
        s.apply(&PM, &delisted_settled(M, 7, 2 * W, pnl)),
        Ok(Applied::Changed)
    );
    assert_eq!(s.position(M, 7).size, 0);
    assert_eq!(s.market(M).unwrap().open_interest, 0);
    assert_eq!(s.balance(USDC, 7), i(pnl));
}

/// A short of 0.001 + 1 wei, sold for 0.8: `|size| × P_s` is not a whole number of wei, and the buy back
/// pays it rounded up (`mulWadUp`), 744326747909999745 rather than ...744: the profit is one wei less than
/// with `mulWad`.
#[test]
fn settled_short_rounds_the_quote_up() {
    let size = 1_000_000_000_000_001;
    let mut s = delisted_holding(Position {
        size: -size,
        quote: 800_000_000_000_000_000,
        last_funding: FUNDING_NOW,
        ..Position::default()
    });
    let up: i128 = 55_673_252_090_000_255;
    assert_eq!(
        s.apply(&PM, &delisted_settled(M, 7, -size, up)),
        Ok(Applied::Changed)
    );
    assert_eq!(s.balance(USDC, 7), i(up));
    assert_eq!(
        s.position(M, 7),
        Position {
            last_funding: FUNDING_NOW,
            ..Position::default()
        }
    );
}

/// An Isolated position closes as a Cross one does: the same fill, its profit to the user's balance, and its
/// earmarked balance released.
#[test]
fn settled_isolated_long_releases_its_balance() {
    let mut s = delisted_holding(Position {
        size: 2 * W,
        quote: -1_000 * W,
        last_funding: FUNDING_NOW,
        leverage: 5,
        margin_mode: MarginMode::Isolated,
        isolated_balance: 200 * W as u128,
    });
    let pnl: i128 = 488_653_495_819_998_000_000;
    assert_eq!(
        s.apply(&PM, &delisted_settled(M, 7, 2 * W, pnl)),
        Ok(Applied::Changed)
    );
    let p = s.position(M, 7);
    assert_eq!((p.size, p.isolated_balance), (0, 0));
    assert_eq!(s.balance(USDC, 7), i(pnl));
}

#[test]
fn settlement_pnl_mismatch_is_an_error() {
    let mut s = delisted_holding(Position {
        size: 2 * W,
        quote: -1_000 * W,
        last_funding: FUNDING_NOW,
        ..Position::default()
    });
    let before = s.clone();
    let pnl: i128 = 488_653_495_819_998_000_000;
    assert_eq!(
        s.apply(&PM, &delisted_settled(M, 7, 2 * W, pnl + 1)),
        Err(ReduceError::DelistSettlement {
            market: M,
            user: 7,
            mirrored: Some(i(pnl)),
            event: i(pnl + 1),
        })
    );
    // Nothing was written.
    assert_eq!(s, before);
}

#[test]
fn settlement_on_a_live_market_is_an_error() {
    let mut s = seeded();
    seed(
        &mut s,
        7,
        Position {
            size: 2 * W,
            quote: -1_000 * W,
            ..Position::default()
        },
    );
    assert_eq!(
        s.apply(&PM, &delisted_settled(M, 7, 2 * W, 5)),
        Err(ReduceError::DelistSettlement {
            market: M,
            user: 7,
            mirrored: None,
            event: I256::try_from(5).unwrap(),
        })
    );
}
