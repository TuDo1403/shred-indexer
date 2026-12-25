//! Comparing two reducer states field by field.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, B256, I256, U256, Uint, aliases::I192};
use risex_abi::{Event, RisexEvents, RisexEventsEvents, ValueUpdate};
use risex_audit::statediff::{DiffArgs, StateDiff, diff_states, run};
use risex_state::{
    book::Book,
    gaps::Gaps,
    ids::Side,
    position::{MarginMode, Position},
    reduce::Inexact,
    state::{Contracts, Funding, Market, State},
};

const TOKEN: Address = Address::repeat_byte(0x70);

/// One market, two users with a position and a balance each.
fn state() -> State {
    let contract = Address::repeat_byte;
    let mut state = State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: contract(3),
        collateral_limit_keeper: contract(9),
        fee_manager: contract(4),
        funding: contract(5),
        account_registry: contract(6),
        oracle: contract(7),
        stork: contract(8),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    state.set_market(
        1,
        Market {
            step_size: 1_000,
            step_price: 10,
            max_leverage: 20,
            maintenance_margin_factor: U256::from(40),
            quote_token: TOKEN,
            open_interest: 9,
            funding: Funding::default(),
        },
    );
    for user in [5, 6] {
        state.register(Address::repeat_byte(user as u8), user);
        state.set_position(
            1,
            user,
            Position {
                size: 4,
                quote: -400,
                leverage: 3,
                ..Position::default()
            },
        );
        state.set_balance(TOKEN, user, I256::try_from(1_000).unwrap());
    }
    state
}

fn with_quote(mut state: State, market: u16, user: u32, quote: i128) -> State {
    let position = Position {
        quote,
        ..state.position(market, user)
    };
    state.set_position(market, user, position);
    state
}

#[test]
fn equal_states_have_no_difference() {
    let (diffs, summary) = diff_states(&state(), &state(), &[]);
    assert!(diffs.is_empty(), "{diffs:?}");
    assert_eq!(summary.compared["position"], 2);
    assert_eq!(summary.compared["balance"], 2);
    assert_eq!(summary.compared["market"], 1);
    assert_eq!(summary.compared["registry"], 2);
    assert!(summary.different.is_empty());
    assert_eq!(summary.excluded_inexact, 0);
}

#[test]
fn position_field_difference_is_named() {
    let (diffs, summary) = diff_states(&with_quote(state(), 1, 5, -401), &state(), &[]);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    let diff = &diffs[0];
    assert_eq!((diff.area, diff.field.as_str()), ("position", "quote"));
    assert_eq!(diff.key, "market 1 user 5");
    assert_eq!((diff.left.as_str(), diff.right.as_str()), ("-401", "-400"));
    assert_eq!(summary.different["position"], 1);
}

#[test]
fn missing_zero_position_is_not_a_difference() {
    let mut left = state();
    left.set_position(1, 7, Position::default());
    let (diffs, _) = diff_states(&left, &state(), &[]);
    assert!(diffs.is_empty(), "{diffs:?}");
}

#[test]
fn missing_nonzero_position_is_a_difference() {
    let mut right = state();
    right.set_position(
        1,
        7,
        Position {
            leverage: 2,
            ..Position::default()
        },
    );
    let (diffs, _) = diff_states(&state(), &right, &[]);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert_eq!(
        (diffs[0].area, diffs[0].field.as_str()),
        ("position", "leverage")
    );
    assert_eq!(
        (diffs[0].left.as_str(), diffs[0].right.as_str()),
        ("0", "2")
    );
}

#[test]
fn inexact_pair_is_excluded_and_counted() {
    let mut left = with_quote(state(), 1, 5, -401);
    left.set_balance(TOKEN, 5, I256::try_from(999).unwrap());
    let (diffs, summary) = diff_states(&left, &state(), &[(1, 5, Inexact::TakerFlip)]);
    assert!(diffs.is_empty(), "{diffs:?}");
    // The position and the user's one balance.
    assert_eq!(summary.excluded_inexact, 2);
    assert_eq!(summary.compared["position"], 1);
    assert_eq!(summary.compared["balance"], 1);
}

#[test]
fn inexact_exclusion_does_not_hide_another_user() {
    let mut left = with_quote(state(), 1, 6, -401);
    // The excluded user's position in another market is still compared.
    left.set_position(
        2,
        5,
        Position {
            size: 1,
            ..Position::default()
        },
    );
    let (diffs, _) = diff_states(&left, &state(), &[(1, 5, Inexact::TakerFlip)]);
    let keys: Vec<&str> = diffs.iter().map(|diff| diff.key.as_str()).collect();
    assert_eq!(keys, ["market 1 user 6", "market 2 user 5"]);
}

/// An uncredited Isolated maker has a wrong margin earmark; the rest of its position and its collateral
/// balance are exact.
#[test]
fn isolated_credit_report_excludes_only_the_isolated_balance() {
    let mut left = state();
    left.set_position(
        1,
        5,
        Position {
            size: 5,
            isolated_balance: 77,
            ..left.position(1, 5)
        },
    );
    left.set_balance(TOKEN, 5, I256::try_from(999).unwrap());
    let inexact = [(1, 5, Inexact::IsolatedMakerCredit)];
    let (diffs, summary) = diff_states(&left, &state(), &inexact);
    let found: Vec<(&str, &str)> = diffs
        .iter()
        .map(|diff| (diff.area, diff.field.as_str()))
        .collect();
    assert_eq!(found, [("position", "size"), ("balance", "balance")]);
    assert_eq!(summary.excluded_inexact, 1);
    assert_eq!(summary.compared["position"], 2);
}

/// A gap that could not be computed leaves the position and the balance exact.
#[test]
fn resting_gap_report_excludes_only_the_gaps() {
    let mut left = with_quote(state(), 1, 5, -401);
    // Known to the left state again, yet reported: not compared.
    left.seed_gaps(1, 5, Gaps { bid: 3, ask: 0 });
    left.seed_gaps(1, 6, Gaps { bid: 4, ask: 0 });
    let (diffs, summary) = diff_states(&left, &state(), &[(1, 5, Inexact::RestingGap)]);
    let found: Vec<(&str, &str)> = diffs
        .iter()
        .map(|diff| (diff.area, diff.key.as_str()))
        .collect();
    assert_eq!(
        found,
        [("position", "market 1 user 5"), ("gaps", "market 1 user 6")]
    );
    assert_eq!(summary.excluded_inexact, 1);
    assert_eq!(summary.compared["gaps"], 1);
}

/// Nothing was compared for a gap the left state does not know, so it is not among the compared.
#[test]
fn gap_unknown_on_the_left_is_excluded_not_compared() {
    let mut left = state();
    left.gap_book_mut().set_unknown(1, 5);
    let mut right = state();
    right.seed_gaps(1, 5, Gaps { bid: 3, ask: 0 });
    let (diffs, summary) = diff_states(&left, &right, &[]);
    assert!(diffs.is_empty(), "{diffs:?}");
    assert_eq!(summary.excluded_inexact, 1);
    assert_eq!(summary.compared["gaps"], 0);
}

#[test]
fn book_present_on_one_side_only_is_a_difference() {
    let mut left = state();
    left.set_book(1, Book::new(1_000, 10, 0));
    let (diffs, summary) = diff_states(&left, &state(), &[]);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert_eq!((diffs[0].area, diffs[0].key.as_str()), ("book", "market 1"));
    assert_eq!(
        (diffs[0].left.as_str(), diffs[0].right.as_str()),
        ("present", "absent")
    );
    assert_eq!(summary.different["book"], 1);
}

#[test]
fn every_other_area_reports_its_difference() {
    let mut left = state();
    left.set_balance(TOKEN, 6, I256::try_from(1).unwrap());
    let mut market = left.market(1).unwrap().clone();
    market.open_interest = 10;
    left.set_market(1, market);
    left.set_default_fees(1, 2);
    left.register(Address::repeat_byte(9), 9);
    left.seed_gaps(1, 5, Gaps { bid: 3, ask: 0 });
    left.oracle_mut().market_mut(1).impact_bid = U256::from(1);
    let (diffs, _) = diff_states(&left, &state(), &[]);
    let found: Vec<(&str, &str)> = diffs
        .iter()
        .map(|diff| (diff.area, diff.field.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            ("registry", "account"),
            ("market", "openInterest"),
            ("balance", "balance"),
            ("fee", "defaultMakerFee"),
            ("fee", "defaultTakerFee"),
            ("gaps", "restingGaps"),
            ("oracle", "market 1"),
        ]
    );
}

/// A state in which user 5's Isolated balance is unknown: an Isolated maker's chunk settled with no stored
/// resting gap, which the reducer applies but cannot credit.
fn with_an_unknown_isolated_balance() -> State {
    let mut state = state();
    let mut market = state.market(1).unwrap().clone();
    market.step_size = 1_000_000_000_000_000;
    market.step_price = 10_000_000_000_000;
    state.set_market(1, market);
    state.set_token_decimals(TOKEN, 6);
    state.set_position(
        1,
        5,
        Position {
            leverage: 10,
            margin_mode: MarginMode::Isolated,
            ..Position::default()
        },
    );
    let chunk = RisexEvents::OnSettleMakerChunk_1 {
        marketId: 1,
        makerOrderId: Uint::from((5u64 << 1) | Side::Buy as u64),
        tickLevel: Uint::from(10_000_000u32),
        claimSize: 1_000_000_000_000_000_000,
        makerFee: I256::ZERO,
        accumulatedFundingPayment: 0,
        makerFullyClaimed: true,
    };
    let event = Event::Risex(RisexEventsEvents::OnSettleMakerChunk_1(chunk));
    state.apply(&Address::repeat_byte(1), &event).unwrap();
    assert!(state.isolated_unknown(1, 5));
    state
}

#[test]
fn an_unknown_isolated_balance_on_one_side_only_is_a_difference() {
    let left = with_an_unknown_isolated_balance();
    // Seeding the position makes its balance known again.
    let mut right = left.clone();
    right.set_position(1, 5, left.position(1, 5));
    assert!(!right.isolated_unknown(1, 5));
    let (diffs, summary) = diff_states(&left, &right, &[]);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert_eq!(
        (
            diffs[0].area,
            diffs[0].key.as_str(),
            diffs[0].field.as_str()
        ),
        ("position", "market 1 user 5", "isolatedUnknown")
    );
    assert_eq!(
        (diffs[0].left.as_str(), diffs[0].right.as_str()),
        ("true", "false")
    );
    assert_eq!(summary.different["position"], 1);
    assert_eq!(summary.compared["isolatedUnknown"], 1);
    // The other way round it is the same difference; the same pair on both sides is none.
    assert_eq!(diff_states(&right, &left, &[]).0.len(), 1);
    assert!(diff_states(&left, &left.clone(), &[]).0.is_empty());
}

/// A pair the run reported inexact is excluded from the unknown comparison and counted, as its Isolated
/// balance is; without the report it is a difference.
#[test]
fn an_unknown_isolated_balance_the_run_reported_is_excluded_and_counted() {
    let left = with_an_unknown_isolated_balance();
    let mut right = left.clone();
    right.set_position(1, 5, left.position(1, 5));
    // Counted: the pair's Isolated balance and its unknown mark; or its position, the owner's one balance
    // and the unknown mark.
    for (why, excluded) in [(Inexact::IsolatedMakerCredit, 2), (Inexact::TakerFlip, 3)] {
        let (diffs, summary) = diff_states(&left, &right, &[(1, 5, why)]);
        assert!(
            diffs.iter().all(|d| d.field != "isolatedUnknown"),
            "{why:?}: {diffs:?}"
        );
        assert_eq!(summary.excluded_inexact, excluded, "{why:?}");
        assert_eq!(summary.compared["isolatedUnknown"], 0, "{why:?}");
    }
    // Another user's report excludes nothing of this pair.
    let (diffs, _) = diff_states(&left, &right, &[(1, 6, Inexact::IsolatedMakerCredit)]);
    assert!(
        diffs.iter().any(|d| d.field == "isolatedUnknown"),
        "{diffs:?}"
    );
    let (diffs, _) = diff_states(&left, &right, &[]);
    assert!(
        diffs.iter().any(|d| d.field == "isolatedUnknown"),
        "{diffs:?}"
    );
}

/// The oracle is compared for every market either side holds, not only up to the highest perps market.
#[test]
fn an_oracle_market_beyond_the_highest_perps_market_is_a_difference() {
    let mut left = state();
    left.oracle_mut().market_mut(7).impact_bid = U256::from(1);
    let (diffs, summary) = diff_states(&left, &state(), &[]);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert_eq!(
        (
            diffs[0].area,
            diffs[0].key.as_str(),
            diffs[0].field.as_str()
        ),
        ("oracle", "oracle", "market 7")
    );
    // Counted: the markets either side holds, not the ids up to the largest.
    assert_eq!(summary.compared["oracle"], 1);
    // Held only by the right side it is found the same way.
    assert_eq!(diff_states(&state(), &left, &[]).0.len(), 1);
}

/// Market 0 is no perps market, but the mirror takes any id an oracle event names; an import holds none.
#[test]
fn an_oracle_market_zero_held_by_one_side_only_is_a_difference() {
    let mut left = state();
    left.oracle_mut().market_mut(0).impact_bid = U256::from(1);
    let (diffs, summary) = diff_states(&left, &state(), &[]);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert_eq!(
        (
            diffs[0].area,
            diffs[0].key.as_str(),
            diffs[0].field.as_str()
        ),
        ("oracle", "oracle", "market 0")
    );
    assert_eq!(summary.compared["oracle"], 1);
    assert_eq!(diff_states(&state(), &left, &[]).0.len(), 1);
}

/// Whether a market is seeded decides whether it has a mark (`Oracle::is_seeded`): a mirror market whose inputs
/// and feeds equal the import's in every field, but that no seed or `FeedRegistered` made known, is a difference.
#[test]
fn a_market_equal_in_value_but_never_seeded_is_a_difference() {
    let feed = B256::repeat_byte(0x31);
    let mut left = state();
    let configured = RisexEvents::PerpsFeedsConfigured {
        marketId: 7,
        markPriceId: feed,
        indexPriceId: feed,
    };
    left.apply(
        &Address::repeat_byte(7),
        &Event::Risex(RisexEventsEvents::PerpsFeedsConfigured(configured)),
    )
    .unwrap();
    let update = ValueUpdate {
        id: feed,
        timestampNs: 5,
        quantizedValue: I192::try_from(9).unwrap(),
    };
    left.apply(&Address::repeat_byte(8), &Event::Stork(update))
        .unwrap();
    let mut right = state();
    let oracle = right.oracle_mut();
    let market = oracle.market_mut(7);
    (market.mark_feed, market.index_feed) = (Some(feed), Some(feed));
    let observed = oracle.feed_mut(feed);
    observed.stork_value = I256::try_from(9).unwrap();
    observed.stork_timestamp_ns = 5;
    // The two oracles hold the same values and differ only in what is known of them.
    assert_eq!(left.oracle().market(7), right.oracle().market(7));
    assert_eq!(left.oracle().feed(&feed), right.oracle().feed(&feed));
    assert!(!left.oracle().is_seeded(7) && right.oracle().is_seeded(7));
    let (diffs, _) = diff_states(&left, &right, &[]);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert_eq!(
        (
            diffs[0].area,
            diffs[0].key.as_str(),
            diffs[0].field.as_str()
        ),
        ("oracle", "oracle", "market 7 seeded")
    );
    assert_eq!(
        (diffs[0].left.as_str(), diffs[0].right.as_str()),
        ("false", "true")
    );
    assert_eq!(diff_states(&right, &left, &[]).0.len(), 1);
    assert!(diff_states(&right, &right.clone(), &[]).0.is_empty());
}

#[test]
fn a_difference_in_the_managers_limits_is_found_and_names_what_differs() {
    use risex_state::limits::{Bucket, Policy};
    let limits = |state: &mut State, balance: u64, capacity: u128| {
        state.set_token_decimals(TOKEN, 6);
        assert!(state.set_manager_balance(TOKEN, U256::from(balance)));
        state.set_limit_policy(Policy {
            token_cap_bps: 1_000,
            global_cap_bps: 1_500,
            token_window_blocks: 7_200,
            global_window_blocks: 14_400,
        });
        state.set_global_bucket(Bucket {
            enabled: true,
            capacity,
            refill_per_block: 3,
        });
    };
    let (mut left, mut right) = (state(), state());
    limits(&mut left, 5_000_000, 100);
    limits(&mut right, 5_000_000, 100);
    let (diffs, summary) = diff_states(&left, &right, &[]);
    assert!(diffs.is_empty(), "{diffs:?}");
    assert_eq!(summary.compared["limits"], 3);

    limits(&mut right, 6_000_000, 101);
    right.set_limit_policy(Policy::default());
    let (diffs, summary) = diff_states(&left, &right, &[]);
    let found: Vec<(&str, &str)> = diffs.iter().map(|d| (d.area, d.field.as_str())).collect();
    assert_eq!(
        found,
        [
            ("limits", "tokenCapBps"),
            ("limits", "globalCapBps"),
            ("limits", "tokenWindowBlocks"),
            ("limits", "globalWindowBlocks"),
            ("limits", "config"),
            ("limits", "managerBalance"),
        ]
    );
    assert_eq!(summary.different["limits"], 6);
    // A token one side lists and the other dropped is a difference.
    assert!(right.set_token_supported(TOKEN, false));
    let (diffs, _) = diff_states(&left, &right, &[]);
    assert!(diffs.iter().any(|d| d.field == "supported"), "{diffs:?}");
}

/// `diff-snapshots --inexact` reads the rows `inexact.jsonl` has: a reason that is none of the reducer's is refused,
/// naming it, and the same file with the known ones is read.
#[test]
fn an_inexact_row_with_an_unknown_reason_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = |name: &str| {
        let path = dir.path().join(name);
        let hash = B256::repeat_byte(9);
        rise_store::write(
            &path,
            &risex_state::reducer_version(),
            4153,
            9,
            hash,
            1_009,
            &state(),
        )
        .unwrap();
        path
    };
    let tx = format!("{:#x}", B256::repeat_byte(1));
    let row = |reason: &str| {
        format!(r#"{{"block":9,"tx":"{tx}","market":1,"user":5,"reason":"{reason}"}}"#)
    };
    let args = |reasons: &[&str]| {
        let rows = dir.path().join("inexact.jsonl");
        let lines: Vec<_> = reasons.iter().map(|reason| row(reason)).collect();
        std::fs::write(&rows, lines.join("\n")).unwrap();
        DiffArgs {
            left: snapshot("left.snap"),
            right: snapshot("right.snap"),
            inexact: Some(rows),
            out: dir.path().join("out.jsonl"),
        }
    };
    assert!(run(&args(&["TakerFlip", "RestingGap"])).unwrap());
    let error = run(&args(&["TakerFlip", "Other"])).unwrap_err();
    let text = format!("{error:#}");
    assert!(
        text.contains("parsing an inexact row") && text.contains("unknown variant `Other`"),
        "{text}"
    );
}

/// The spot part: each field on its own, and a state that does not follow spot at all.
#[test]
fn a_difference_in_spot_is_found_and_names_what_differs() {
    use risex_state::spot::{Spot, SpotMarket};
    const ETH: Address = Address::repeat_byte(0xe7);
    let market = SpotMarket {
        base: ETH,
        quote: TOKEN,
    };
    let spot = || {
        let mut spot = Spot::new([(TOKEN, 6), (ETH, 18)]);
        spot.set_market(0x8001, market, Book::new(1_000, 10, 1));
        spot.set_balance(TOKEN, 5, I256::ONE);
        spot.set_fees(TOKEN, U256::from(7));
        spot
    };
    let differ = |change: &dyn Fn(&mut Spot)| {
        let (mut left, mut right) = (state(), state());
        let mut changed = spot();
        change(&mut changed);
        left.set_spot(Some(spot()));
        right.set_spot(Some(changed));
        let (diffs, summary) = diff_states(&left, &right, &[]);
        assert!(summary.compared["spot"] >= 4);
        let named = |d: &StateDiff| format!("{} {}: {}", d.area, d.key, d.field);
        diffs.iter().map(named).collect::<Vec<_>>()
    };
    assert!(differ(&|_| {}).is_empty());
    let user = format!("spot token {TOKEN} user 5: balance");
    assert_eq!(
        differ(&|s| s.set_balance(TOKEN, 5, I256::MINUS_ONE)),
        [user]
    );
    // A balance of zero and none are the same.
    assert!(differ(&|s| s.set_balance(ETH, 5, I256::ZERO)).is_empty());
    let fees = format!("spot token {TOKEN}: fees");
    assert_eq!(differ(&|s| s.set_fees(TOKEN, U256::ONE)), [fees]);
    let quote = |s: &mut Spot| {
        let other = SpotMarket {
            quote: ETH,
            ..market
        };
        s.set_market(0x8001, other, Book::new(1_000, 10, 1));
    };
    assert_eq!(differ(&quote), ["spot market 32769: market"]);
    let grid = |s: &mut Spot| s.set_market(0x8001, market, Book::new(1_000, 11, 1));
    assert_eq!(
        differ(&grid),
        ["spot market 32769 tick 0: config.stepPrice"]
    );
    let more = |s: &mut Spot| s.set_market(0x8002, market, Book::new(1_000, 10, 1));
    assert_eq!(
        differ(&more),
        ["spot market 32770: market", "spot market 32770: book held"]
    );

    let (left, mut right) = (state(), state());
    right.set_spot(Some(spot()));
    let (diffs, summary) = diff_states(&left, &right, &[]);
    assert_eq!((diffs.len(), diffs[0].field.as_str()), (1, "followed"));
    assert_eq!(summary.different["spot"], 1);
}
