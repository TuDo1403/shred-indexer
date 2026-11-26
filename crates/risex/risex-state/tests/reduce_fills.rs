//! The fill events: taker accumulation, maker chunks and OTC matches (R§2.1 to R§2.4).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::{
    ids::Side::{Buy, Sell},
    position::{MarginMode, Position},
    reduce::{Applied, Inexact, ReduceError},
};

fn long(size: i128, quote: i128) -> Position {
    Position {
        size,
        quote,
        ..Position::default()
    }
}

#[test]
fn two_levels_are_applied_once_at_place_order() {
    let mut s = state();
    // Buy taker user 7: 1W at price 1.0 with fee 3, then 2W at price 1.001 with fee 5, funding 11.
    assert_eq!(
        s.apply(&PM, &take(7, Buy, 100_000, W, 3, 0, 11)).unwrap(),
        Applied::Changed
    );
    assert_eq!(
        s.apply(&PM, &take(7, Buy, 100_100, 2 * W, 5, 0, 11))
            .unwrap(),
        Applied::Changed
    );
    assert_eq!(s.position(M, 7), Position::default());
    assert_eq!(s.apply(&OM, &place(PM, 7, Buy)).unwrap(), Applied::Changed);
    // Q = 1W * 1.0 + 2W * 1.001 = 3.002W (both exact), fees 8.
    let quote = -(3 * W + 2 * W / 1000) - 8;
    assert_eq!(
        s.position(M, 7),
        Position {
            size: 3 * W,
            quote,
            last_funding: 11,
            ..Position::default()
        }
    );
    assert_eq!(s.balance(USDC, 7), i(0));
    assert_eq!(s.market(M).unwrap().open_interest, (3 * W) as u128);
    s.end_tx().unwrap();
}
#[test]
fn place_order_without_fills_is_ignored() {
    let mut s = state();
    let before = s.clone();
    assert_eq!(s.apply(&OM, &place(PM, 7, Buy)).unwrap(), Applied::Ignored);
    assert_eq!(s, before);
}
#[test]
fn maker_chunk_applies_immediately_and_credits_pnl_on_close() {
    let mut s = state();
    seed(&mut s, 9, long(W, -100 * W));
    // Sell chunk of 1W at price 120, fee 2W, funding 4: owed funding is 4 wei.
    assert_eq!(
        s.apply(&PM, &chunk(9, Sell, 12_000_000, W, 2 * W, 4))
            .unwrap(),
        Applied::Changed
    );
    assert_eq!(
        s.position(M, 9),
        Position {
            last_funding: 4,
            ..Position::default()
        }
    );
    assert_eq!(s.balance(USDC, 9), i(18 * W - 4));
    assert_eq!(s.market(M).unwrap().open_interest, 0);
    assert!(s.inexact().is_empty());
}
#[test]
fn otc_applies_maker_then_taker_with_floor_quote() {
    let mut s = state();
    // 3 wei at price 0.5: Q = floor(1.5) = 1 for both parties, whatever their side.
    assert_eq!(
        s.apply(&PM, &otc(ALICE, BOB, Sell, 3, W / 2, 2)).unwrap(),
        Applied::Changed
    );
    assert_eq!(
        s.position(M, 7),
        Position {
            size: -3,
            quote: 1,
            last_funding: 2,
            ..Position::default()
        }
    );
    assert_eq!(
        s.position(M, 9),
        Position {
            size: 3,
            quote: -1,
            last_funding: 2,
            ..Position::default()
        }
    );
    assert_eq!(s.market(M).unwrap().open_interest, 6);
}
#[test]
fn otc_with_an_unregistered_party_is_an_error() {
    let mut s = state();
    assert!(
        matches!(s.apply(&PM, &otc(ALICE, STRANGER, Sell, 3, W, 0)), Err(ReduceError::UnknownAccount(a)) if a == STRANGER)
    );
}
#[test]
fn short_bought_exactly_to_zero_is_applied_as_one_close() {
    let mut s = state();
    seed(&mut s, 7, long(-3 * W, 300 * W));
    s.apply(&PM, &take(7, Buy, 100_000, W, 2, 0, 0)).unwrap();
    // This level takes the short exactly to zero, which the contract treats as a flip and settles in slices.
    // Every slice is a reduction or the close, so the placement equals one aggregate fill.
    s.apply(&PM, &take(7, Buy, 100_000, 2 * W, 3, 0, 0))
        .unwrap();
    assert_eq!(s.position(M, 7), long(-3 * W, 300 * W));
    assert_eq!(s.apply(&OM, &place(PM, 7, Buy)).unwrap(), Applied::Changed);
    assert_eq!(s.position(M, 7), Position::default());
    assert_eq!(s.balance(USDC, 7), i(297 * W - 5));
    assert_eq!(s.market(M).unwrap().open_interest, 0);
    assert!(s.inexact().is_empty());
    s.end_tx().unwrap();
}
#[test]
fn flip_that_ends_on_the_other_side_is_inexact() {
    let mut s = state();
    seed(&mut s, 7, long(-W, 100 * W));
    s.apply(&PM, &take(7, Buy, 100_000, 2 * W, 0, 0, 0))
        .unwrap();
    // Nothing is known to be inexact until the placement is complete.
    assert!(s.inexact().is_empty());
    s.apply(&OM, &place(PM, 7, Buy)).unwrap();
    assert_eq!(s.inexact(), [(M, 7, Inexact::TakerFlip)]);
    assert_eq!(s.position(M, 7), long(-W, 100 * W));
    s.end_tx().unwrap();
}
#[test]
fn flip_to_flat_then_a_further_level_is_inexact() {
    let mut s = state();
    seed(&mut s, 7, long(-W, 100 * W));
    s.apply(&PM, &take(7, Buy, 100_000, W, 0, 0, 0)).unwrap();
    s.apply(&PM, &take(7, Buy, 100_000, W, 0, 0, 0)).unwrap();
    s.apply(&OM, &place(PM, 7, Buy)).unwrap();
    assert_eq!(s.inexact(), [(M, 7, Inexact::TakerFlip)]);
    assert_eq!(s.position(M, 7), long(-W, 100 * W));
}
#[test]
fn flat_ending_flip_in_a_liquidation_is_inexact() {
    let mut s = state();
    seed(&mut s, 7, long(-W, 100 * W));
    // A liquidation charges the raw surcharge per slice and refunds the excess at the flush: that the totals
    // equal the event fees is derived, and no mainnet transaction has confirmed it. The placement is applied,
    // and reported once the `Liquidate` marker shows what it was.
    s.apply(&PM, &take(7, Buy, 100_000, W, 5, 2, 0)).unwrap();
    s.apply(&OM, &place(PM, 7, Buy)).unwrap();
    assert!(s.inexact().is_empty());
    assert_eq!(
        s.apply(&STRANGER, &liquidate(7, Buy)).unwrap(),
        Applied::Ignored
    );
    assert_eq!(s.apply(&PM, &liquidate(7, Buy)).unwrap(), Applied::Changed);
    assert_eq!(s.inexact(), [(M, 7, Inexact::TakerFlip)]);
    assert_eq!(s.position(M, 7), Position::default());
    s.end_tx().unwrap();
    // The marker of a later transaction does not reach back.
    assert_eq!(s.apply(&PM, &liquidate(7, Buy)).unwrap(), Applied::Ignored);
}
#[test]
fn liquidation_applied_as_one_fill_stays_exact() {
    let mut s = state();
    seed(&mut s, 7, long(W, -100 * W));
    s.apply(&PM, &take(7, Sell, 12_000_000, W, 5, 2, 0))
        .unwrap();
    s.apply(&OM, &place(PM, 7, Sell)).unwrap();
    assert_eq!(s.apply(&PM, &liquidate(7, Sell)).unwrap(), Applied::Ignored);
    assert!(s.inexact().is_empty());
}
#[test]
fn long_sold_exactly_to_zero_is_not_a_flip() {
    let mut s = state();
    seed(&mut s, 7, long(W, -100 * W));
    s.apply(&PM, &take(7, Sell, 12_000_000, W, 0, 0, 0))
        .unwrap();
    assert!(s.inexact().is_empty());
    s.apply(&OM, &place(PM, 7, Sell)).unwrap();
    assert_eq!(s.position(M, 7), Position::default());
    assert_eq!(s.balance(USDC, 7), i(20 * W));
}
#[test]
fn level_after_the_position_is_pending_flat_flips() {
    let mut s = state();
    seed(&mut s, 7, long(W, -100 * W));
    s.apply(&PM, &take(7, Sell, 100_000, W, 0, 0, 0)).unwrap();
    assert!(s.inexact().is_empty());
    // Stored 1W minus the pending 1W is zero with a non-empty accumulator: R§2.1 calls that a flip.
    s.apply(&PM, &take(7, Sell, 100_000, W, 0, 0, 0)).unwrap();
    // The placement ends short, so at its PlaceOrder it is reported and not applied.
    assert!(s.inexact().is_empty());
    s.apply(&OM, &place(PM, 7, Sell)).unwrap();
    assert_eq!(s.position(M, 7), long(W, -100 * W));
    assert_eq!(s.inexact(), [(M, 7, Inexact::TakerFlip)]);
}
#[test]
fn opening_from_flat_over_two_levels_does_not_flip() {
    let mut s = state();
    s.apply(&PM, &take(7, Buy, 100_000, W, 0, 0, 0)).unwrap();
    s.apply(&PM, &take(7, Buy, 100_000, W, 0, 0, 0)).unwrap();
    s.apply(&OM, &place(PM, 7, Buy)).unwrap();
    assert!(s.inexact().is_empty());
    assert_eq!(s.position(M, 7), long(2 * W, -2 * W));
}
#[test]
fn isolated_maker_chunk_with_an_unknown_gap_is_reported() {
    let mut s = state();
    let isolated = Position {
        leverage: 10,
        margin_mode: MarginMode::Isolated,
        ..Position::default()
    };
    s.set_position(M, 9, isolated);
    s.apply(&PM, &chunk(9, Buy, 10_000_000, W, 0, 0)).unwrap();
    // The fill itself is applied (margin for the increase included); only the resting-gap credit is missing.
    assert_eq!(
        s.position(M, 9),
        Position {
            size: W,
            quote: -100 * W,
            isolated_balance: (10 * W) as u128,
            ..isolated
        }
    );
    assert_eq!(s.inexact(), [(M, 9, Inexact::IsolatedMakerCredit)]);
    // A later fill still applies, and the mark is neither lost nor duplicated.
    s.apply(&PM, &chunk(9, Buy, 10_000_000, W, 0, 0)).unwrap();
    assert_eq!(s.position(M, 9).size, 2 * W);
    assert_eq!(s.inexact(), [(M, 9, Inexact::IsolatedMakerCredit)]);
    // Re-seeding the position clears the mark.
    s.set_position(M, 9, isolated);
    assert!(s.inexact().is_empty());
}
#[test]
fn a_skipped_isolated_credit_leaves_the_balance_unknown_until_it_is_set() {
    let mut s = state();
    let isolated = Position {
        leverage: 10,
        margin_mode: MarginMode::Isolated,
        ..Position::default()
    };
    s.set_position(M, 9, isolated);
    assert!(!s.isolated_unknown(M, 9));
    s.apply(&PM, &chunk(9, Buy, 10_000_000, W, 0, 0)).unwrap();
    assert!(s.isolated_unknown(M, 9));
    // Reading the report away does not make the balance known.
    s.take_inexact();
    assert!(s.isolated_unknown(M, 9));
    assert!(!s.isolated_unknown(M, 7));
    assert_eq!(s.isolated_unknowns().collect::<Vec<_>>(), [(M, 9)]);
    // The event carries the absolute balance the contract stored.
    let set = risex_abi::Event::Risex(
        risex_abi::RisexEventsEvents::UpdateIsolatedPositionMarginBalance(
            risex_abi::RisexEvents::UpdateIsolatedPositionMarginBalance {
                account: BOB,
                marketId: M,
                oldBalance: u(10 * W),
                newBalance: u(11 * W),
            },
        ),
    );
    s.apply(&PM, &set).unwrap();
    assert!(!s.isolated_unknown(M, 9));
    assert_eq!(s.position(M, 9).isolated_balance, (11 * W) as u128);
}
#[test]
fn seeding_the_position_makes_its_isolated_balance_known() {
    let mut s = state();
    let isolated = Position {
        leverage: 10,
        margin_mode: MarginMode::Isolated,
        ..Position::default()
    };
    s.set_position(M, 9, isolated);
    s.apply(&PM, &chunk(9, Buy, 10_000_000, W, 0, 0)).unwrap();
    s.set_position(M, 9, isolated);
    assert!(!s.isolated_unknown(M, 9));
}
#[test]
fn isolated_maker_chunk_with_a_known_gap_is_exact() {
    let mut s = state();
    let isolated = Position {
        leverage: 10,
        margin_mode: MarginMode::Isolated,
        ..Position::default()
    };
    s.set_position(M, 9, isolated);
    // The maker bought: the bid gap is the one credited, per unit of the chunk's size.
    s.seed_gaps(
        M,
        9,
        risex_state::gaps::Gaps {
            bid: W as u128,
            ask: 5 * W as u128,
        },
    );
    s.apply(&PM, &chunk(9, Buy, 10_000_000, W, 0, 0)).unwrap();
    assert_eq!(
        s.position(M, 9),
        Position {
            size: W,
            quote: -100 * W,
            isolated_balance: (11 * W) as u128,
            ..isolated
        }
    );
    assert!(s.inexact().is_empty());
}
#[test]
fn dangling_accumulator_fails_end_tx() {
    let mut s = state();
    s.apply(&PM, &take(7, Buy, 100_000, W, 0, 0, 0)).unwrap();
    assert!(matches!(
        s.end_tx(),
        Err(ReduceError::DanglingTakerFill { market: M, user: 7 })
    ));
    // The failed transaction's accumulator does not leak into the next one.
    s.end_tx().unwrap();
}
#[test]
fn event_from_another_contract_is_ignored() {
    let mut s = state();
    let before = s.clone();
    assert_eq!(
        s.apply(&STRANGER, &take(7, Buy, 100_000, W, 0, 0, 0))
            .unwrap(),
        Applied::Ignored
    );
    assert_eq!(
        s.apply(&STRANGER, &chunk(9, Buy, 100_000, W, 0, 0))
            .unwrap(),
        Applied::Ignored
    );
    assert_eq!(
        s.apply(&STRANGER, &otc(ALICE, BOB, Sell, 3, W, 0)).unwrap(),
        Applied::Ignored
    );
    assert_eq!(s, before);
    s.end_tx().unwrap();
}
#[test]
fn place_order_for_another_protocol_is_ignored() {
    let mut s = state();
    s.apply(&PM, &take(7, Buy, 100_000, W, 0, 0, 0)).unwrap();
    assert_eq!(
        s.apply(&OM, &place(STRANGER, 7, Buy)).unwrap(),
        Applied::Ignored
    );
    assert_eq!(
        s.apply(&STRANGER, &place(PM, 7, Buy)).unwrap(),
        Applied::Ignored
    );
    assert_eq!(s.position(M, 7), Position::default());
}
#[test]
fn place_order_closes_only_its_own_side() {
    let mut s = state();
    s.apply(&PM, &take(7, Buy, 100_000, W, 0, 0, 0)).unwrap();
    assert_eq!(s.apply(&OM, &place(PM, 7, Sell)).unwrap(), Applied::Ignored);
    assert_eq!(s.apply(&OM, &place(PM, 9, Buy)).unwrap(), Applied::Ignored);
    assert_eq!(s.position(M, 7), Position::default());
}
#[test]
fn unknown_market_is_an_error() {
    let mut s = state();
    assert!(matches!(
        s.apply(&PM, &take_in(99, 7, Buy)),
        Err(ReduceError::UnknownMarket(99))
    ));
}
#[test]
fn liquidation_levels_use_the_event_liquidation_fee() {
    let mut s = state();
    seed(&mut s, 7, long(2 * W, -200 * W));
    // Taker fee 5, this level's share of the capped surcharge -2 (a level can give some back).
    s.apply(&PM, &take(7, Sell, 100_000, W, 5, -2, 0)).unwrap();
    s.apply(&OM, &place(PM, 7, Sell)).unwrap();
    assert_eq!(s.position(M, 7), long(W, -200 * W + W - 3));
}

#[test]
fn a_taker_rate_that_exceeds_int16_with_its_builder_rate_is_an_error() {
    // No book in this market: the rate reaches the settlement without passing the book's own check.
    let mut s = state();
    s.apply(&PM, &take(7, Buy, 100_000, W, 3, 0, 11)).unwrap();
    let fees = (0, i16::MAX, 1);
    let place = place_order(PM, ephemeral_wide(7, Buy), 0, 0, fees, false);
    assert!(matches!(s.apply(&OM, &place), Err(ReduceError::Math(_))));
}
