//! The account view: margin, balances and health folded from the state.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::{
    ids::Side,
    margin::{Facts, Health},
    position::MarginMode,
    projection::project,
};
use risex_views::{
    AccountRecord, LegRecord, Unknown, account_record, account_view, market_row, view_of,
};

#[test]
fn cross_account_with_orders() {
    let view = account_view(&base(100 * W), USER);
    let total = view.total.unwrap();
    assert_eq!(total.im, u(31 * W));
    assert_eq!(total.mm, u(4 * W));
    assert_eq!(total.unsettled, i(50 * W));
    assert_eq!(view.stored, Some(i(100 * W)));
    assert_eq!(view.balances.unwrap().cross_balance, i(150 * W));
    assert_eq!(view.cross_health, Some(Health::Healthy));
    let leg = &view.markets[0];
    assert_eq!((leg.market, leg.buy, leg.sell), (M, u(W), u(5 * W)));
    assert_eq!(leg.order_notional, u(604 * W));
    assert_eq!(leg.unknown, None);
}

/// Contracts v0.1.32: a trusted maker's scale halves the skew's margin and not the reserve of 1, and a trading halt
/// takes the market's profit of 50 out of what is free, not out of the balance.
#[test]
fn a_makers_margin_scale_and_a_trading_halt_reach_the_view() {
    let mut s = base(100 * W);
    assert_eq!(
        account_view(&s, USER).balances.unwrap().free_cross,
        u(119 * W)
    );
    s.set_maker_scale(USER, 500_000);
    let view = account_view(&s, USER);
    let total = view.total.unwrap();
    assert_eq!((total.im, total.mm), (u(16 * W), u(2 * W)));
    assert_eq!(view.balances.unwrap().free_cross, u(134 * W));
    s.oracle_mut().market_mut(M).trading_halted = true;
    let balances = account_view(&s, USER).balances.unwrap();
    assert_eq!(balances.cross_balance, i(150 * W));
    assert_eq!(balances.free_cross, u(84 * W));
}

#[test]
fn below_maintenance_is_liquidatable() {
    let view = account_view(&base(-47 * W), USER);
    assert_eq!(view.balances.unwrap().cross_balance, i(3 * W));
    assert_eq!(view.cross_health, Some(Health::Liquidatable));
}

#[test]
fn closeout_band() {
    let view = account_view(&base(-48 * W), USER);
    assert_eq!(view.balances.unwrap().cross_balance, i(2 * W));
    assert_eq!(view.cross_health, Some(Health::Closeout));
}

#[test]
fn pending_chunks_are_projected() {
    let mut s = state();
    rest(&mut s, USER, Side::Buy, 1000, 1000);
    take(&mut s, 1000, 1000);
    let view = account_view(&s, USER);
    let leg = &view.markets[0];
    assert_eq!(leg.position.size, W);
    assert_eq!(leg.position.quote, -100 * W);
    assert_eq!(leg.buy, u(0));
    let chunks = s.book(M).unwrap().projected_chunks(USER).unwrap();
    assert_eq!(chunks.len(), 1);
    let projected = project(
        s.position(M, USER),
        &chunks,
        STEP_SIZE,
        STEP_PRICE,
        20,
        s.gaps(M, USER),
        s.isolated_release(),
    )
    .unwrap();
    assert_eq!(view.total.unwrap().pnl, projected.pnl);
    assert_eq!(leg.position, projected.position);
}

#[test]
fn isolated_position() {
    let mut s = base(100 * W);
    let mut p = base_position();
    p.margin_mode = MarginMode::Isolated;
    p.isolated_balance = 20 * W as u128;
    s.set_position(M, USER, p);
    let view = account_view(&s, USER);
    let leg = &view.markets[0];
    let isolated = leg.isolated.unwrap();
    assert_eq!(isolated.balance, i(70 * W));
    assert_eq!(isolated.mm, u(2_666_666_666_666_666_667));
    assert_eq!(leg.isolated_health, Some(Health::Healthy));
    let total = view.total.unwrap();
    // 20 isolated + 604 of order notional at leverage 10 + a reserve of 1.
    assert_eq!(total.usage, u(81 * W + 4 * W / 10));
    assert_eq!(total.mm, u(0));
    assert_eq!(view.cross_health, Some(Health::Healthy));
}

#[test]
fn cross_position_has_no_isolated_numbers() {
    let view = account_view(&base(100 * W), USER);
    assert_eq!(view.markets[0].isolated, None);
    assert_eq!(view.markets[0].isolated_health, None);
}

#[test]
fn market_without_a_book_is_unknown() {
    let mut s = base(100 * W);
    s.take_book(M);
    let view = account_view(&s, USER);
    let leg = &view.markets[0];
    assert_eq!(leg.unknown, Some(Unknown::NoBook));
    assert_eq!(leg.facts, None);
    assert_eq!((leg.buy, leg.sell), (u(0), u(0)));
    assert_eq!(leg.position.size, 2 * W);
    assert_eq!(view.total, None);
    assert_eq!(view.balances, None);
    assert_eq!(view.cross_health, None);
}

#[test]
fn stale_mark_is_unknown() {
    let mut s = base(100 * W);
    s.begin_block(NOW + 151);
    let view = account_view(&s, USER);
    assert_eq!(view.markets[0].unknown, Some(Unknown::NoMark));
    assert_eq!(view.total, None);
}

#[test]
fn stale_mark_elsewhere_leaves_an_account_alone() {
    let mut s = base(100 * W);
    add_market(&mut s, 2);
    // Market 2 loses its mark; the account has nothing there.
    s.oracle_mut().market_mut(2).mark_feed = None;
    assert_eq!(account_view(&s, USER), account_view(&base(100 * W), USER));
}

#[test]
fn unknown_gaps_with_resting_size() {
    let mut s = state();
    rest(&mut s, USER, Side::Buy, 1000, 990);
    s.gap_book_mut().set_unknown(M, USER);
    let view = account_view(&s, USER);
    assert_eq!(view.markets[0].unknown, Some(Unknown::NoGaps));
    assert_eq!(view.total, None);
}

#[test]
fn unknown_gaps_without_orders_use_zero() {
    let mut s = state();
    s.set_position(M, USER, base_position());
    s.gap_book_mut().set_unknown(M, USER);
    let view = account_view(&s, USER);
    assert_eq!(view.markets[0].unknown, None);
    // Skew 2 at the mark of 100, leverage 10, no reserve.
    assert_eq!(view.markets[0].facts.unwrap().im, u(20 * W));
}

#[test]
fn flat_account_has_no_legs() {
    let mut s = state();
    s.set_balance(USDC, USER, i(5 * W));
    let view = account_view(&s, USER);
    assert!(view.markets.is_empty());
    assert_eq!(view.total, Some(Facts::default()));
    assert_eq!(view.balances.unwrap().collateral, i(5 * W));
    assert_eq!(view.cross_health, Some(Health::Healthy));
}

#[test]
fn reduce_only_order_counts_in_size_not_notional() {
    let mut s = state();
    rest_in(&mut s, M, USER, Side::Sell, 0, 1000, 1010, true);
    let view = account_view(&s, USER);
    let leg = &view.markets[0];
    assert_eq!(leg.sell, u(W));
    assert_eq!(leg.order_notional, u(0));
}

const OTHER: alloy::primitives::Address =
    alloy::primitives::address!("00000000000000000000000000000000000000c1");

#[test]
fn collateral_is_the_sum_over_the_tokens_at_par() {
    // `CollateralManager._storedTotalTokenBalanceInUSDCByUserId` adds the WAD balances of every token.
    let mut s = base(100 * W);
    s.set_token_decimals(OTHER, 18);
    s.set_balance(OTHER, USER, i(-W));
    let view = account_view(&s, USER);
    assert_eq!(view.stored, Some(i(99 * W)));
    assert_eq!(view.balances.unwrap().collateral, i(99 * W));
    assert!(view.cross_health.is_some());
}

#[test]
fn token_without_configured_decimals_is_counted() {
    // Decimals scale deposits; a balance is WAD whatever its token's are.
    let mut s = base(100 * W);
    s.set_balance(OTHER, USER, i(W));
    assert_eq!(account_view(&s, USER).stored, Some(i(101 * W)));
}

#[test]
fn collateral_that_overflows_is_unknown() {
    let mut s = base(100 * W);
    s.set_balance(USDC, USER, alloy::primitives::I256::MAX);
    s.set_balance(OTHER, USER, i(1));
    let view = account_view(&s, USER);
    assert_eq!((view.stored, view.balances), (None, None));
}

#[test]
fn user_orders_are_the_users_own_on_both_sides() {
    let mut s = base(0);
    rest(&mut s, 9, Side::Buy, 10, 980);
    rest_in(&mut s, M, USER, Side::Sell, 127, 7, 1020, false);
    let mut ticks: Vec<u32> = s
        .book(M)
        .unwrap()
        .user_orders(USER)
        .map(|(id, order)| {
            assert_eq!(id.owner(), USER);
            order.tick
        })
        .collect();
    ticks.sort_unstable();
    assert_eq!(ticks, [990, 1010, 1020]);
}

#[test]
fn orders_in_a_market_without_a_book_cannot_be_ruled_out() {
    // Market 2 has no book: whether the account rests orders there is unknown, and they would count in
    // its Cross margin.
    let mut s = base(100 * W);
    add_market(&mut s, 2);
    s.take_book(2);
    let view = account_view(&s, USER);
    assert_eq!(view.markets.len(), 2);
    assert_eq!(view.markets[0].unknown, None);
    assert_eq!(
        (view.markets[1].market, view.markets[1].unknown),
        (2, Some(Unknown::NoBook))
    );
    assert_eq!(view.total, None);
    assert_eq!(view.cross_health, None);
}

#[test]
fn pending_chunk_that_closes_at_a_profit_is_realized() {
    // Long 2 bought at 75; a resting sell of 2 at 100 is taken and not settled. The contract realizes
    // profit when a fill closes the position.
    let mut s = state();
    s.set_position(M, USER, base_position());
    s.set_balance(USDC, USER, i(100 * W));
    rest(&mut s, USER, Side::Sell, 2000, 1000);
    take(&mut s, 1000, 2000);
    let view = account_view(&s, USER);
    assert_eq!(view.markets[0].position.size, 0);
    let total = view.total.unwrap();
    assert_eq!(total.pnl, i(50 * W));
    assert_eq!((total.unsettled, total.mm), (i(0), u(0)));
    assert_eq!(view.balances.unwrap().collateral, i(150 * W));
    assert_eq!(view.balances.unwrap().cross_balance, i(150 * W));
}

/// [`USER`], Isolated with unknown gaps, after a resting buy of `rested` steps at 100 was taken for 1000
/// steps and that chunk settled: the reducer could not add the chunk's resting-gap credit.
fn missed_credit(rested: u32) -> risex_state::state::State {
    use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
    let mut s = state();
    let mut p = base_position();
    p.margin_mode = MarginMode::Isolated;
    p.isolated_balance = 20 * W as u128;
    s.set_position(M, USER, p);
    // The reducer moves the open interest by the fill.
    let mut market = market();
    market.open_interest = p.size.unsigned_abs();
    s.set_market(M, market);
    s.set_balance(USDC, USER, i(100 * W));
    rest(&mut s, USER, Side::Buy, rested, 1000);
    take(&mut s, 1000, 1000);
    s.gap_book_mut().set_unknown(M, USER);
    let chunk = Event::Risex(Ev::OnSettleMakerChunk_1(E::OnSettleMakerChunk_1 {
        marketId: M,
        makerOrderId: alloy::primitives::Uint::from(
            risex_state::ids::RestingOrderId::new(Side::Buy, USER, 0).0,
        ),
        tickLevel: alloy::primitives::Uint::from(1000),
        claimSize: W as u128,
        makerFee: i(0),
        accumulatedFundingPayment: 0,
        makerFullyClaimed: rested == 1000,
    }));
    s.apply(&alloy::primitives::Address::ZERO, &chunk).unwrap();
    assert!(s.isolated_unknown(M, USER));
    s
}

fn assert_credit_unknown(s: &risex_state::state::State) {
    let view = account_view(s, USER);
    let leg = &view.markets[0];
    assert_eq!(leg.unknown, Some(Unknown::Credit));
    assert_eq!(
        (leg.facts, leg.isolated, leg.isolated_health),
        (None, None, None)
    );
    assert_eq!(view.total, None);
    assert_eq!(view.cross_health, None);
}

#[test]
fn isolated_balance_that_missed_a_credit_is_unknown() {
    assert_credit_unknown(&missed_credit(2000));
}

#[test]
fn isolated_balance_that_missed_a_credit_stays_unknown_without_resting_size() {
    // Nothing rests any more, so the unknown gaps alone would not stop the fold.
    let s = missed_credit(1000);
    assert_eq!(s.book(M).unwrap().resting_steps(USER, Side::Buy), 0);
    assert_credit_unknown(&s);
}

/// The replay fixture's state at its start and after its 100 blocks: every account in both.
fn replayed_states() -> [risex_state::state::State; 2] {
    let (start, blocks) = fixture();
    let mut end = start.clone();
    for block in &blocks {
        apply_block(&mut end, block);
    }
    [start, end]
}

#[test]
fn view_of_the_record_equals_the_view() {
    let mut compared = 0;
    for s in replayed_states() {
        for (user, _) in s.accounts() {
            let joined = view_of(&account_record(&s, user), |m| market_row(&s, m));
            assert_eq!(joined, account_view(&s, user), "user {user}");
            compared += 1;
        }
    }
    assert!(compared > 100, "{compared} accounts");
}

#[test]
fn a_record_survives_bincode() {
    let config = bincode::config::standard();
    for s in replayed_states() {
        for (user, _) in s.accounts() {
            let record = account_record(&s, user);
            let bytes = bincode::serde::encode_to_vec(&record, config).unwrap();
            let (back, read): (AccountRecord, usize) =
                bincode::serde::decode_from_slice(&bytes, config).unwrap();
            assert_eq!((back, read), (record, bytes.len()), "user {user}");
        }
    }
}

#[test]
fn an_unknown_leg_keeps_its_gathered_position() {
    let s = missed_credit(2000);
    let record = account_record(&s, USER);
    let LegRecord::Unknown {
        position, buy, why, ..
    } = &record.legs[0]
    else {
        panic!("{:?}", record.legs[0]);
    };
    assert_eq!(*why, Unknown::Credit);
    assert_eq!(*position, account_view(&s, USER).markets[0].position);
    // The size is the projected one, and it is there although the leg failed.
    assert_ne!(position.size, 0);
    assert_eq!(*buy, account_view(&s, USER).markets[0].buy);
}

#[test]
fn a_known_leg_holds_no_second_copy_of_what_the_input_holds() {
    let config = bincode::config::standard();
    let (mut known, mut with_copy) = (0, 0);
    for s in replayed_states() {
        for (user, _) in s.accounts() {
            for leg in account_record(&s, user).legs {
                let LegRecord::Known { input, .. } = &leg else {
                    continue;
                };
                // The shape this replaced stored the input and, beside it, the position and sizes it holds.
                let old = (
                    leg.market(),
                    input.position,
                    input.buy,
                    input.sell,
                    input.order_notional,
                    input,
                );
                let size = |v: &[u8]| v.len();
                known += size(&bincode::serde::encode_to_vec(&leg, config).unwrap());
                with_copy += size(&bincode::serde::encode_to_vec(old, config).unwrap());
            }
        }
    }
    assert!(
        known > 0 && known < with_copy,
        "{known} bytes against {with_copy}"
    );
}
