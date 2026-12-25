//! Contracts v0.1.32: a voluntary partial reduce of an Isolated position settles the closed slice, a forced close
//! keeps its reserve in the position; trusted makers' margin scales; the trading halt.
//!
//! A forced close is known only by the marker after its fills. Its tests compare with a state on the older rule,
//! where nothing is ever released: that is what the contract does to the target of a forced close.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{Address, U256};
use common::*;
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_state::{
    ISOLATED_RELEASE_FROM,
    book::Book,
    gaps::Gaps,
    ids::Side::{self, Buy, Sell},
    position::{MarginMode, Position},
    reduce::{Applied, Inexact},
    state::State,
};

const STEP: i128 = W / 1000;
/// Price 1.0 in ticks of the test market.
const PX: u32 = 100_000;

/// Isolated at 10x, entered at 100: 4 units long on a reserve of 40.
fn long_4() -> Position {
    Position {
        size: 4 * W,
        quote: -400 * W,
        leverage: 10,
        margin_mode: MarginMode::Isolated,
        isolated_balance: 40 * W as u128,
        ..Position::default()
    }
}

fn flat() -> Position {
    Position {
        size: 0,
        quote: 0,
        isolated_balance: 0,
        ..long_4()
    }
}

/// Alice (7) holds [`long_4`]; Bob (9) is flat, Isolated too.
fn seeded(release: bool) -> State {
    let mut s = state();
    s.set_isolated_release(release);
    seed(&mut s, 7, long_4());
    seed(&mut s, 9, flat());
    s
}

const fn upgraded(implementation: Address) -> Event {
    Event::Risex(Ev::Upgraded(E::Upgraded { implementation }))
}

fn adl(account: Address, sizes: &[i128]) -> Event {
    Event::Risex(Ev::ADL(E::ADL {
        account,
        marketId: M,
        counterparties: vec![BOB; sizes.len()],
        sizes: sizes.iter().map(|size| u(*size)).collect(),
        price: U256::ZERO,
    }))
}

/// `steps` units sold by Alice at `price` as one placement.
fn sell(s: &mut State, units: i128, price: u32) {
    s.apply(&PM, &take(7, Sell, price * PX, units * W, 0, 0, 0))
        .unwrap();
    s.apply(&OM, &place(PM, 7, Sell)).unwrap();
}

#[test]
fn the_rule_starts_at_the_perps_managers_upgrade() {
    let mut s = seeded(false);
    sell(&mut s, 1, 110);
    // The older rule: the profit stays in the quote and the reserve in the position.
    let kept = Position {
        size: 3 * W,
        quote: -290 * W,
        ..long_4()
    };
    assert_eq!((s.position(M, 7), s.balance(USDC, 7)), (kept, i(0)));

    for (emitter, implementation) in [(PM, STRANGER), (OM, ISOLATED_RELEASE_FROM)] {
        s.apply(&emitter, &upgraded(implementation)).unwrap();
        assert!(!s.isolated_release());
    }
    assert_eq!(
        s.apply(&PM, &upgraded(ISOLATED_RELEASE_FROM)),
        Ok(Applied::Changed)
    );
    assert!(s.isolated_release());

    // One unit of three at 110: of the quote -290 the kept two keep 193.33.., rounded toward zero, and of the 40 the
    // slice releases a third, rounded down.
    sell(&mut s, 1, 110);
    let kept_quote = -(580 * W / 3);
    let after = s.position(M, 7);
    assert_eq!((after.size, after.quote), (2 * W, kept_quote));
    assert_eq!(after.isolated_balance, (40 * W - 40 * W / 3) as u128);
    assert_eq!(s.balance(USDC, 7), i(-290 * W + 110 * W - kept_quote));
}

#[test]
fn an_otc_reduce_releases_for_both_parties() {
    let mut s = seeded(true);
    let short = Position {
        size: -4 * W,
        quote: 400 * W,
        ..long_4()
    };
    seed(&mut s, 9, short);
    // Alice sells one unit to Bob at 110: Alice's slice gains 10; Bob's loses 10, all its released reserve covers.
    s.apply(&PM, &otc(ALICE, BOB, Sell, W, 110 * W, 0)).unwrap();
    let kept = Position {
        size: 3 * W,
        quote: -300 * W,
        isolated_balance: 30 * W as u128,
        ..long_4()
    };
    assert_eq!((s.position(M, 7), s.balance(USDC, 7)), (kept, i(10 * W)));
    let kept = Position {
        size: -3 * W,
        quote: 300 * W,
        ..kept
    };
    assert_eq!((s.position(M, 9), s.balance(USDC, 9)), (kept, i(-10 * W)));
}

/// The maker's side of the rule: a slice that settles leaves its order's reserve nothing to back, one under water
/// keeps it.
#[test]
fn a_maker_chunk_credits_its_gap_only_when_its_slice_did_not_settle() {
    let gaps = Gaps { bid: 0, ask: 1000 };
    for (price, position, balance) in [
        (
            110,
            Position {
                size: 3 * W,
                quote: -300 * W,
                isolated_balance: 30 * W as u128,
                ..long_4()
            },
            10 * W,
        ),
        (
            80,
            Position {
                size: 3 * W,
                quote: -320 * W,
                isolated_balance: 40 * W as u128 + 1000,
                ..long_4()
            },
            0,
        ),
    ] {
        let mut s = seeded(true);
        s.seed_gaps(M, 7, gaps);
        s.apply(&PM, &chunk(7, Sell, price * PX, W, 0, 0)).unwrap();
        assert_eq!(s.position(M, 7), position, "at {price}");
        assert_eq!(s.balance(USDC, 7), i(balance), "at {price}");
    }
}

/// Both states after the same events: the one that releases must end as the one that never does.
fn same_as_never_released(events: &[(Address, Event)]) -> State {
    let (mut on, mut off) = (seeded(true), seeded(false));
    for (emitter, event) in events {
        on.apply(emitter, event).unwrap();
        off.apply(emitter, event).unwrap();
    }
    assert_eq!(on.position(M, 7), off.position(M, 7));
    assert_eq!(on.balance(USDC, 7), off.balance(USDC, 7));
    assert_eq!(on.market(M), off.market(M));
    assert!(on.inexact().is_empty());
    on
}

#[test]
fn a_partial_liquidation_keeps_the_reserve() {
    // At a profit, at a loss the reserve covers, and under water, where nothing had been released.
    for price in [110, 95, 80] {
        let s = same_as_never_released(&[
            (PM, take(7, Sell, price * PX, W, 5, 2, 0)),
            (OM, place(PM, 7, Sell)),
            (PM, liquidate(7, Sell)),
        ]);
        assert_eq!(s.position(M, 7).isolated_balance, 40 * W as u128);
        assert_eq!(s.balance(USDC, 7), i(0));
    }
    // The whole position: closed, whatever its steps did.
    let s = same_as_never_released(&[
        (PM, take(7, Sell, 95 * PX, 4 * W, 5, 2, 0)),
        (OM, place(PM, 7, Sell)),
        (PM, liquidate(7, Sell)),
    ]);
    assert_eq!(s.position(M, 7), flat());
}

/// With a book the placement is settled level by level; its marker finds the same release.
#[test]
fn a_partial_liquidation_in_a_booked_market_keeps_the_reserve() {
    let run = |release: bool, marker: bool| {
        let mut s = state();
        s.set_isolated_release(release);
        let mut book = Book::new(STEP as u64, 10_000_000_000_000, 0);
        book.rest(buy_id(1), 5, 0, PX, 0, false).unwrap();
        s.set_book(M, book);
        seed(
            &mut s,
            7,
            Position {
                size: 4 * STEP,
                quote: -4 * STEP,
                isolated_balance: 1000 * STEP as u128,
                ..long_4()
            },
        );
        s.apply(&PM, &take(7, Sell, PX, STEP, 0, 0, 0)).unwrap();
        let order = place_order(PM, ephemeral_wide(7, Sell), 1, PX, (0, 0, 0), false);
        s.apply(&OM, &order).unwrap();
        if marker {
            s.apply(&PM, &liquidate(7, Sell)).unwrap();
        }
        s.position(M, 7).isolated_balance
    };
    assert_eq!(run(true, false), 750 * STEP as u128);
    assert_eq!(run(true, true), run(false, true));
    assert_eq!(run(false, true), 1000 * STEP as u128);
}

#[test]
fn only_the_liquidated_placement_is_taken_back() {
    let mut s = seeded(true);
    // Two sells of one unit in one transaction have the same ephemeral id only if they are the same order; a
    // reduce that is not the order's (an OTC match) stays released.
    s.apply(&PM, &otc(ALICE, BOB, Sell, W, 110 * W, 0)).unwrap();
    sell(&mut s, 1, 110);
    s.apply(&PM, &liquidate(7, Sell)).unwrap();
    let after = Position {
        size: 2 * W,
        quote: (-300 + 110) * W,
        isolated_balance: 30 * W as u128,
        ..long_4()
    };
    assert_eq!((s.position(M, 7), s.balance(USDC, 7)), (after, i(10 * W)));
    s.end_tx().unwrap();

    // The marker of a later transaction does not reach back.
    sell(&mut s, 1, 110);
    let released = s.position(M, 7);
    s.end_tx().unwrap();
    assert_eq!(s.apply(&PM, &liquidate(7, Sell)), Ok(Applied::Ignored));
    assert_eq!(s.position(M, 7), released);
}

/// The target of an auto-deleveraging is the maker of one match for each counterparty with a size.
#[test]
fn an_auto_deleveraged_position_keeps_its_reserve_over_every_step() {
    for prices in [[110, 110], [95, 95], [110, 80]] {
        let step = |price: i128| (PM, otc(ALICE, BOB, Sell, W, price * W, 0));
        let s = same_as_never_released(&[
            step(prices[0]),
            step(prices[1]),
            // The second counterparty took nothing: it has no match.
            (PM, adl(ALICE, &[W, 0, W])),
        ]);
        assert_eq!(s.position(M, 7).isolated_balance, 40 * W as u128);
        assert_eq!(s.balance(USDC, 7), i(0));
    }
}

#[test]
fn an_auto_deleveraging_to_zero_realizes_the_same_total() {
    let s = same_as_never_released(&[
        (PM, otc(ALICE, BOB, Sell, W, 110 * W, 0)),
        (PM, otc(ALICE, BOB, Sell, 3 * W, 110 * W, 0)),
        (PM, adl(ALICE, &[W, 3 * W])),
    ]);
    assert_eq!(s.position(M, 7), flat());
    assert_eq!(s.balance(USDC, 7), i(40 * W));
}

/// The counterparty of a forced close fills voluntarily, and so does the maker of an OTC match made before it.
#[test]
fn an_auto_deleveraging_takes_back_its_own_matches_of_its_target_only() {
    let mut s = seeded(true);
    let short = Position {
        size: -4 * W,
        quote: 400 * W,
        ..long_4()
    };
    seed(&mut s, 9, short);
    let sold = otc(ALICE, BOB, Sell, W, 110 * W, 0);
    s.apply(&PM, &sold).unwrap();
    let before = s.position(M, 7);
    s.apply(&PM, &sold).unwrap();
    let bob = s.position(M, 9);
    s.apply(&PM, &adl(ALICE, &[W])).unwrap();
    // Alice: the first match stays settled, the second leaves its quote and its reserve in the position.
    let after = Position {
        size: 2 * W,
        quote: before.quote + 110 * W,
        ..before
    };
    assert_eq!((s.position(M, 7), s.balance(USDC, 7)), (after, i(10 * W)));
    assert_eq!(s.position(M, 9), bob);
    assert_eq!(bob.isolated_balance, 20 * W as u128);
}

/// Whether a slice under water settles depends on the reserve; with that unknown the quote may be wrong too.
#[test]
fn a_partial_reduce_of_an_unknown_reserve_is_reported() {
    for release in [true, false] {
        let mut s = seeded(release);
        // No gaps are known, so the credit of this chunk is missing.
        s.apply(&PM, &chunk(7, Buy, 100 * PX, W, 0, 0)).unwrap();
        assert_eq!(s.inexact(), [(M, 7, Inexact::IsolatedMakerCredit)]);
        s.end_tx().unwrap();
        sell(&mut s, 1, 110);
        let reported = s.inexact().contains(&(M, 7, Inexact::TakerFlip));
        assert_eq!(reported, release);
    }
}

const fn scale(user: u32, scale: u32) -> Event {
    Event::Risex(Ev::SetMakerMarginScale(E::SetMakerMarginScale {
        userId: user,
        scale,
    }))
}

const fn trusted(user: u32, trusted: bool) -> Event {
    Event::Risex(Ev::SetTrustedMaker(E::SetTrustedMaker {
        userId: user,
        trusted,
    }))
}

#[test]
fn a_makers_margin_scale_lives_as_long_as_its_trust() {
    let mut s = state();
    s.report_touched(true);
    s.apply(&PM, &trusted(9, true)).unwrap();
    assert_eq!(s.maker_scale(9), 0);
    assert!(s.take_touched().users.is_empty());
    s.apply(&PM, &scale(9, 500_000)).unwrap();
    assert_eq!((s.maker_scale(9), s.maker_scale(7)), (500_000, 0));
    assert_eq!(s.take_touched().users, [9]);
    // The full margin is stored as no scale.
    s.apply(&PM, &scale(9, 1_000_000)).unwrap();
    assert_eq!(s.maker_scale(9), 0);
    s.apply(&PM, &scale(9, 250_000)).unwrap();
    assert_eq!(s.apply(&OM, &trusted(9, false)), Ok(Applied::Ignored));
    assert_eq!(s.maker_scale(9), 250_000);
    s.take_touched();
    s.apply(&PM, &trusted(9, false)).unwrap();
    assert_eq!((s.maker_scale(9), s.maker_scales().count()), (0, 0));
    assert_eq!(s.take_touched().users, [9]);
}

#[test]
fn a_trading_halt_is_the_markets_and_leaves_its_prices() {
    let halt = |halted: bool| {
        Event::Risex(Ev::TradingHaltUpdated(E::TradingHaltUpdated {
            marketId: M,
            halted,
        }))
    };
    let mut s = state();
    seed_oracle(&mut s);
    s.report_touched(true);
    let prices = s.prices(M);
    for halted in [true, false] {
        s.apply(&ORACLE, &halt(halted)).unwrap();
        assert_eq!(s.oracle().trading_halted(M), halted);
        assert_eq!(s.prices(M), prices);
        assert_eq!(s.take_touched().markets, [M]);
    }
    assert_eq!(s.apply(&PM, &halt(true)), Ok(Applied::Ignored));
    assert!(!s.oracle().trading_halted(M));
}

/// The side does not matter: a short's quote is positive, and the kept part of it is rounded up.
#[test]
fn a_short_reduces_as_a_long_does() {
    let mut s = state();
    s.set_isolated_release(true);
    let short = Position {
        size: -3,
        quote: 10,
        isolated_balance: 10,
        ..long_4()
    };
    seed(&mut s, 7, short);
    let side: Side = Buy;
    s.apply(&PM, &otc(ALICE, BOB, side, 1, 0, 0)).unwrap();
    let kept = Position {
        size: -2,
        quote: 7,
        isolated_balance: 7,
        ..short
    };
    assert_eq!((s.position(M, 7), s.balance(USDC, 7)), (kept, i(3)));
}
