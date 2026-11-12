//! The market view: prices, funding, best prices and depth to a price.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::{ids::Side, state::State};
use risex_views::{market_view, size_until_price};

/// Bids of 10 steps at 99 and 20 at 99.5; asks of 30 steps at 100.5 and 40 at 101. Users 1 to 4.
fn two_sided() -> State {
    let mut s = state();
    rest(&mut s, 1, Side::Buy, 10, 990);
    rest(&mut s, 2, Side::Buy, 20, 995);
    rest(&mut s, 3, Side::Sell, 30, 1005);
    rest(&mut s, 4, Side::Sell, 40, 1010);
    s
}

/// `steps` steps as a size.
fn steps(steps: i128) -> alloy::primitives::U256 {
    u(steps * W / 1000)
}

#[test]
fn best_prices_come_from_open_orders() {
    let view = market_view(&two_sided(), M).unwrap();
    assert_eq!(view.best_bid, Some(u(995 * W / 10)));
    assert_eq!(view.best_ask, Some(u(1005 * W / 10)));
}

#[test]
fn prices_funding_and_open_interest_are_the_markets() {
    let mut s = two_sided();
    let mut m = market();
    m.open_interest = 42;
    m.funding.accumulated = -7;
    s.set_market(M, m.clone());
    let view = market_view(&s, M).unwrap();
    assert_eq!(view.market, M);
    assert_eq!(view.prices, s.prices(M));
    assert_eq!(view.prices.unwrap().mark, u(100 * W));
    assert_eq!(view.external_mark, Some(u(100 * W)));
    assert_eq!(view.funding, m.funding);
    assert_eq!(view.open_interest, 42);
}

#[test]
fn fully_matched_level_is_not_best() {
    let mut s = two_sided();
    take(&mut s, 995, 20);
    assert_eq!(market_view(&s, M).unwrap().best_bid, Some(u(99 * W)));
}

#[test]
fn level_with_both_sides_does_not_cross() {
    let mut s = two_sided();
    // The asks at 100.5 are taken and not settled; a bid then rests on the same level.
    take(&mut s, 1005, 30);
    rest(&mut s, 5, Side::Buy, 7, 1005);
    let view = market_view(&s, M).unwrap();
    assert_eq!(view.best_bid, Some(u(1005 * W / 10)));
    assert_eq!(view.best_ask, Some(u(101 * W)));
    assert_eq!(
        size_until_price(&s, M, Side::Sell, u(1005 * W / 10)),
        Some(u(0))
    );
    assert_eq!(
        size_until_price(&s, M, Side::Buy, u(1005 * W / 10)),
        Some(steps(7))
    );
}

#[test]
fn size_until_price_sums_levels_to_the_bound() {
    let mut s = two_sided();
    take(&mut s, 995, 5);
    let bids = |price| size_until_price(&s, M, Side::Buy, u(price)).unwrap();
    assert_eq!(bids(996 * W / 10), u(0));
    // The bound is inclusive, and matched steps are not open.
    assert_eq!(bids(995 * W / 10), steps(15));
    assert_eq!(bids(990 * W / 10 + 1), steps(15));
    assert_eq!(bids(99 * W), steps(25));
    assert_eq!(bids(0), steps(25));
    let asks = |price| size_until_price(&s, M, Side::Sell, u(price)).unwrap();
    assert_eq!(asks(1005 * W / 10 - 1), u(0));
    assert_eq!(asks(1005 * W / 10), steps(30));
    assert_eq!(asks(200 * W), steps(70));
}

#[test]
fn empty_side_has_no_best_price() {
    let mut s = state();
    rest(&mut s, 1, Side::Buy, 10, 990);
    let view = market_view(&s, M).unwrap();
    assert_eq!(view.best_ask, None);
    assert_eq!(size_until_price(&s, M, Side::Sell, u(200 * W)), Some(u(0)));
}

#[test]
fn market_without_a_book_has_no_best_price() {
    let mut s = two_sided();
    s.take_book(M);
    let view = market_view(&s, M).unwrap();
    assert!(view.prices.is_some());
    assert_eq!((view.best_bid, view.best_ask), (None, None));
    assert_eq!(size_until_price(&s, M, Side::Buy, u(0)), None);
}

#[test]
fn stale_feed_has_no_prices() {
    let mut s = two_sided();
    s.begin_block(NOW + 151);
    let view = market_view(&s, M).unwrap();
    assert_eq!((view.prices, view.external_mark), (None, None));
    assert!(view.best_bid.is_some());
}

#[test]
fn unknown_market_is_none() {
    assert_eq!(market_view(&two_sided(), 2), None);
    assert_eq!(size_until_price(&two_sided(), 2, Side::Buy, u(0)), None);
}
