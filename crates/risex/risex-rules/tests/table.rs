//! The table, its passes, and its rows.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, I256};
use risex_rules::{
    Cost, Kind, Level, Owner, RULES, Rule, Venue, Verdict, check_all, check_cheap, owners,
};
use risex_state::{
    HashSet,
    book::Book,
    position::MarginMode,
    spot::{Spot, SpotMarket},
    state::{Market, State},
};
use risex_testkit::one_market::*;
use risex_views::account_view;

const EQUITY: &str = "account.equity_not_negative";
/// A second token. It sorts after [`USDC`].
const OTHER: Address = Address::repeat_byte(1);

fn equity(state: &State, user: u32) -> Verdict {
    let rule = RULES.iter().find(|rule| rule.id == EQUITY).unwrap();
    (rule.check)(state, Owner::Account(user))
}

/// [`USER`] Isolated, long 2 bought for `quote`, with 20 of its own margin and 100 of Cross collateral.
fn isolated(quote: i128) -> State {
    let mut s = state();
    s.set_balance(USDC, USER, i(100 * W));
    let mut position = base_position();
    position.margin_mode = MarginMode::Isolated;
    position.isolated_balance = 20 * W as u128;
    position.quote = quote;
    s.set_position(M, USER, position);
    s
}

/// Makes `user`'s collateral over two tokens not fit, so that its balances are unknown.
fn overflow(state: &mut State, user: u32) {
    // Two tokens the manager does not follow, so that no pool's sum takes these in.
    state.set_balance(OTHER, user, I256::MAX);
    state.set_balance(Address::repeat_byte(2), user, I256::MAX);
}

#[test]
fn an_account_above_zero_holds() {
    assert_eq!(equity(&base(100 * W), USER), Verdict::Holds);
}

#[test]
fn a_cross_balance_below_zero_breaks_the_equity_rule() {
    // -100 of collateral against the position's 50 of unsettled profit.
    let verdict = equity(&base(-100 * W), USER);
    assert!(matches!(verdict, Verdict::Broken(_)), "{verdict:?}");
}

#[test]
fn an_isolated_balance_below_zero_breaks_it_too() {
    let s = isolated(-300 * W);
    let cross = account_view(&s, USER).balances.unwrap().cross_balance;
    assert!(!cross.is_negative(), "only the position is below zero");
    let verdict = equity(&s, USER);
    assert!(matches!(verdict, Verdict::Broken(_)), "{verdict:?}");
}

#[test]
fn settled_collateral_below_zero_alone_does_not() {
    let s = base(-5 * W);
    let balances = account_view(&s, USER).balances.unwrap();
    assert!(balances.collateral.is_negative() && !balances.cross_balance.is_negative());
    assert_eq!(equity(&s, USER), Verdict::Holds);
}

#[test]
fn an_account_with_unknown_balances_is_unknown_not_broken() {
    let mut s = state();
    overflow(&mut s, USER);
    assert_eq!(account_view(&s, USER).balances, None);
    assert_eq!(equity(&s, USER), Verdict::Unknown);
}

#[test]
fn check_all_names_the_rule_and_the_owner_and_counts_unknowns() {
    let mut s = base(-100 * W);
    overflow(&mut s, 9);
    // So that the market's and the pool's rules hold: the open interest is the one position's, and the market quotes
    // in a token the manager does not follow. A quote token's pool is unknown while any account is.
    let config = Market {
        open_interest: 2 * W as u128,
        quote_token: OTHER,
        ..market()
    };
    s.set_market(M, config);
    let checked = check_all(&s);
    assert_eq!(checked.broken.len(), 1);
    let broken = &checked.broken[0];
    assert_eq!(
        (broken.rule.id, broken.owner),
        (EQUITY, Owner::Account(USER))
    );
    assert_eq!(broken.owner.subject(), u64::from(USER));
    assert_eq!(checked.unknown, [(EQUITY, 1)]);
}

/// Without a perps book every account's equity is unknown, so asking it of a spot-only account would count one more.
#[test]
fn the_full_pass_asks_a_spot_only_account_the_spot_rule_and_not_the_equity_rule() {
    let mut s = base(100 * W);
    s.take_book(M).unwrap();
    let mut spot = Spot::new([(USDC, 6)]);
    spot.set_balance(USDC, 8, i(-W));
    s.set_spot(Some(spot));

    let checked = check_all(&s);
    let unknown = checked.unknown.iter().find(|(id, _)| *id == EQUITY);
    assert_eq!(unknown, Some(&(EQUITY, 1)), "USER alone");
    let broken: Vec<_> = checked
        .broken
        .iter()
        .map(|b| (b.rule.id, b.owner))
        .collect();
    assert!(
        broken.contains(&("account.spot_not_negative", Owner::Account(8))),
        "{broken:?}"
    );
}

const fn row(id: &'static str, level: Level, kind: Kind, cost: Cost) -> Rule {
    const fn holds(_: &State, _: Owner) -> Verdict {
        Verdict::Holds
    }
    Rule {
        id,
        alert: id,
        level,
        kind,
        cost,
        alarm: true,
        cites: "",
        check: holds,
    }
}

const TABLE: &[Rule] = &[
    row("account", Level::Account, Kind::Protocol, Cost::Cheap),
    row("spot", Level::SpotAccount, Kind::Protocol, Cost::Cheap),
    row("pool", Level::Pool, Kind::Protocol, Cost::Cheap),
    row("global", Level::Global, Kind::Protocol, Cost::Full),
    row("mirror", Level::Market, Kind::Mirror, Cost::Cheap),
];

#[test]
fn check_cheap_asks_the_given_accounts_and_every_other_owner() {
    let mut s = state();
    s.set_token_decimals(OTHER, 18);
    s.set_balance(USDC, 9, i(W));
    let mut spot = Spot::new([(USDC, 6)]);
    spot.set_balance(USDC, 8, i(W));
    s.set_spot(Some(spot));
    let mut asked = Vec::new();
    check_cheap(
        TABLE,
        |rule| rule.kind == Kind::Protocol,
        &s,
        &[USER],
        &mut |rule, owner, _| asked.push((rule.id, owner)),
    );
    // Not accounts 9 and 8 (in spot), which were not given; not the Full rule; not the rule `wanted` refuses.
    assert_eq!(
        asked,
        [
            ("account", Owner::Account(USER)),
            ("spot", Owner::Account(USER)),
            ("pool", Owner::Pool(USDC)),
            ("pool", Owner::Pool(OTHER)),
        ]
    );
}

#[test]
fn every_id_is_unique_and_its_alert_is_the_id_with_underscores() {
    let mut ids = HashSet::default();
    for rule in RULES {
        assert!(ids.insert(rule.id), "{} twice", rule.id);
        assert_eq!(rule.alert, rule.id.replace('.', "_"));
        assert!(
            rule.alarm || rule.kind != Kind::Mirror,
            "{}: a Mirror rule is an alarm",
            rule.id
        );
    }
}

#[test]
fn owners_are_sorted_and_without_duplicate() {
    let mut s = state();
    add_market(&mut s, 3);
    add_market(&mut s, 2);
    s.set_token_decimals(OTHER, 18);
    s.set_balance(USDC, 9, i(W));
    s.set_balance(USDC, USER, i(W));
    let market = SpotMarket {
        base: OTHER,
        quote: USDC,
    };
    let mut spot = Spot::new([(OTHER, 18), (USDC, 6)]);
    for id in [5, 4] {
        spot.set_market(id, market, Book::new(STEP_SIZE, STEP_PRICE, 0));
    }
    // USER holds in both venues, 8 in spot alone.
    spot.set_balance(USDC, USER, i(W));
    spot.set_balance(USDC, 8, i(W));
    s.set_spot(Some(spot));

    let account = Owner::Account;
    let book = Owner::Book;
    for (level, expected) in [
        (Level::Account, vec![account(USER), account(9)]),
        (Level::SpotAccount, vec![account(USER), account(8)]),
        (
            Level::Book,
            vec![
                book(Venue::Perps, M),
                book(Venue::Perps, 2),
                book(Venue::Perps, 3),
                book(Venue::Spot, 4),
                book(Venue::Spot, 5),
            ],
        ),
        (
            Level::Market,
            vec![Owner::Market(M), Owner::Market(2), Owner::Market(3)],
        ),
        (Level::Pool, vec![Owner::Pool(USDC), Owner::Pool(OTHER)]),
        (Level::Global, vec![Owner::Global]),
    ] {
        assert_eq!(owners(&s, level), expected, "{level:?}");
    }
}
