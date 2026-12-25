//! `compare_account` and `compare_market`: a local view against the decoded answers of the chain's views.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{Address, B256, I256, U256};
use risex_audit::views::{
    ChainAccount, ChainMarket, ViewsArgs, ViewsReport, compare_account, compare_market,
    every_account, run,
};
use risex_state::{
    margin::{Balances, Facts, Health},
    oracle::Prices,
    position::Position,
    state::{Contracts, Funding, State},
};
use risex_views::{AccountView, MarketLeg, MarketView, Unknown};

const W: i128 = 1_000_000_000_000_000_000;

fn i(x: i128) -> I256 {
    I256::try_from(x).unwrap()
}
fn u(x: i128) -> U256 {
    U256::from(x)
}

/// User 7 with one Cross leg in market 1: `im` 31, `mm` 4, unsettled 50, collateral 100.
fn view() -> AccountView {
    let total = Facts {
        unsettled: i(50 * W),
        im: u(31 * W),
        mm: u(4 * W),
        position_mm: u(3 * W),
        ..Facts::default()
    };
    AccountView {
        user: 7,
        markets: vec![MarketLeg {
            market: 1,
            position: Position {
                size: 2 * W,
                ..Position::default()
            },
            buy: U256::ZERO,
            sell: U256::ZERO,
            order_notional: U256::ZERO,
            facts: Some(total),
            isolated: None,
            isolated_health: None,
            unknown: None,
        }],
        stored: Some(i(100 * W)),
        total: Some(total),
        balances: Some(Balances {
            collateral: i(100 * W),
            cross_balance: i(150 * W),
            free_cross: u(119 * W),
        }),
        cross_health: Some(Health::Healthy),
    }
}

/// What the chain answers for [`view`] when the two agree.
fn chain() -> ChainAccount {
    ChainAccount {
        collateral: Some(i(100 * W)),
        active: Some(vec![1]),
        im: Some(u(31 * W)),
        mm: Some(u(4 * W)),
        unsettled: Some(i(50 * W)),
        usage: Some(U256::ZERO),
        cross_balance: Some(i(150 * W)),
    }
}

#[test]
fn equal_numbers_give_no_rows() {
    let compared = compare_account(&view(), &chain());
    assert!(compared.rows.is_empty(), "{:?}", compared.rows);
    // Collateral, im, mm, unsettled, usage, the Cross balance, the health derived from them, and the
    // set of active markets.
    assert_eq!(compared.numbers, 8);
}

#[test]
fn different_maintenance_margin_is_named() {
    let mut chain = chain();
    chain.mm = Some(u(5 * W));
    let rows = compare_account(&view(), &chain).rows;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!((row.kind, row.key, row.field), ("account", 7, "mm"));
    assert_eq!(row.local, (4 * W).to_string());
    assert_eq!(row.chain, (5 * W).to_string());
}

#[test]
fn unknown_leg_is_not_compared() {
    let mut view = view();
    view.markets[0].facts = None;
    view.markets[0].unknown = Some(Unknown::NoBook);
    (view.total, view.balances, view.cross_health) = (None, None, None);
    let compared = compare_account(&view, &chain());
    assert!(compared.rows.is_empty(), "{:?}", compared.rows);
    assert_eq!(compared.numbers, 0);
}

#[test]
fn active_market_the_view_lacks_is_a_difference() {
    let mut chain = chain();
    chain.active = Some(vec![1, 3]);
    let rows = compare_account(&view(), &chain).rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].field, "activeMarket");
    assert_eq!(
        (rows[0].local.as_str(), rows[0].chain.as_str()),
        ("3: not active", "3: active")
    );
}

#[test]
fn active_market_the_chain_lacks_is_a_difference() {
    let mut chain = chain();
    chain.active = Some(vec![]);
    let rows = compare_account(&view(), &chain).rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].field, "activeMarket");
    assert_eq!(
        (rows[0].local.as_str(), rows[0].chain.as_str()),
        ("1: active", "1: not active")
    );
}

#[test]
fn leg_flat_after_its_pending_fills_with_nothing_open_is_not_active() {
    // The view keeps the leg (its chunks realize profit); `getActiveMarkets` prunes the market.
    let mut view = view();
    view.markets[0].position.size = 0;
    let mut chain = chain();
    chain.active = Some(vec![]);
    assert!(compare_account(&view, &chain).rows.is_empty());
    // With an order still open it is active on both sides.
    view.markets[0].sell = u(W);
    assert_eq!(compare_account(&view, &chain).rows.len(), 1);
}

#[test]
fn active_set_of_a_leg_without_a_book_is_not_compared() {
    let mut view = view();
    view.markets[0].facts = None;
    view.markets[0].unknown = Some(Unknown::NoBook);
    (view.total, view.balances, view.cross_health) = (None, None, None);
    for active in [vec![], vec![1]] {
        let mut chain = chain();
        chain.active = Some(active);
        assert!(compare_account(&view, &chain).rows.is_empty());
    }
}

#[test]
fn chain_revert_where_the_view_answers_is_a_difference() {
    let mut chain = chain();
    chain.unsettled = None;
    let rows = compare_account(&view(), &chain).rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].field, rows[0].chain.as_str()),
        ("unsettled", "revert")
    );
}

#[test]
fn health_is_compared_as_the_bot_derives_it() {
    // Both sides below maintenance: equal.
    let (mut view, mut chain) = (view(), chain());
    view.balances.as_mut().unwrap().cross_balance = i(3 * W);
    view.cross_health = Some(Health::Liquidatable);
    chain.cross_balance = Some(i(3 * W));
    assert!(compare_account(&view, &chain).rows.is_empty());
    // The view calls it healthy where the chain's numbers do not.
    view.cross_health = Some(Health::Healthy);
    let rows = compare_account(&view, &chain).rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].field,
            rows[0].local.as_str(),
            rows[0].chain.as_str()
        ),
        ("unhealthy", "false", "true")
    );
}

fn market() -> (MarketView, ChainMarket) {
    let view = MarketView {
        market: 2,
        prices: Some(Prices {
            index: u(100),
            mark: u(101),
            bid: u(99),
            ask: u(102),
        }),
        external_mark: Some(u(101)),
        funding: Funding {
            accumulated: -5,
            current_rate: 3,
            last_updated_at: 9,
        },
        open_interest: 0,
        best_bid: Some(u(99)),
        best_ask: None,
    };
    let chain = ChainMarket {
        prices: Some([u(100), u(101), u(99), u(102)]),
        external_mark: Some(u(101)),
        best: [Some(u(99)), Some(U256::ZERO)],
        funding: Some((-5, 3, 9)),
        depth: [Some(u(7)), Some(U256::ZERO)],
    };
    (view, chain)
}

#[test]
fn equal_market_gives_no_rows_and_an_empty_side_is_zero_on_chain() {
    let (view, chain) = market();
    let compared = compare_market(&view, Some([u(7), U256::ZERO]), &chain);
    assert!(compared.rows.is_empty(), "{:?}", compared.rows);
    // Four prices, the external mark, two best prices, three funding fields, two depths.
    assert_eq!(compared.numbers, 12);
}

#[test]
fn market_without_a_mark_must_revert_on_chain() {
    let (mut view, mut chain) = market();
    view.prices = None;
    let rows = compare_market(&view, Some([u(7), U256::ZERO]), &chain).rows;
    assert_eq!(rows.len(), 4);
    assert_eq!(
        (rows[0].kind, rows[0].key, rows[0].field),
        ("market", 2, "index")
    );
    assert_eq!(
        (rows[0].local.as_str(), rows[0].chain.as_str()),
        ("none", "100")
    );
    chain.prices = None;
    assert!(
        compare_market(&view, Some([u(7), U256::ZERO]), &chain)
            .rows
            .is_empty()
    );
}

#[test]
fn market_without_a_book_is_not_compared_on_depth() {
    let (mut view, chain) = market();
    view.best_bid = None;
    let compared = compare_market(&view, None, &chain);
    assert!(compared.rows.is_empty(), "{:?}", compared.rows);
    assert_eq!(compared.numbers, 8);
}

#[test]
fn different_best_price_is_named() {
    let (view, mut chain) = market();
    chain.best[1] = Some(u(103));
    let rows = compare_market(&view, Some([u(7), U256::ZERO]), &chain).rows;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].field, rows[0].local.as_str()), ("bestAsk", "0"));
}

#[test]
fn registered_account_the_state_holds_nothing_for_is_still_compared() {
    use alloy::primitives::Address;
    use risex_state::state::{Contracts, State};
    let zero = Address::ZERO;
    let mut s = State::new(Contracts {
        perps_manager: zero,
        orders_manager: zero,
        collateral_manager: zero,
        collateral_limit_keeper: zero,
        fee_manager: zero,
        funding: zero,
        account_registry: zero,
        oracle: zero,
        stork: zero,
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    let usdc = Address::repeat_byte(0xc0);
    s.set_token_decimals(usdc, 6);
    s.register(Address::repeat_byte(7), 7);
    s.register(Address::repeat_byte(9), 9);
    s.register(Address::repeat_byte(3), 3);
    s.set_balance(usdc, 7, i(W));
    let swept = risex_views::sweep(&s);
    assert_eq!(swept.len(), 1);
    let all = every_account(&s, swept);
    assert_eq!(all.iter().map(|v| v.user).collect::<Vec<_>>(), [3, 7, 9]);
    assert_eq!(all[0].total, Some(Facts::default()));
    // A deposit the state missed is then a difference.
    let mut chain = ChainAccount {
        collateral: Some(i(W)),
        active: Some(vec![]),
        im: Some(U256::ZERO),
        mm: Some(U256::ZERO),
        unsettled: Some(i(0)),
        usage: Some(U256::ZERO),
        cross_balance: Some(i(W)),
    };
    let rows = compare_account(&all[0], &chain).rows;
    assert_eq!(
        rows.iter().map(|r| r.field).collect::<Vec<_>>(),
        ["collateral", "crossBalance"]
    );
    (chain.collateral, chain.cross_balance) = (Some(i(0)), Some(i(0)));
    assert!(compare_account(&all[0], &chain).rows.is_empty());
}

// The command's exit code: `ViewsReport::failed`.

fn clean_report() -> ViewsReport {
    ViewsReport {
        numbers_compared: 8,
        market_numbers_compared: 12,
        ..ViewsReport::default()
    }
}

#[test]
fn views_with_every_number_equal_and_known_passes() {
    assert!(!clean_report().failed());
}

#[test]
fn views_fails_on_a_differing_account_number() {
    let report = ViewsReport {
        numbers_different: 1,
        ..clean_report()
    };
    assert!(report.failed());
}

#[test]
fn views_fails_on_a_differing_market_number() {
    let report = ViewsReport {
        market_numbers_different: 1,
        ..clean_report()
    };
    assert!(report.failed());
}

#[test]
fn views_fails_on_an_account_number_skipped_as_unknown() {
    let mut report = clean_report();
    report.accounts_unknown.insert("NoGaps", 1);
    assert!(report.failed());
}

#[test]
fn views_fails_on_market_numbers_skipped_for_want_of_a_book() {
    let report = ViewsReport {
        markets_without_book: 1,
        ..clean_report()
    };
    assert!(report.failed());
}

#[test]
fn views_fails_on_a_book_whose_pending_fills_could_not_be_projected() {
    let report = ViewsReport {
        books_unprojectable: 1,
        ..clean_report()
    };
    assert!(report.failed());
}

#[test]
fn views_fails_on_an_account_without_an_address() {
    let report = ViewsReport {
        accounts_without_address: 1,
        ..clean_report()
    };
    assert!(report.failed());
}

#[test]
fn views_fails_when_nothing_was_compared() {
    assert!(ViewsReport::default().failed());
}

/// A snapshot of a state imported under another config is an error naming the difference, before anything is
/// compared: its managers are not the config's, and every difference after that would read as the reducer's.
#[tokio::test]
async fn a_snapshot_of_another_config_is_an_error_naming_the_difference() {
    let dir = tempfile::tempdir().unwrap();
    let contract = Address::repeat_byte;
    let state = State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: contract(3),
        collateral_limit_keeper: contract(4),
        fee_manager: contract(5),
        funding: contract(6),
        account_registry: contract(7),
        oracle: contract(8),
        stork: contract(9),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    let snapshot = dir.path().join("in.snap");
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        100,
        B256::repeat_byte(100),
        1_000,
        &state,
    )
    .unwrap();
    let error = run(ViewsArgs {
        config: common::MAINNET_TOML.into(),
        snapshot,
        // Nothing listens here: the error is the snapshot's, before the chain is asked.
        rpc: "http://127.0.0.1:9".parse().unwrap(),
        out: dir.path().join("out"),
        block: None,
    })
    .await
    .unwrap_err();
    let said = format!("{error:#}");
    assert!(
        said.contains("in.snap") && said.contains("not imported under this config"),
        "{said}"
    );
    assert!(said.contains("perps_manager is "), "{said}");
}

/// A `--out` that cannot be made is refused before the chain is asked for any view, or the run is lost after
/// them: the state holds an account, so the node, which nothing listens for here, would be asked first.
#[tokio::test]
async fn an_out_that_cannot_be_made_is_refused_before_the_chain_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let contract = Address::repeat_byte;
    let names = [
        "perps_manager",
        "orders_manager",
        "collateral_manager",
        "collateral_limit_keeper",
        "fee_manager",
        "funding",
        "account_registry",
        "oracle",
        "stork",
        "spot_manager",
        "token_manager",
    ];
    let emitters: String = names
        .iter()
        .zip(1u8..)
        .map(|(name, byte)| format!("{name} = \"{:#x}\"\n", contract(byte)))
        .collect();
    let config = dir.path().join("config.toml");
    std::fs::write(&config, format!("chain_id = 4153\n[emitters]\n{emitters}")).unwrap();
    let mut state = State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: contract(3),
        collateral_limit_keeper: contract(4),
        fee_manager: contract(5),
        funding: contract(6),
        account_registry: contract(7),
        oracle: contract(8),
        stork: contract(9),
        spot_manager: contract(10),
        token_manager: contract(11),
    });
    state.register(Address::repeat_byte(0xaa), 9);
    let snapshot = dir.path().join("in.snap");
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        100,
        B256::repeat_byte(100),
        1_000,
        &state,
    )
    .unwrap();
    let file = dir.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    let out = file.join("out");
    let error = run(ViewsArgs {
        config,
        snapshot,
        rpc: "http://127.0.0.1:9".parse().unwrap(),
        out: out.clone(),
        block: None,
    })
    .await
    .unwrap_err();
    let said = format!("{error:#}");
    assert!(
        said.contains(&format!("creating {}", out.display())),
        "{said}"
    );
}
