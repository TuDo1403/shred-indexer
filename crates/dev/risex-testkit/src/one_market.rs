//! A one-market state with a book, a mark of 100 and complete gaps, shared by the view tests and the risk tests.
#![allow(
    missing_docs,
    clippy::too_many_arguments,
    clippy::missing_const_for_fn,
    reason = "fixtures of tests: short names, unchecked"
)]

use alloy::primitives::{Address, B256, I256, U256, address};
use risex_state::{
    book::Book,
    gaps::Gaps,
    ids::{RestingOrderId, Side},
    position::{MarginMode, Position},
    state::{Contracts, Funding, Market, State},
};

pub const W: i128 = 1_000_000_000_000_000_000;
pub const USDC: Address = address!("00000000000000000000000000000000000000c0");
pub const M: u16 = 1;
pub const USER: u32 = 7;
pub const INDEX_FEED: B256 = B256::repeat_byte(1);
pub const MARK_FEED: B256 = B256::repeat_byte(2);
/// The block time of the state, seconds; the feeds were written at it.
pub const NOW: u64 = 1_000_000;
pub const STEP_SIZE: u64 = 1_000_000_000_000_000;
pub const STEP_PRICE: u64 = 100_000_000_000_000_000;

pub fn i(x: i128) -> I256 {
    I256::try_from(x).unwrap()
}
pub fn u(x: i128) -> U256 {
    U256::from(x)
}

pub fn market() -> Market {
    Market {
        step_size: STEP_SIZE,
        step_price: STEP_PRICE,
        max_leverage: 20,
        maintenance_margin_factor: u(75 * W),
        quote_token: USDC,
        open_interest: 0,
        funding: Funding::default(),
    }
}

/// Adds `market` with an empty book, a mark of 100 at [`NOW`] and complete gaps. Tick 1000 is the mark.
pub fn add_market(s: &mut State, market_id: u16) {
    s.set_market(market_id, market());
    s.set_book(market_id, Book::new(STEP_SIZE, STEP_PRICE, 0));
    s.set_gaps_complete(market_id);
    let oracle = s.oracle_mut();
    let m = oracle.market_mut(market_id);
    m.index_feed = Some(INDEX_FEED);
    m.mark_feed = Some(MARK_FEED);
    for id in [INDEX_FEED, MARK_FEED] {
        let feed = oracle.feed_mut(id);
        feed.stork_value = i(100 * W);
        feed.stork_timestamp_ns = NOW * 1_000_000_000;
    }
}

/// Market 1 as [`add_market`] makes it, at block time [`NOW`], USDC the one collateral token.
pub fn state() -> State {
    let mut s = State::new(Contracts {
        perps_manager: Address::ZERO,
        orders_manager: Address::ZERO,
        collateral_manager: Address::ZERO,
        collateral_limit_keeper: Address::ZERO,
        fee_manager: Address::ZERO,
        funding: Address::ZERO,
        account_registry: Address::ZERO,
        oracle: Address::ZERO,
        stork: Address::ZERO,
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    add_market(&mut s, M);
    s.set_token_decimals(USDC, 6);
    s.begin_block(NOW);
    s
}

/// Rests an order of `user` in `market`.
pub fn rest_in(
    s: &mut State,
    market: u16,
    user: u32,
    side: Side,
    slot: u8,
    steps: u32,
    tick: u32,
    reduce_only: bool,
) {
    let mut book = s.take_book(market).unwrap();
    book.rest(
        RestingOrderId::new(side, user, slot),
        steps,
        0,
        tick,
        0,
        reduce_only,
    )
    .unwrap();
    s.set_book(market, book);
}

pub fn rest(s: &mut State, user: u32, side: Side, steps: u32, tick: u32) {
    rest_in(s, M, user, side, 0, steps, tick, false);
}

/// A taker visit of `tick` in market 1.
pub fn take(s: &mut State, tick: u32, steps: u32) {
    let mut book = s.take_book(M).unwrap();
    book.take(tick, steps, 0).unwrap();
    s.set_book(M, book);
}

/// A base position without its funding: Cross, long 2 at an entry of 75, leverage 10.
pub fn base_position() -> Position {
    Position {
        size: 2 * W,
        quote: -150 * W,
        last_funding: 0,
        leverage: 10,
        margin_mode: MarginMode::Cross,
        isolated_balance: 0,
    }
}

/// [`USER`] with the base position, a buy of 1 at 99 and a sell of 5 at 101 resting, gaps `(1, 0)` and
/// `collateral` stored.
pub fn base(collateral: i128) -> State {
    let mut s = state();
    s.set_position(M, USER, base_position());
    rest(&mut s, USER, Side::Buy, 1000, 990);
    rest(&mut s, USER, Side::Sell, 5000, 1010);
    s.seed_gaps(
        M,
        USER,
        Gaps {
            bid: W as u128,
            ask: 0,
        },
    );
    s.set_balance(USDC, USER, i(collateral));
    s
}
