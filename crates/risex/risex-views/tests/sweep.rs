//! The sweep: every account's view in one pass, and the unhealthy ones.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::{
    ids::Side,
    margin::{Facts, Health},
    position::{MarginMode, Position},
    state::State,
};
use risex_views::{account_view, sweep, unhealthy};

/// An Isolated long of 2 bought at 125 with 51 of margin: its balance at the mark of 100 is 1.
fn isolated_closeout() -> Position {
    Position {
        quote: -250 * W,
        margin_mode: MarginMode::Isolated,
        isolated_balance: 51 * W as u128,
        ..base_position()
    }
}

/// Users 7 (the base case below maintenance), 8 (Isolated in closeout in market 2, healthy Cross in 1),
/// 9 (an order only), 10 (collateral only), 11 (a maker with a pending chunk in market 2).
fn five_users() -> State {
    let mut s = base(-47 * W);
    add_market(&mut s, 2);
    s.set_position(2, 8, isolated_closeout());
    s.set_position(M, 8, base_position());
    s.set_balance(USDC, 8, i(1000 * W));
    rest(&mut s, 9, Side::Buy, 10, 980);
    s.set_balance(USDC, 9, i(W));
    s.set_balance(USDC, 10, i(5 * W));
    rest_in(&mut s, 2, 11, Side::Sell, 3, 500, 1000, false);
    let mut book = s.take_book(2).unwrap();
    book.take(1000, 200, 0).unwrap();
    s.set_book(2, book);
    s.set_balance(USDC, 11, i(50 * W));
    s
}

#[test]
fn sweep_equals_account_view_for_every_user() {
    let s = five_users();
    let views = sweep(&s);
    assert_eq!(
        views.iter().map(|v| v.user).collect::<Vec<_>>(),
        [7, 8, 9, 10, 11]
    );
    for view in &views {
        assert_eq!(*view, account_view(&s, view.user), "user {}", view.user);
    }
    // The pending chunk of user 11 reached its view: short 0.2 at 100.
    let maker = &views[4].markets[0];
    assert_eq!((maker.market, maker.position.size), (2, -W / 5));
    assert_eq!(views[1].markets.len(), 2);
}

#[test]
fn flat_account_with_collateral_is_swept() {
    let views = sweep(&five_users());
    let flat = &views[3];
    assert!(flat.markets.is_empty());
    assert_eq!(flat.total, Some(Facts::default()));
    assert_eq!(flat.cross_health, Some(Health::Healthy));
}

#[test]
fn account_with_only_an_order_is_swept() {
    let views = sweep(&five_users());
    let orders_only = &views[2];
    assert_eq!(orders_only.markets.len(), 1);
    assert_eq!(orders_only.markets[0].buy, u(W / 100));
    assert_eq!(orders_only.cross_health, Some(Health::Healthy));
}

#[test]
fn unhealthy_lists_cross_and_isolated() {
    let views = sweep(&five_users());
    assert_eq!(
        unhealthy(&views),
        [
            (7, None, Health::Liquidatable),
            (8, Some(2), Health::Closeout)
        ]
    );
}

#[test]
fn market_without_a_book_makes_every_swept_account_unknown() {
    let mut s = five_users();
    add_market(&mut s, 3);
    s.take_book(3);
    let views = sweep(&s);
    for view in &views {
        assert_eq!(*view, account_view(&s, view.user), "user {}", view.user);
        assert_eq!(view.total, None, "user {}", view.user);
    }
}
