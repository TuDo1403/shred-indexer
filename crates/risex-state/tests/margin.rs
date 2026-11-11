//! The contract's margin numbers as pure functions of mirrored inputs (M§5.1, M§5.2, M§5.4).
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{I256, U256};
use risex_state::{
    gaps::Gaps,
    margin::{
        CLOSEOUT_MARGIN_FACTOR, Facts, Health, MarketInput, balances, health, isolated,
        market_facts, reserve, skew,
    },
    position::{MarginMode, Position},
};

const E18: i128 = 1_000_000_000_000_000_000;
/// `ceil(2 * 100 / 75)` in WAD.
const POSITION_MM: u128 = 2_666_666_666_666_666_667;

fn u(n: i128) -> U256 {
    U256::from(n * E18)
}
fn i(n: i128) -> I256 {
    I256::try_from(n * E18).unwrap()
}

/// Cross, long 2 at an entry of 75, leverage 10, funding 3 per unit owed, mark 100; resting buys 1 and
/// sells 5; a bid gap of 1.
fn base() -> MarketInput {
    MarketInput {
        position: Position {
            size: 2 * E18,
            quote: -150 * E18,
            leverage: 10,
            ..Position::default()
        },
        pnl: I256::ZERO,
        buy: u(1),
        sell: u(5),
        order_notional: U256::ZERO,
        gaps: Gaps {
            bid: E18 as u128,
            ask: 0,
        },
        mark: u(100),
        accumulated_funding: 3 * E18,
        maintenance_margin_factor: u(75),
    }
}

fn isolated_base() -> MarketInput {
    let mut m = base();
    m.position.margin_mode = MarginMode::Isolated;
    m.position.isolated_balance = 20 * E18 as u128;
    m.order_notional = u(400);
    m
}

#[test]
fn skew_takes_the_worse_side() {
    assert_eq!(skew(2 * E18, u(1), u(5)), Ok(u(3)));
    assert_eq!(skew(-2 * E18, u(1), u(5)), Ok(u(7)));
}

#[test]
fn reserve_rounds_each_side_up() {
    let half = U256::from(E18 / 2);
    assert_eq!(
        reserve(Gaps { bid: 3, ask: 3 }, half, half),
        Ok(U256::from(4))
    );
}

#[test]
fn cross_facts() {
    let facts = market_facts(&base()).unwrap();
    assert_eq!(
        facts,
        Facts {
            pnl: I256::ZERO,
            funding: i(6),
            unsettled: i(50),
            usage: U256::ZERO,
            im: u(31),
            mm: u(4),
            position_mm: U256::from(POSITION_MM),
        }
    );
}

#[test]
fn isolated_usage() {
    let facts = market_facts(&isolated_base()).unwrap();
    assert_eq!(
        facts,
        Facts {
            usage: u(20 + 40 + 1),
            ..Facts::default()
        }
    );
}

#[test]
fn pnl_is_carried_in_both_modes() {
    for mut m in [base(), isolated_base()] {
        m.pnl = i(5);
        assert_eq!(market_facts(&m).unwrap().pnl, i(5));
    }
}

#[test]
fn isolated_position() {
    let position = isolated(&isolated_base()).unwrap();
    assert_eq!(position.balance, i(20 + 50 - 6));
    assert_eq!(position.mm, U256::from(POSITION_MM));
    assert_eq!(position.im, u(20));
}

#[test]
fn balances_follow_the_fold() {
    let mut total = Facts::default();
    let mut m = base();
    m.pnl = i(5);
    total.add(&market_facts(&m).unwrap()).unwrap();
    let b = balances(i(100), &total).unwrap();
    assert_eq!(b.collateral, i(99));
    assert_eq!(b.cross_balance, i(149));
    assert_eq!(b.free_cross, u(118));
}

#[test]
fn facts_add_up_over_markets() {
    let mut total = Facts::default();
    total.add(&market_facts(&base()).unwrap()).unwrap();
    total.add(&market_facts(&isolated_base()).unwrap()).unwrap();
    assert_eq!((total.im, total.usage, total.funding), (u(31), u(61), i(6)));
}

#[test]
fn free_cross_floors_at_zero() {
    let total = market_facts(&base()).unwrap();
    assert_eq!(balances(i(-200), &total).unwrap().free_cross, U256::ZERO);
}

#[test]
fn health_thresholds() {
    let margin = u(9);
    let wei = |n: i128| I256::try_from(n).unwrap();
    assert_eq!(health(i(9), margin), Ok(Health::Healthy));
    assert_eq!(health(wei(9 * E18 - 1), margin), Ok(Health::Liquidatable));
    assert_eq!(
        health(wei(5_999_999_999_999_999_995), margin),
        Ok(Health::Liquidatable)
    );
    assert_eq!(
        health(wei(5_999_999_999_999_999_994), margin),
        Ok(Health::Closeout)
    );
    assert_eq!(health(wei(-1), margin), Ok(Health::Closeout));
    assert_eq!(health(I256::ZERO, U256::ZERO), Ok(Health::Healthy));
    assert_eq!(CLOSEOUT_MARGIN_FACTOR, 666_666_666_666_666_666);
}
