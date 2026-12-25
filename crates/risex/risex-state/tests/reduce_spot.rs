//! The spot part of the state: what each event changes, what each refuses, and what an account's orders lock.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{Address, I256, U256, Uint};
use common::*;
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_state::{
    book::{Book, BookError},
    ids::Side::{self, Buy, Sell},
    reduce::{Applied, ReduceError},
    spot::{Spot, SpotMarket},
    state::State,
};
use std::collections::BTreeMap;

const SPOT: Address = Address::repeat_byte(0x5a);
const LEDGER: Address = Address::repeat_byte(0x5b);
const ETH: Address = Address::repeat_byte(0xe7);
const ID: u16 = 0x8002;
/// One step is 0.001 ETH; at `PX` the price is 2,000, so a step quotes 2 USDC.
const STEP: i128 = W / 1000;
const PX: u32 = 200_000;
/// 100 parts per million of a step's 2 USDC.
const STEP_FEE: i128 = 2 * W / 10_000;

/// Alice (7) with 100 USDC and Bob (9) with 1 ETH, in one empty market.
fn state_with_spot() -> State {
    let mut spot = Spot::new([(ETH, 18), (USDC, 6)]);
    let market = SpotMarket {
        base: ETH,
        quote: USDC,
    };
    spot.set_market(
        ID,
        market,
        Book::new(STEP as u64, 10_000_000_000_000_000, 0),
    );
    spot.set_balance(USDC, 7, i(100 * W));
    spot.set_balance(ETH, 9, i(W));
    let mut s = state();
    s.set_spot(Some(spot));
    s
}

fn on_spot(event: Event) -> Event {
    let Event::Risex(event) = event else {
        unreachable!()
    };
    Event::Risex(match event {
        Ev::PlaceOrder(mut e) => {
            (e.protocol, e.marketId) = (SPOT, ID);
            Ev::PlaceOrder(e)
        }
        Ev::CancelOrder(mut e) => {
            (e.protocol, e.marketId) = (SPOT, ID);
            Ev::CancelOrder(e)
        }
        Ev::SettlementProgressed(mut e) => {
            (e.protocol, e.marketId) = (SPOT, ID);
            Ev::SettlementProgressed(e)
        }
        _ => unreachable!(),
    })
}

/// A resting order with a maker rate, ppm.
fn rests(owner: u32, side: Side, steps: u32, rate: i16) -> Event {
    let wide = resting_wide(owner, side);
    on_spot(place_order(SPOT, wide, steps, PX, (rate, 300, 0), false))
}

/// A taker's `PlaceOrder` that leaves nothing on the book.
fn took(owner: u32, side: Side, steps: u32) -> Event {
    let wide = ephemeral_wide(owner, side);
    on_spot(place_order(SPOT, wide, steps, PX, (0, 300, 0), false))
}

fn cancels(owner: u32, side: Side) -> Event {
    on_spot(cancel(SPOT, resting_wide(owner, side)))
}

fn takes(owner: u32, side: Side, steps: i128) -> Event {
    Event::Risex(Ev::OnTakeLevel_0(E::OnTakeLevel_0 {
        marketId: ID,
        takerOrderId: Uint::from(ephemeral_wide(owner, side)),
        tickLevel: Uint::from(PX),
        matchedSize: (steps * STEP) as u128,
        takerFee: I256::ZERO,
    }))
}

fn settles(owner: u32, side: Side, steps: i128, fee: i128, fully: bool) -> Event {
    Event::Risex(Ev::OnSettleMakerChunk_0(E::OnSettleMakerChunk_0 {
        marketId: ID,
        makerOrderId: Uint::from((u64::from(owner) << 1) | side as u64),
        tickLevel: Uint::from(PX),
        claimSize: (steps * STEP) as u128,
        makerFee: i(fee),
        makerFullyClaimed: fully,
    }))
}

fn moves(account: Address, token: Address, old: i128, new: i128) -> Event {
    Event::Risex(Ev::BalanceUpdated(E::BalanceUpdated {
        account,
        token,
        oldBalance: i(old),
        newBalance: i(new),
    }))
}

fn deposits(account: Address, token: Address, raw: i128) -> Event {
    Event::Risex(Ev::Deposited_0(E::Deposited_0 {
        payer: STRANGER,
        account,
        token,
        amount: u(raw),
    }))
}

fn withdraws(account: Address, token: Address, raw: i128) -> Event {
    Event::Risex(Ev::Withdrawn(E::Withdrawn {
        account,
        to: STRANGER,
        token,
        amount: u(raw),
    }))
}

const fn listed(token: Address) -> Event {
    Event::Risex(Ev::SupportedTokenUpdated(E::SupportedTokenUpdated {
        sender: STRANGER,
        token,
        isSupported: true,
    }))
}

fn collects(protocol: Address, amount: i128) -> Event {
    Event::Risex(Ev::CollectedFees(E::CollectedFees {
        protocol,
        token: USDC,
        amount: u(amount),
    }))
}

fn deducts(amount: i128) -> Event {
    Event::Risex(Ev::DeductedFees(E::DeductedFees {
        protocol: SPOT,
        token: USDC,
        amount: u(amount),
    }))
}

fn pays_out(raw: i128) -> Event {
    Event::Risex(Ev::WithdrawTradingFees(E::WithdrawTradingFees {
        protocol: SPOT,
        sender: STRANGER,
        token: USDC,
        amount: u(raw),
        to: STRANGER,
    }))
}

fn opens(id: u16) -> Event {
    let mut e = E::OpenMarket_1 {
        marketId: id,
        ..Default::default()
    };
    (e.config.baseToken, e.config.quoteToken) = (ETH, USDC);
    (e.config.stepSize, e.config.stepPrice) = (STEP as u64, 10_000_000_000_000_000);
    Event::Risex(Ev::OpenMarket_1(e))
}

fn change(s: &mut State, emitter: Address, event: &Event) {
    assert_eq!(s.apply(&emitter, event), Ok(Applied::Changed), "{event:?}");
}

fn lock(s: &State, user: u32) -> (U256, U256) {
    s.spot().unwrap().stored_lock(ID, user).unwrap()
}

/// `(stored, balance, locked, available)` of a token.
fn amounts(s: &State, user: u32, token: Address) -> (I256, I256, U256, I256) {
    let of = s.spot().unwrap().amounts(user).unwrap();
    let a = of.get(&token).copied().unwrap_or_default();
    (a.stored, a.balance, a.locked, a.available)
}

#[test]
fn a_buy_locks_its_quote_and_a_positive_fee_and_a_sell_its_base() {
    for (rate, locked) in [
        (100, 6_000_600_000_000_000_000),
        (-100, 6_000_000_000_000_000_000),
    ] {
        let mut s = state_with_spot();
        change(&mut s, OM, &rests(7, Buy, 3, rate));
        assert_eq!(lock(&s, 7), (U256::ZERO, u(locked)));
        let available = i(100 * W - locked);
        let all = i(100 * W);
        assert_eq!(amounts(&s, 7, USDC), (all, all, u(locked), available));
    }
    let mut s = state_with_spot();
    change(&mut s, OM, &rests(9, Sell, 3, 100));
    assert_eq!(lock(&s, 9), (u(3 * STEP), U256::ZERO));
    let (one, locked) = (i(W), u(3 * STEP));
    assert_eq!(amounts(&s, 9, ETH), (one, one, locked, i(W - 3 * STEP)));
}

/// Alice's buy of three steps, one of them sold to her by Bob: the taker's side settles at once, hers with her chunk.
#[test]
fn a_fill_counts_for_the_maker_before_its_chunk_and_is_stored_with_it() {
    let mut s = state_with_spot();
    change(&mut s, OM, &rests(7, Buy, 3, 100));
    change(&mut s, LEDGER, &moves(BOB, ETH, W, W - STEP));
    change(&mut s, LEDGER, &moves(BOB, USDC, 0, 2 * W));
    change(&mut s, SPOT, &takes(9, Sell, 1));
    change(&mut s, OM, &took(9, Sell, 1));
    s.end_tx().unwrap();

    let paid = 2 * W + STEP_FEE;
    // The contract releases nothing until the chunk settles; its projected views count the fill already.
    assert_eq!(lock(&s, 7), (U256::ZERO, u(3 * paid)));
    let left = 100 * W - paid;
    let usdc = (i(100 * W), i(left), u(2 * paid), i(left - 2 * paid));
    assert_eq!(amounts(&s, 7, USDC), usdc);
    let eth = (I256::ZERO, i(STEP), U256::ZERO, i(STEP));
    assert_eq!(amounts(&s, 7, ETH), eth);

    change(&mut s, LEDGER, &moves(ALICE, ETH, 0, STEP));
    change(&mut s, LEDGER, &moves(ALICE, USDC, 100 * W, left));
    change(&mut s, SPOT, &settles(7, Buy, 1, STEP_FEE, false));
    s.end_tx().unwrap();
    assert_eq!(lock(&s, 7), (U256::ZERO, u(2 * paid)));
    let usdc = (i(left), i(left), u(2 * paid), i(left - 2 * paid));
    assert_eq!(amounts(&s, 7, USDC), usdc);
}

#[test]
fn a_cancel_keeps_the_lock_of_a_fill_not_settled() {
    let mut s = state_with_spot();
    change(&mut s, OM, &rests(9, Sell, 3, 0));
    change(&mut s, SPOT, &takes(7, Buy, 1));
    change(&mut s, OM, &took(7, Buy, 1));
    change(&mut s, OM, &cancels(9, Sell));
    assert_eq!(lock(&s, 9), (u(STEP), U256::ZERO));
    let after = i(W - STEP);
    assert_eq!(amounts(&s, 9, ETH), (i(W), after, U256::ZERO, after));
    // The proceeds are there before they are stored.
    let two = i(2 * W);
    assert_eq!(amounts(&s, 9, USDC), (I256::ZERO, two, U256::ZERO, two));
}

/// An order that takes one step of three and rests the others: only what rests is locked.
#[test]
fn an_order_partly_taken_locks_what_it_rests() {
    let mut s = state_with_spot();
    change(&mut s, OM, &rests(9, Sell, 1, 0));
    change(&mut s, SPOT, &takes(7, Buy, 1));
    change(&mut s, OM, &rests(7, Buy, 3, 0));
    s.end_tx().unwrap();
    assert_eq!(lock(&s, 7), (U256::ZERO, u(4 * W)));
}

/// A deposit is a token amount, and it can be an account's first event: the registry's comes just before it.
#[test]
fn deposits_and_withdrawals_are_scaled_to_wad() {
    let mut s = state_with_spot();
    let carol = Address::repeat_byte(0xca);
    let unknown = deposits(carol, USDC, 5_000_000);
    let refused = Err(ReduceError::UnknownAccount(carol));
    assert_eq!(s.apply(&LEDGER, &unknown), refused);
    s.register(carol, 11);
    change(&mut s, LEDGER, &unknown);
    assert_eq!(s.spot().unwrap().balance(USDC, 11), i(5 * W));
    change(&mut s, LEDGER, &withdraws(carol, USDC, 5_000_000));
    assert_eq!(s.spot().unwrap().amounts(11).unwrap(), BTreeMap::new());
}

#[test]
fn a_balance_event_must_start_from_ours() {
    let mut s = state_with_spot();
    let refused = ReduceError::SpotBalance {
        token: USDC,
        user: 7,
        mirrored: i(100 * W),
        event: i(99 * W),
    };
    let e = moves(ALICE, USDC, 99 * W, 98 * W);
    assert_eq!(s.apply(&LEDGER, &e), Err(refused));
    // The event's word is taken, so that one miss is one error.
    change(&mut s, LEDGER, &moves(ALICE, USDC, 98 * W, 97 * W));
}

#[test]
fn a_chunk_must_be_the_one_the_book_predicted_at_its_fee() {
    let mut taken = state_with_spot();
    change(&mut taken, OM, &rests(7, Buy, 3, 100));
    change(&mut taken, SPOT, &takes(9, Sell, 1));
    change(&mut taken, OM, &took(9, Sell, 1));

    let mut s = taken.clone();
    let wrong = s.apply(&SPOT, &settles(7, Buy, 1, STEP_FEE + 1, false));
    assert!(matches!(
        wrong,
        Err(ReduceError::ChunkFee { market: ID, .. })
    ));
    let mut s = taken.clone();
    let wrong = s.apply(&SPOT, &settles(7, Buy, 2, 2 * STEP_FEE, false));
    let source = |e| match e {
        Err(ReduceError::Book { market: ID, source }) => source,
        other => panic!("{other:?}"),
    };
    assert!(matches!(source(wrong), BookError::ChunkMismatch { .. }));
    // The book is gone, and an amount that needs it says so rather than leave the locks out.
    let missing = s.spot().unwrap().amounts(7).map(|_| Applied::Changed);
    assert!(matches!(source(missing), BookError::Inconsistent(_)));
}

#[test]
fn a_take_without_its_order_is_reported_and_dropped() {
    let mut s = state_with_spot();
    change(&mut s, OM, &rests(9, Sell, 1, 0));
    change(&mut s, SPOT, &takes(7, Buy, 1));
    let dangling = ReduceError::DanglingTakerFill {
        market: ID,
        user: 7,
    };
    assert_eq!(s.end_tx(), Err(dangling));
    assert_eq!(s.end_tx(), Ok(()));
}

#[test]
fn fees_are_collected_given_back_and_paid_out() {
    let mut s = state_with_spot();
    let fees = |s: &State| s.spot().unwrap().fees(USDC);
    change(&mut s, FM, &collects(SPOT, 5 * W));
    assert_eq!(s.apply(&FM, &collects(PM, W)), Ok(Applied::Ignored));
    change(&mut s, FM, &deducts(W));
    assert_eq!(fees(&s), u(4 * W));
    // A token amount: 3 USDC.
    change(&mut s, FM, &pays_out(3_000_000));
    assert_eq!(fees(&s), u(W));
    let short = ReduceError::SpotFees {
        token: USDC,
        mirrored: u(W),
        event: u(W + 1),
    };
    assert_eq!(s.apply(&FM, &deducts(W + 1)), Err(short));
}

#[test]
fn a_market_opened_later_is_followed_and_a_held_one_kept() {
    let mut s = state_with_spot();
    change(&mut s, OM, &rests(9, Sell, 1, 0));
    assert_eq!(s.apply(&SPOT, &opens(ID)), Ok(Applied::Ignored));
    assert_eq!(lock(&s, 9), (u(STEP), U256::ZERO));
    change(&mut s, SPOT, &opens(0x8003));
    let spot = s.spot().unwrap();
    assert_eq!(
        spot.markets().map(|(id, _)| id).collect::<Vec<_>>(),
        [ID, 0x8003]
    );
    assert_eq!(spot.book(0x8003).unwrap().step_size(), STEP as u64);
}

#[test]
fn a_token_of_unknown_decimals_is_refused_when_it_is_listed() {
    let mut s = state_with_spot();
    assert_eq!(s.apply(&LEDGER, &listed(USDC)), Ok(Applied::Ignored));
    let unknown = Err(ReduceError::UnknownTokenDecimals(STRANGER));
    assert_eq!(s.apply(&LEDGER, &listed(STRANGER)), unknown);
}

/// Every event above, from a contract that does not own it and for a state that does not follow spot.
#[test]
fn nothing_moves_without_spot_or_from_another_contract() {
    let events = [
        (OM, rests(7, Buy, 3, 100)),
        (OM, cancels(7, Buy)),
        (OM, on_spot(progressed(SPOT, 1, 1))),
        (SPOT, takes(9, Sell, 1)),
        (SPOT, settles(7, Buy, 1, STEP_FEE, false)),
        (SPOT, opens(0x8003)),
        (LEDGER, moves(ALICE, USDC, 0, W)),
        (LEDGER, deposits(ALICE, USDC, 1)),
        (LEDGER, withdraws(ALICE, USDC, 1)),
        (LEDGER, listed(STRANGER)),
        (FM, collects(SPOT, W)),
        (FM, deducts(W)),
        (FM, pays_out(1)),
    ];
    let (mut without, mut with) = (state(), state_with_spot());
    for (emitter, event) in &events {
        assert_eq!(without.apply(emitter, event), Ok(Applied::Ignored));
        assert_eq!(with.apply(&STRANGER, event), Ok(Applied::Ignored));
    }
    assert_eq!((without, with), (state(), state_with_spot()));
}

/// An order id is the same in both protocols: each keeps its own book, and spot wakes no margin reader.
#[test]
fn spot_and_perps_do_not_reach_each_other() {
    let mut s = state_with_spot();
    s.set_book(M, Book::new(STEP as u64, 10_000_000_000_000, 0));
    s.report_touched(true);
    change(&mut s, OM, &rests(7, Buy, 3, 0));
    change(&mut s, LEDGER, &moves(ALICE, USDC, 100 * W, 90 * W));
    let touched = s.take_touched();
    assert_eq!(touched.spot, [7, 7]);
    assert!(touched.users.is_empty() && touched.markets.is_empty() && !touched.oracle);
    assert_eq!(s.book(M).unwrap().orders().count(), 0);

    change(&mut s, OM, &place_resting(9, Sell, 2, 100_000));
    let touched = s.take_touched();
    assert!(touched.users.iter().all(|user| *user == 9) && touched.spot.is_empty());
    assert_eq!(s.spot().unwrap().book(ID).unwrap().orders().count(), 1);
    assert_eq!(amounts(&s, 9, ETH), (i(W), i(W), U256::ZERO, i(W)));
}
