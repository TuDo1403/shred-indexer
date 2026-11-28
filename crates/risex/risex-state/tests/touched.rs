//! What the reducer reports as touched (`State::report_touched`): one test per way an input of an
//! account's margin fold can change.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use alloy::primitives::{Address, B256, U256};
use common::*;
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_state::{
    book::Book,
    ids::Side::{Buy, Sell},
    position::Position,
    state::State,
    touched::Touched,
};
use std::collections::BTreeSet;

const STEP: i128 = W / 1000;
const PX: u32 = 100_000;

/// The test state with an empty book, reporting on.
fn reporting() -> State {
    let mut s = state();
    s.set_book(M, Book::new(STEP as u64, 10_000_000_000_000, 0));
    s.report_touched(true);
    s
}

/// Applies one event and returns what it touched. An error is not a failure here: a transaction that
/// fails halfway has written what it wrote.
fn touched_by(s: &mut State, emitter: Address, event: &Event) -> Touched {
    let _ = s.apply(&emitter, event);
    s.take_touched()
}

fn users(t: &Touched) -> BTreeSet<u32> {
    t.users.iter().copied().collect()
}

fn deposit(receiver: Address, amount: u64) -> Event {
    Event::Risex(Ev::DepositedCollateral(E::DepositedCollateral {
        payer: STRANGER,
        receiver,
        token: USDC,
        amount: U256::from(amount),
    }))
}

fn withdraw(sender: Address, amount: u64) -> Event {
    Event::Risex(Ev::WithdrawnCollateral(E::WithdrawnCollateral {
        sender,
        to: STRANGER,
        token: USDC,
        amount: U256::from(amount),
    }))
}

fn rest(s: &mut State, owner: u32, side: risex_state::ids::Side, steps: u32, tick: u32) -> Touched {
    touched_by(s, OM, &place_resting(owner, side, steps, tick))
}

#[test]
fn a_deposit_and_a_withdrawal_touch_the_account() {
    let mut s = reporting();
    let t = touched_by(&mut s, CM, &deposit(ALICE, 5_000_000));
    assert_eq!(users(&t), BTreeSet::from([7]));
    let t = touched_by(&mut s, CM, &withdraw(ALICE, 1_000_000));
    assert_eq!(users(&t), BTreeSet::from([7]));
    assert!(t.markets.is_empty() && !t.oracle);
}

#[test]
fn a_resting_order_placed_cancelled_and_replaced_touches_its_owner() {
    let mut s = reporting();
    assert_eq!(users(&rest(&mut s, 9, Sell, 2, PX)), BTreeSet::from([9]));
    let t = touched_by(&mut s, OM, &cancel(PM, resting_wide(9, Sell)));
    assert_eq!(users(&t), BTreeSet::from([9]));
    // A replace is a cancel and a placement of the same owner.
    rest(&mut s, 9, Sell, 2, PX);
    touched_by(&mut s, OM, &cancel(PM, resting_wide(9, Sell)));
    assert_eq!(
        users(&rest(&mut s, 9, Sell, 3, PX + 1)),
        BTreeSet::from([9])
    );
}

#[test]
fn a_take_that_crosses_two_levels_touches_all_three_makers_and_the_taker() {
    let mut s = reporting();
    for (owner, tick) in [(1, PX), (2, PX), (3, PX + 1)] {
        rest(&mut s, owner, Sell, 1, tick);
    }
    let first = touched_by(&mut s, PM, &take(7, Buy, PX, 2 * STEP, 0, 0, 5));
    let second = touched_by(&mut s, PM, &take(7, Buy, PX + 1, STEP, 0, 0, 5));
    // The event names no maker; the makers of the taken steps must still be reported.
    assert!(
        users(&first).is_superset(&BTreeSet::from([1, 2])),
        "{first:?}"
    );
    assert!(users(&second).contains(&3), "{second:?}");
    let placed = touched_by(
        &mut s,
        OM,
        &place_order(PM, ephemeral_wide(7, Buy), 3, PX + 1, (0, 300, 20), false),
    );
    assert!(users(&placed).contains(&7), "{placed:?}");
}

#[test]
fn a_maker_chunk_touches_the_maker_and_a_finalized_head_is_reported_too() {
    let mut s = reporting();
    rest(&mut s, 1, Sell, 1, PX);
    rest(&mut s, 2, Sell, 1, PX);
    touched_by(&mut s, PM, &take(7, Buy, PX, 2 * STEP, 0, 0, 5));
    touched_by(
        &mut s,
        OM,
        &place_order(PM, ephemeral_wide(7, Buy), 2, PX, (0, 0, 0), false),
    );
    let first = touched_by(&mut s, PM, &chunk(1, Sell, PX, STEP, 0, 5));
    assert!(users(&first).contains(&1), "{first:?}");
    // The walk finalizes the fully claimed head silently before it dispatches the next chunk.
    let second = touched_by(&mut s, PM, &chunk(2, Sell, PX, STEP, 0, 5));
    assert!(
        users(&second).is_superset(&BTreeSet::from([1, 2])),
        "{second:?}"
    );
}

#[test]
fn a_position_opened_flipped_and_closed_touches_both_parties() {
    let mut s = reporting();
    let both = BTreeSet::from([7, 9]);
    let open = otc(ALICE, BOB, Buy, W, W, 0);
    assert_eq!(users(&touched_by(&mut s, PM, &open)), both);
    let flip = otc(BOB, ALICE, Buy, 2 * W, W, 0);
    assert_eq!(users(&touched_by(&mut s, PM, &flip)), both);
    let close = otc(ALICE, BOB, Buy, W, W, 0);
    assert_eq!(users(&touched_by(&mut s, PM, &close)), both);
}

#[test]
fn leverage_margin_mode_and_the_isolated_balance_touch_the_account() {
    let mut s = reporting();
    let leverage = Event::Risex(Ev::UpdateLeverage(E::UpdateLeverage {
        account: ALICE,
        marketId: M,
        oldLeverage: U256::ZERO,
        newLeverage: u(5 * W),
    }));
    let mode = Event::Risex(Ev::UpdateMarginMode(E::UpdateMarginMode {
        account: ALICE,
        marketId: M,
        oldMarginMode: 0,
        newMarginMode: 1,
    }));
    let balance = Event::Risex(Ev::UpdateIsolatedPositionMarginBalance(
        E::UpdateIsolatedPositionMarginBalance {
            account: ALICE,
            marketId: M,
            oldBalance: U256::ZERO,
            newBalance: u(9 * W),
        },
    ));
    for event in [leverage, mode, balance] {
        let t = touched_by(&mut s, PM, &event);
        assert_eq!(users(&t), BTreeSet::from([7]), "{event:?}");
    }
}

#[test]
fn a_maker_whose_isolated_credit_was_missed_is_touched() {
    let mut s = reporting();
    s.set_position(
        M,
        9,
        Position {
            margin_mode: risex_state::position::MarginMode::Isolated,
            ..Position::default()
        },
    );
    s.take_touched();
    // No stored gap for the maker: the credit cannot be computed and the isolated balance is unknown.
    rest(&mut s, 9, Sell, 1, PX);
    touched_by(&mut s, PM, &take(7, Buy, PX, STEP, 0, 0, 0));
    touched_by(
        &mut s,
        OM,
        &place_order(PM, ephemeral_wide(7, Buy), 1, PX, (0, 0, 0), false),
    );
    let t = touched_by(&mut s, PM, &chunk(9, Sell, PX, STEP, 0, 0));
    assert!(users(&t).contains(&9), "{t:?}");
}

#[test]
fn a_gaps_update_touches_the_account() {
    let mut s = reporting();
    let mut backfill = E::RestingGapsBackfilled {
        account: ALICE,
        marketId: M,
        ..Default::default()
    };
    (backfill.gaps.bid, backfill.gaps.ask) = (1, 2);
    let t = touched_by(
        &mut s,
        PM,
        &Event::Risex(Ev::RestingGapsBackfilled(backfill)),
    );
    assert_eq!(users(&t), BTreeSet::from([7]));
}

#[test]
fn a_resting_placement_that_writes_gaps_touches_its_owner() {
    let mut s = reporting();
    s.set_gaps_complete(M);
    s.take_touched();
    assert!(users(&rest(&mut s, 7, Buy, 2, PX)).contains(&7));
}

#[test]
fn funding_accrued_touches_the_market() {
    let mut s = reporting();
    let settle = Event::Risex(Ev::SettleFundingRate(E::SettleFundingRate {
        marketId: M,
        fundingRate: i(1),
        newAccumulated: i(42),
        endTimestamp: U256::from(1_700_000_000u64),
        ..Default::default()
    }));
    let dividend = Event::Risex(Ev::SetDividendYield(E::SetDividendYield {
        marketId: M,
        dividendYield: U256::from(5),
    }));
    let snapshot = Event::Risex(Ev::SnapshotPremiumIndex(E::SnapshotPremiumIndex {
        marketId: M,
        startTimestamp: U256::from(1_000u64),
        endTimestamp: U256::from(1_060u64),
        ..Default::default()
    }));
    // The snapshot first: it only moves a cursor that is still zero.
    for event in [snapshot, settle, dividend] {
        let t = touched_by(&mut s, FUNDING, &event);
        assert_eq!(t.markets, vec![M], "{event:?}");
    }
}

/// Markets 3 and 5 are bound to `INDEX_FEED` (3 as its index, 5 as its mark); 7 is bound to `OTHER` only.
const OTHER: B256 = B256::repeat_byte(9);

fn bound() -> State {
    let mut s = reporting();
    seed_oracle(&mut s);
    for (market, mark, index) in [
        (3, MARK_FEED, INDEX_FEED),
        (5, INDEX_FEED, MARK_FEED),
        (7, OTHER, OTHER),
    ] {
        let _ = s.apply(&ORACLE, &feeds_configured(market, mark, index));
    }
    s.take_touched();
    s
}

fn sorted(markets: &[u16]) -> Vec<u16> {
    let mut markets = markets.to_vec();
    markets.sort_unstable();
    markets.dedup();
    markets
}

fn registered(id: B256) -> Event {
    Event::Risex(Ev::FeedRegistered(E::FeedRegistered { priceId: id }))
}

#[test]
fn a_feed_write_reports_the_markets_bound_to_it_and_not_the_oracle() {
    let mut s = bound();
    let t = touched_by(&mut s, STORK, &value_update(INDEX_FEED, 10 * NS, 5 * W));
    assert_eq!(sorted(&t.markets), vec![3, 5]);
    assert!(!t.oracle);
}

#[test]
fn a_feed_bound_to_no_market_reports_nothing() {
    let mut s = bound();
    let t = touched_by(&mut s, STORK, &value_update(B256::repeat_byte(8), NS, W));
    assert!(t.markets.is_empty() && !t.oracle, "{t:?}");
}

#[test]
fn every_feed_event_reports_its_markets() {
    let mut s = bound();
    for (emitter, event) in [
        (ORACLE, fallback(INDEX_FEED, u(W), NS)),
        (ORACLE, halt(INDEX_FEED, true)),
        (ORACLE, fallback_only(INDEX_FEED, true)),
        (ORACLE, feed_configured(INDEX_FEED, 30)),
        (ORACLE, registered(INDEX_FEED)),
    ] {
        let t = touched_by(&mut s, emitter, &event);
        assert_eq!(sorted(&t.markets), vec![3, 5], "{event:?}");
        assert!(!t.oracle, "{event:?}");
    }
}

#[test]
fn a_binding_and_its_feed_written_in_one_batch_report_the_market() {
    // A feed bound to no market, then bound, then written: the market is reported with the value.
    let mut s = bound();
    let fresh = B256::repeat_byte(6);
    let first = touched_by(&mut s, STORK, &value_update(fresh, NS, W));
    assert!(first.markets.is_empty());
    let _ = s.apply(&ORACLE, &feeds_configured(7, fresh, fresh));
    let _ = s.apply(&STORK, &value_update(fresh, 2 * NS, 2 * W));
    assert!(sorted(&s.take_touched().markets).contains(&7));
}

#[test]
fn a_feed_that_is_the_index_of_one_market_and_the_mark_of_another_reports_both() {
    // Markets 3 and 5 hold INDEX_FEED in different roles: both are reported, once each by the scan.
    let s = bound();
    assert_eq!(
        sorted(&s.oracle().markets_of(&INDEX_FEED).collect::<Vec<_>>()),
        vec![3, 5]
    );
}

#[test]
fn an_oracle_event_that_names_a_market_touches_it() {
    let mut s = reporting();
    seed_oracle(&mut s);
    s.take_touched();
    for event in [
        impact(M, u(W), u(W)),
        premium_ema(M, 7),
        feeds_configured(M, MARK_FEED, INDEX_FEED),
    ] {
        assert_eq!(
            touched_by(&mut s, ORACLE, &event).markets,
            vec![M],
            "{event:?}"
        );
    }
}

#[test]
fn the_block_time_moving_sets_the_oracle_flag() {
    let mut s = reporting();
    s.begin_block(100);
    assert!(s.take_touched().oracle);
    // The same time again moves nothing.
    s.begin_block(100);
    assert!(!s.take_touched().oracle);
}

fn market_event(id: u16, max_leverage: u8) -> Event {
    let mut e = E::UpdateMarketConfig_0 {
        marketId: id,
        ..Default::default()
    };
    e.newConfig.maxLeverage = max_leverage;
    e.newConfig.quote = USDC;
    e.newConfig.maintenanceMarginFactor = alloy::primitives::Uint::from(75);
    Event::Risex(Ev::UpdateMarketConfig_0(e))
}

#[test]
fn a_market_opened_and_its_config_changed_touch_the_market() {
    let mut s = reporting();
    let mut open = E::OpenMarket_0 {
        marketId: 2,
        ..Default::default()
    };
    open.perpsConfig.maxLeverage = 40;
    open.perpsConfig.quote = USDC;
    open.perpsConfig.stepSize = 500_000_000_000_000;
    open.perpsConfig.stepPrice = 20_000_000_000_000;
    let t = touched_by(&mut s, PM, &Event::Risex(Ev::OpenMarket_0(open)));
    assert_eq!(t.markets, vec![2]);
    // The maintenance factor and the maximum leverage are one write.
    assert_eq!(
        touched_by(&mut s, PM, &market_event(M, 50)).markets,
        vec![M]
    );
}

#[test]
fn a_book_dropped_by_a_book_error_touches_its_market() {
    let mut s = reporting();
    // A cancel of an order the book does not hold drops the book.
    let t = touched_by(&mut s, OM, &cancel(PM, resting_wide(5, Sell)));
    assert!(s.book(M).is_none());
    assert_eq!(t.markets, vec![M]);
}

/// A holder's legs are "a position with a size, or an order in the book": a dropped book takes the legs
/// that were only orders, so a caller that keeps a record per account must be told of each owner.
#[test]
fn a_dropped_book_touches_the_owners_of_its_orders() {
    let mut s = reporting();
    rest(&mut s, 9, Sell, 2, PX);
    rest(&mut s, 7, Buy, 2, PX - 100);
    s.take_touched();
    s.take_book(M);
    let t = s.take_touched();
    assert_eq!(t.markets, vec![M]);
    assert_eq!(users(&t), BTreeSet::from([7, 9]));
}

/// A book set over a present book replaces it as a drop does: its owners lose their legs.
#[test]
fn a_book_set_over_a_present_book_touches_the_owners_of_the_old_one() {
    let mut s = reporting();
    rest(&mut s, 9, Sell, 2, PX);
    s.take_touched();
    s.set_book(M, Book::new(STEP as u64, 10_000_000_000_000, 0));
    let t = s.take_touched();
    assert_eq!(t.markets, vec![M]);
    assert_eq!(users(&t), BTreeSet::from([9]));
}

#[test]
fn a_book_set_or_taken_touches_its_market() {
    let mut s = reporting();
    s.take_touched();
    s.set_book(M, Book::new(STEP as u64, 10_000_000_000_000, 0));
    assert_eq!(s.take_touched().markets, vec![M]);
    s.take_book(M);
    assert_eq!(s.take_touched().markets, vec![M]);
}

#[test]
fn a_seeded_position_balance_and_market_are_touched() {
    let mut s = reporting();
    s.set_position(M, 7, Position::default());
    s.set_balance(USDC, 9, i(5));
    let t = s.take_touched();
    assert_eq!(users(&t), BTreeSet::from([7, 9]));
    s.set_market(M, s.market(M).unwrap().clone());
    assert_eq!(s.take_touched().markets, vec![M]);
}

#[test]
fn nothing_is_reported_when_off() {
    let mut s = state();
    s.set_book(M, Book::new(STEP as u64, 10_000_000_000_000, 0));
    s.apply(&CM, &deposit(ALICE, 5_000_000)).unwrap();
    rest(&mut s, 9, Sell, 2, PX);
    assert_eq!(s.take_touched(), Touched::default());
    assert!(!s.reporting());
}

#[test]
fn the_lists_are_not_in_a_snapshot() {
    let mut off = state();
    let mut on = state();
    on.report_touched(true);
    for s in [&mut off, &mut on] {
        s.apply(&CM, &deposit(ALICE, 5_000_000)).unwrap();
    }
    assert!(!on.take_touched().users.is_empty());
    on.apply(&CM, &deposit(ALICE, 1)).unwrap();
    off.apply(&CM, &deposit(ALICE, 1)).unwrap();
    // Equal as states, with a list still holding a user. The bytes of two states differ in the order of
    // their hash maps (seeded at random), so: the same length, and the encoding of the one decodes to
    // the other.
    assert_eq!(on, off);
    let bytes = |s: &State| {
        rise_store::encode(&risex_state::reducer_version(), 1, 1, B256::ZERO, 0, s)
            .unwrap()
            .1
    };
    let encoded = bytes(&on);
    assert_eq!(encoded.len(), bytes(&off).len());
    let (_, decoded) =
        rise_store::decode::<risex_state::state::State>(&encoded, &risex_state::reducer_version())
            .unwrap();
    assert_eq!(decoded, off);
    assert!(!decoded.reporting());
}

#[test]
fn a_clone_does_not_report() {
    let mut s = reporting();
    s.apply(&CM, &deposit(ALICE, 5_000_000)).unwrap();
    let mut copy = s.clone();
    assert!(!copy.reporting());
    assert_eq!(copy.take_touched(), Touched::default());
}

#[test]
fn a_rollback_copy_keeps_reporting_on() {
    let mut sealed = state();
    sealed.apply(&CM, &deposit(ALICE, 5_000_000)).unwrap();
    let mut pending = reporting();
    pending.apply(&CM, &deposit(BOB, 1_000_000)).unwrap();
    pending.restore_from(&sealed);
    assert_eq!(pending, sealed);
    assert!(pending.reporting());
    // What pending collected before the copy is gone with the state it described.
    assert_eq!(pending.take_touched(), Touched::default());
    let t = touched_by(&mut pending, CM, &deposit(BOB, 1));
    assert_eq!(users(&t), BTreeSet::from([9]));
}

/// As above with the copy moved in: the setting stays this state's, whatever the copy's.
#[test]
fn a_rollback_copy_moved_in_keeps_the_reporting_setting() {
    let mut sealed = state();
    sealed.apply(&CM, &deposit(ALICE, 5_000_000)).unwrap();
    let mut pending = reporting();
    pending.apply(&CM, &deposit(BOB, 1_000_000)).unwrap();
    pending.restore(sealed.clone());
    assert_eq!(pending, sealed);
    assert!(pending.reporting());
    assert_eq!(pending.take_touched(), Touched::default());
    let mut off = state();
    off.restore(pending);
    assert_eq!(off, sealed);
    assert!(!off.reporting());
}

/// A market's feeds change, or the market is opened, delisted or relisted, after a feed is written and before
/// the lists are taken. The markets reported are those bound to the feed at the write plus the market the
/// change names: each of these writes reports its market itself, so it does not matter that the feed's markets
/// are looked up at the take.
#[test]
fn a_market_changed_after_a_feed_write_is_reported_as_if_the_feed_had_found_it_then() {
    let mut open = E::OpenMarket_0 {
        marketId: 2,
        ..Default::default()
    };
    open.perpsConfig.quote = USDC;
    open.perpsConfig.stepSize = 500_000_000_000_000;
    open.perpsConfig.stepPrice = 20_000_000_000_000;
    // Markets 1, 3 and 5 are bound to `INDEX_FEED` when it is written.
    let cases = [
        (
            "one market unbound",
            ORACLE,
            feeds_configured(3, MARK_FEED, OTHER),
            vec![1, 3, 5],
        ),
        (
            "another rebound",
            ORACLE,
            feeds_configured(M, OTHER, OTHER),
            vec![1, 3, 5],
        ),
        (
            "a market bound",
            ORACLE,
            feeds_configured(7, INDEX_FEED, INDEX_FEED),
            vec![1, 3, 5, 7],
        ),
        (
            "a market opened",
            PM,
            Event::Risex(Ev::OpenMarket_0(open)),
            vec![1, 2, 3, 5],
        ),
        (
            "a market delisted",
            PM,
            set_market_lock(M, false),
            vec![1, 3, 5],
        ),
        (
            "a market relisted",
            PM,
            set_market_lock(M, true),
            vec![1, 3, 5],
        ),
    ];
    for (what, emitter, event, expected) in cases {
        let mut s = bound();
        let _ = s.apply(&ORACLE, &feeds_configured(M, MARK_FEED, INDEX_FEED));
        s.take_touched();
        s.apply(&STORK, &value_update(INDEX_FEED, 10 * NS, 5 * W))
            .unwrap();
        s.apply(&emitter, &event).unwrap();
        assert_eq!(sorted(&s.take_touched().markets), expected, "{what}");
        // The feeds written are handed over with the markets: a second take has nothing.
        assert_eq!(s.take_touched(), Touched::default(), "{what}");
    }
}

/// The two ways to take report the markets of a feed written, and the feed is not reported again after.
#[test]
fn both_takes_report_the_markets_of_a_feed_written() {
    let mut s = bound();
    s.apply(&STORK, &value_update(INDEX_FEED, 10 * NS, 5 * W))
        .unwrap();
    s.apply(&STORK, &value_update(INDEX_FEED, 11 * NS, 6 * W))
        .unwrap();
    let mut out = Touched::default();
    s.take_touched_into(&mut out);
    assert_eq!(sorted(&out.markets), vec![3, 5]);
    s.take_touched_into(&mut out);
    assert_eq!(out, Touched::default());
}
