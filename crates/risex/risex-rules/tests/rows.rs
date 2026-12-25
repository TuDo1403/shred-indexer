//! The book, market, pool, global and spot rows: a state that holds each and one that breaks it.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, I256, U256, Uint};
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_rules::{Kind, Level, Owner, RULES, Venue, Verdict, check_all, owners};
use risex_state::{
    book::Book,
    ids::{RestingOrderId, Side},
    position::MarginMode,
    spot::{Spot, SpotMarket},
    state::{Market, State},
};
use risex_testkit::one_market::*;

const SPOT_NOT_NEGATIVE: &str = "account.spot_not_negative";
const OPEN_INTEREST: &str = "market.open_interest_is_positions";
const COVERS: &str = "pool.manager_covers_collateral";
/// The base token of the spot market; [`USDC`] is its quote.
const BASE: Address = Address::repeat_byte(1);
const SPOT_M: u16 = 0x8002;

fn ask(id: &str, state: &State, owner: Owner) -> Verdict {
    let rule = RULES.iter().find(|rule| rule.id == id).unwrap();
    (rule.check)(state, owner)
}

fn assert_broken(verdict: Verdict) {
    assert!(matches!(verdict, Verdict::Broken(_)), "{verdict:?}");
}

/// A book of [`USER`]'s orders: `(side, steps, tick)`.
fn book(orders: &[(Side, u32, u32)]) -> Book {
    let mut book = Book::new(STEP_SIZE, STEP_PRICE, 0);
    for (slot, &(side, steps, tick)) in (0u8..).zip(orders) {
        let id = RestingOrderId::new(side, USER, slot);
        book.rest(id, steps, 0, tick, 0, false).unwrap();
    }
    book
}

/// [`state`] with one spot market over `book`, in which [`USER`] holds 1 of the base and `quote` of USDC.
fn with_spot(book: Book, quote: i128) -> State {
    let mut spot = Spot::new([(BASE, 18), (USDC, 6)]);
    let market = SpotMarket {
        base: BASE,
        quote: USDC,
    };
    spot.set_market(SPOT_M, market, book);
    spot.set_balance(BASE, USER, i(W));
    spot.set_balance(USDC, USER, i(quote));
    let mut s = state();
    s.set_spot(Some(spot));
    s
}

#[test]
fn a_spot_balance_below_zero_holds_while_a_fill_covers_it() {
    // USER's sell of 1 at 100 is taken and its chunk has not settled: 100 is available and not stored yet.
    let sold = |quote| {
        let mut book = book(&[(Side::Sell, 1000, 1000)]);
        book.take(1000, 1000, 0).unwrap();
        ask(
            SPOT_NOT_NEGATIVE,
            &with_spot(book, quote),
            Owner::Account(USER),
        )
    };
    assert_eq!(sold(-100 * W), Verdict::Holds);
    let (stored, available) = (-100 * W - 1, -1);
    assert_eq!(
        sold(stored),
        Verdict::Broken(format!(
            "token {USDC}: stored {stored}, available {available}"
        ))
    );
}

#[test]
fn an_available_spot_amount_below_zero_breaks() {
    let of_user = |s: &State| ask(SPOT_NOT_NEGATIVE, s, Owner::Account(USER));
    assert_eq!(of_user(&with_spot(book(&[]), 100 * W)), Verdict::Holds);
    assert_broken(of_user(&with_spot(book(&[]), -1)));
    // A buy of 1 at 99 locks 99.
    let buy = [(Side::Buy, 1000, 990)];
    assert_eq!(of_user(&with_spot(book(&buy), 99 * W)), Verdict::Holds);
    assert_broken(of_user(&with_spot(book(&buy), 99 * W - 1)));
}

#[test]
fn a_crossed_book_breaks_its_venues_rule_alone() {
    for (venue, rule, other, mirror) in [
        (
            Venue::Perps,
            "book.perps.bid_below_ask",
            "book.spot.bid_below_ask",
            "book.perps.totals_match_scratch",
        ),
        (
            Venue::Spot,
            "book.spot.bid_below_ask",
            "book.perps.bid_below_ask",
            "book.spot.totals_match_scratch",
        ),
    ] {
        let market = match venue {
            Venue::Perps => M,
            Venue::Spot => SPOT_M,
        };
        let owner = Owner::Book(venue, market);
        let holding = |book: Book| match venue {
            Venue::Perps => {
                let mut s = state();
                s.set_book(M, book);
                s
            }
            Venue::Spot => with_spot(book, 0),
        };
        let of = |book: Book| ask(rule, &holding(book), owner);

        let apart = [(Side::Buy, 5, 990), (Side::Sell, 5, 1010)];
        assert_eq!(of(book(&apart)), Verdict::Holds);
        assert_eq!(of(book(&[(Side::Buy, 5, 1010)])), Verdict::Holds);
        assert_broken(of(book(&[(Side::Buy, 5, 1000), (Side::Sell, 5, 1000)])));
        let crossed = [(Side::Buy, 5, 1010), (Side::Sell, 5, 1000)];
        assert_broken(of(book(&crossed)));
        assert_eq!(
            ask(other, &holding(book(&crossed)), owner),
            Verdict::Holds,
            "the other venue's rule says nothing of this book"
        );

        // The bid is taken whole and not settled: it is no longer a bid, and the totals and the pending chunks
        // the book keeps are those of a walk.
        let mut taken = book(&crossed);
        taken.take(1010, 5, 0).unwrap();
        let s = holding(taken);
        assert_eq!(ask(rule, &s, owner), Verdict::Holds);
        assert_eq!(ask(mirror, &s, owner), Verdict::Holds);
    }
}

#[test]
fn open_interest_is_the_sum_of_the_positions_sizes() {
    let mut s = state();
    s.set_position(M, USER, base_position());
    let mut short = base_position();
    short.size = -2 * W;
    s.set_position(M, 9, short);
    let mut of = |open_interest: i128| {
        let config = Market {
            open_interest: open_interest.unsigned_abs(),
            ..market()
        };
        s.set_market(M, config);
        ask(OPEN_INTEREST, &s, Owner::Market(M))
    };
    assert_eq!(of(4 * W), Verdict::Holds);
    assert_broken(of(2 * W));
}

/// USDC balances of the accounts, and `held` of it at the manager, in its 6 decimals.
fn pool(balances: &[(u32, I256)], held: u64) -> State {
    let mut s = state();
    for &(user, balance) in balances {
        s.set_balance(USDC, user, balance);
    }
    assert!(s.set_manager_balance(USDC, U256::from(held)));
    s
}

#[test]
fn the_manager_covers_the_collateral() {
    let of = |s: State| ask(COVERS, &s, Owner::Pool(USDC));
    // 100 can be withdrawn; what the other account owes is not netted against it.
    let owed = [(USER, i(100 * W)), (9, i(-30 * W))];
    assert_eq!(of(pool(&owed, 100_000_000)), Verdict::Holds);
    assert_broken(of(pool(&owed, 99_999_999)));

    // A token no market quotes in: its positive balances.
    let other = |held: i128| {
        let mut s = state();
        s.set_token_decimals(BASE, 6);
        s.set_balance(BASE, USER, i(5 * W));
        s.set_balance(BASE, 9, i(-3 * W));
        assert!(s.set_manager_balance(BASE, u(held)));
        ask(COVERS, &s, Owner::Pool(BASE))
    };
    assert_eq!(other(5_000_000), Verdict::Holds);
    assert_broken(other(4_999_999));
    let unfollowed = ask(COVERS, &state(), Owner::Pool(BASE));
    assert_eq!(unfollowed, Verdict::Unknown);
}

#[test]
fn unrealized_profit_and_isolated_margin_are_not_withdrawable() {
    let of = |held: u64| {
        // 100 of collateral: a Cross long with 50 of unrealized profit, and an Isolated one in another market
        // with 20 as its margin.
        let mut s = pool(&[(USER, i(100 * W))], held);
        s.set_position(M, USER, base_position());
        add_market(&mut s, 2);
        let mut isolated = base_position();
        isolated.margin_mode = MarginMode::Isolated;
        isolated.isolated_balance = 20 * W as u128;
        s.set_position(2, USER, isolated);
        ask(COVERS, &s, Owner::Pool(USDC))
    };
    assert_eq!(of(80_000_000), Verdict::Holds);
    assert_broken(of(79_999_999));
}

/// A fill of 1 at `price` in `user`'s position, its realized profit credited as the reducer credits it.
fn fill(s: &mut State, user: u32, side: Side, price: i128) {
    let mut position = s.position(M, user);
    let (size, quote) = (u(W), u(price * W));
    let outcome = position
        .apply_fill(0, size, quote, I256::ZERO, side, 20, false)
        .unwrap();
    s.set_position(M, user, position);
    let balance = s.balance(USDC, user) + outcome.pnl;
    s.set_balance(USDC, user, balance);
}

#[test]
fn a_profit_credited_before_the_loser_closes_does_not_break_the_pool_rule() {
    let (a, b, c) = (1, 2, 3);
    let deposits = [a, b, c].map(|user| (user, i(100 * W)));
    let mut s = pool(&deposits, 300_000_000);
    // A buys from B at 100 and sells to C at 110.
    fill(&mut s, a, Side::Buy, 100);
    fill(&mut s, b, Side::Sell, 100);
    fill(&mut s, a, Side::Sell, 110);
    fill(&mut s, c, Side::Buy, 110);
    // The stored balances are now more than was deposited: B's loss is still in its open position.
    assert_eq!(s.balance(USDC, a), i(110 * W));
    assert_eq!(ask(COVERS, &s, Owner::Pool(USDC)), Verdict::Holds);
}

#[test]
fn a_sum_that_overflows_is_unknown() {
    // The account's collateral over two tokens does not fit, so what it can withdraw is not known.
    let mut s = pool(&[(USER, I256::MAX)], 0);
    s.set_balance(BASE, USER, I256::MAX);
    assert_eq!(ask(COVERS, &s, Owner::Pool(USDC)), Verdict::Unknown);
    // What the others can withdraw is already more than the manager holds: that is enough.
    s.set_balance(USDC, 9, i(W));
    assert_broken(ask(COVERS, &s, Owner::Pool(USDC)));
}

#[test]
fn a_state_without_spot_has_no_spot_owner_and_breaks_no_spot_rule() {
    let s = state();
    assert_eq!(owners(&s, Level::Book), [Owner::Book(Venue::Perps, M)]);
    assert_eq!(
        ask(SPOT_NOT_NEGATIVE, &s, Owner::Account(USER)),
        Verdict::Holds
    );
    for rule in ["book.spot.bid_below_ask", "book.spot.totals_match_scratch"] {
        assert_eq!(ask(rule, &s, Owner::Book(Venue::Perps, M)), Verdict::Holds);
    }
    assert!(check_all(&s).broken.is_empty());
}

#[test]
fn a_market_without_a_book_has_no_book_owner() {
    let mut s = with_spot(book(&[]), 100 * W);
    s.set_market(3, market());
    // A settlement of an order the spot book does not hold: the reducer drops the book.
    let settles = Event::Risex(Ev::OnSettleMakerChunk_0(E::OnSettleMakerChunk_0 {
        marketId: SPOT_M,
        makerOrderId: Uint::from(RestingOrderId::new(Side::Buy, USER, 0).0),
        tickLevel: Uint::from(1000u32),
        claimSize: u128::from(STEP_SIZE),
        makerFee: I256::ZERO,
        makerFullyClaimed: true,
    }));
    let spot_manager = s.contracts().spot_manager;
    assert!(s.apply(&spot_manager, &settles).is_err());

    assert_eq!(owners(&s, Level::Book), [Owner::Book(Venue::Perps, M)]);
    // What the account's orders there lock is no longer known.
    assert_eq!(
        ask(SPOT_NOT_NEGATIVE, &s, Owner::Account(USER)),
        Verdict::Unknown
    );
}

/// Every `Mirror` rule holds for every owner in `state`.
fn assert_mirrors_hold(state: &State) {
    for rule in RULES.iter().filter(|rule| rule.kind == Kind::Mirror) {
        for owner in owners(state, rule.level) {
            let verdict = (rule.check)(state, owner);
            assert_eq!(verdict, Verdict::Holds, "{} {owner:?}", rule.id);
        }
    }
}

#[test]
fn the_first_table_holds_on_the_replay_fixture() {
    let state = risex_testkit::replay_state();
    assert!(
        state
            .books()
            .any(|(_, book)| book.orders().next().is_some())
    );
    assert!(check_all(&state).broken.is_empty());
    assert_mirrors_hold(&state);
}

#[test]
fn the_mirror_rows_hold_on_a_state_that_kept_its_derived_values() {
    let (mut state, blocks) = risex_testkit::replay_fixture(100);
    // Asking builds the derived values; the blocks then keep them by their own changes.
    assert_mirrors_hold(&state);
    for block in &blocks {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
        }
    }
    assert_mirrors_hold(&state);
    // Kept, not built anew: no book's totals were built a second time.
    let builds = || state.books().map(|(_, book)| book.totals_builds());
    assert!(builds().any(|n| n == 1) && builds().all(|n| n <= 1));
}
