//! A one-market state and event builders shared by the reducer tests.
#![allow(
    clippy::unwrap_used,
    missing_docs,
    dead_code,
    unreachable_pub,
    clippy::missing_const_for_fn
)]

use alloy::primitives::{Address, I256, U256, Uint, address};
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_state::{
    ids::Side,
    position::Position,
    state::{Contracts, Funding, Market, State},
};

pub const W: i128 = 1_000_000_000_000_000_000;
pub const PM: Address = address!("00000000000000000000000000000000000000a1");
pub const OM: Address = address!("00000000000000000000000000000000000000a2");
pub const CM: Address = address!("00000000000000000000000000000000000000a3");
pub const FM: Address = address!("00000000000000000000000000000000000000a4");
pub const FUNDING: Address = address!("00000000000000000000000000000000000000a5");
pub const REGISTRY: Address = address!("00000000000000000000000000000000000000a6");
pub const STRANGER: Address = address!("00000000000000000000000000000000000000ff");
pub const USDC: Address = address!("00000000000000000000000000000000000000c0");
pub const ALICE: Address = address!("0000000000000000000000000000000000000007");
pub const BOB: Address = address!("0000000000000000000000000000000000000009");
/// The test market's id.
pub const M: u16 = 1;

/// Market 1 (`step_price = 1e13`, max leverage 20, quote USDC with 6 decimals), users 7 (ALICE) and 9 (BOB).
pub fn state() -> State {
    let mut s = State::new(Contracts {
        perps_manager: PM,
        orders_manager: OM,
        collateral_manager: CM,
        fee_manager: FM,
        funding: FUNDING,
        account_registry: REGISTRY,
    });
    s.set_market(
        M,
        Market {
            step_size: 1_000_000_000_000_000,
            step_price: 10_000_000_000_000,
            max_leverage: 20,
            quote_token: USDC,
            open_interest: 0,
            funding: Funding::default(),
        },
    );
    s.register(ALICE, 7);
    s.register(BOB, 9);
    s.set_token_decimals(USDC, 6);
    s
}

/// Seeds a position and the open interest it stands for.
pub fn seed(s: &mut State, user: u32, p: Position) {
    let mut m = s.market(M).unwrap().clone();
    m.open_interest += p.size.unsigned_abs();
    s.set_market(M, m);
    s.set_position(M, user, p);
}

pub fn i(x: i128) -> I256 {
    I256::try_from(x).unwrap()
}
pub fn u(x: i128) -> U256 {
    U256::from(x)
}

fn ephemeral(owner: u32, side: Side) -> Uint<56, 1> {
    Uint::from((u64::from(owner) << 2) | ((side as u64) << 1))
}
fn resting(owner: u32, side: Side) -> Uint<40, 1> {
    Uint::from((u64::from(owner) << 1) | side as u64)
}

pub fn take(
    owner: u32,
    side: Side,
    tick: u32,
    size: i128,
    fee: i128,
    liq_fee: i128,
    funding: i128,
) -> Event {
    Event::Risex(Ev::OnTakeLevel_1(E::OnTakeLevel_1 {
        marketId: M,
        takerOrderId: ephemeral(owner, side),
        tickLevel: Uint::from(tick),
        matchedSize: size as u128,
        takerFee: i(fee),
        liquidationFee: i(liq_fee),
        accumulatedFundingPayment: funding,
    }))
}
pub fn take_in(market: u16, owner: u32, side: Side) -> Event {
    let Event::Risex(Ev::OnTakeLevel_1(mut e)) = take(owner, side, 100_000, W, 0, 0, 0) else {
        unreachable!()
    };
    e.marketId = market;
    Event::Risex(Ev::OnTakeLevel_1(e))
}
pub fn place(protocol: Address, owner: u32, side: Side) -> Event {
    Event::Risex(Ev::PlaceOrder(E::PlaceOrder {
        protocol,
        marketId: M,
        orderId: ephemeral(owner, side),
        ..Default::default()
    }))
}
pub fn liquidate(owner: u32, side: Side) -> Event {
    Event::Risex(Ev::Liquidate(E::Liquidate {
        account: ALICE,
        liquidator: BOB,
        marketId: M,
        orderId: ephemeral(owner, side),
    }))
}
pub fn chunk(owner: u32, side: Side, tick: u32, size: i128, fee: i128, funding: i128) -> Event {
    Event::Risex(Ev::OnSettleMakerChunk_1(E::OnSettleMakerChunk_1 {
        marketId: M,
        makerOrderId: resting(owner, side),
        tickLevel: Uint::from(tick),
        claimSize: size as u128,
        makerFee: i(fee),
        accumulatedFundingPayment: funding,
        makerFullyClaimed: true,
    }))
}
pub fn otc(
    maker: Address,
    taker: Address,
    maker_side: Side,
    size: i128,
    price: i128,
    funding: i128,
) -> Event {
    Event::Risex(Ev::MatchOtcOrder(E::MatchOtcOrder {
        marketId: M,
        maker,
        taker,
        makerSide: maker_side as u8,
        size: u(size),
        price: u(price),
        accumulatedFundingPayment: funding,
        ..Default::default()
    }))
}
