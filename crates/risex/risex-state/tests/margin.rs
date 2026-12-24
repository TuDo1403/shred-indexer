//! The contract's margin numbers as pure functions of mirrored inputs (M§5.1, M§5.2, M§5.4).
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{I256, U256};
use risex_state::{
    gaps::Gaps,
    margin::{Facts, Health, MarketInput, balances, health, isolated, market_facts},
    position::{MarginMode, Position},
    sol::LibMarginTotals,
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
        margin_scale: 0,
        trading_halted: false,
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
            halted_profit: I256::ZERO,
        }
    );
}

/// A trusted maker's scale takes a share of the skew's margin; the reserve of its orders and the margin of the
/// position alone stay whole, and so does everything Isolated.
#[test]
fn a_margin_scale_applies_to_the_cross_skew_alone() {
    let mut m = base();
    m.margin_scale = 500_000;
    let (full, half) = (market_facts(&base()).unwrap(), market_facts(&m).unwrap());
    // Skew 3 at 100: 30 of initial margin at leverage 10 and 4 of maintenance, and 1 of reserve.
    assert_eq!((half.im, half.mm), (u(15 + 1), u(2)));
    assert_eq!(half.position_mm, full.position_mm);
    let mut iso = isolated_base();
    iso.margin_scale = 500_000;
    assert_eq!(market_facts(&iso), market_facts(&isolated_base()));
    assert_eq!(isolated(&iso), isolated(&isolated_base()));
}

/// The profit of a market whose trading is halted backs no new risk; a loss there still counts, and the balance
/// health is judged by does not change.
#[test]
fn a_halted_markets_profit_is_not_free() {
    let mut m = base();
    m.trading_halted = true;
    let halted = market_facts(&m).unwrap();
    assert_eq!(halted.halted_profit, i(50));
    let (open, shut) = (
        balances(i(100), &market_facts(&base()).unwrap()).unwrap(),
        balances(i(100), &halted).unwrap(),
    );
    assert_eq!(shut.cross_balance, open.cross_balance);
    assert_eq!((open.free_cross, shut.free_cross), (u(113), u(63)));
    m.mark = u(50);
    let losing = market_facts(&m).unwrap();
    assert_eq!((losing.unsettled, losing.halted_profit), (i(-50), i(0)));
    let mut iso = isolated_base();
    iso.trading_halted = true;
    assert_eq!(market_facts(&iso), market_facts(&isolated_base()));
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
    LibMarginTotals::add(&mut total, &market_facts(&m).unwrap()).unwrap();
    let b = balances(i(100), &total).unwrap();
    assert_eq!(b.collateral, i(99));
    assert_eq!(b.cross_balance, i(149));
    assert_eq!(b.free_cross, u(118));
}

#[test]
fn facts_add_up_over_markets() {
    let mut total = Facts::default();
    LibMarginTotals::add(&mut total, &market_facts(&base()).unwrap()).unwrap();
    LibMarginTotals::add(&mut total, &market_facts(&isolated_base()).unwrap()).unwrap();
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
}
