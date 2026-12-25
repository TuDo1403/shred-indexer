//! A one-market state and event builders shared by the reducer tests.
#![allow(
    clippy::unwrap_used,
    missing_docs,
    dead_code,
    unreachable_pub,
    clippy::missing_const_for_fn
)]

use alloy::primitives::{Address, B256, I256, U256, Uint, address, aliases::I192};
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev, ValueUpdate};
use risex_state::{
    book::{Book, Chunk, Level, Order},
    ids::{RestingOrderId, Side},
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
pub const ORACLE: Address = address!("00000000000000000000000000000000000000a7");
pub const KEEPER: Address = address!("00000000000000000000000000000000000000a9");
pub const STORK: Address = address!("00000000000000000000000000000000000000a8");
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
        collateral_limit_keeper: KEEPER,
        fee_manager: FM,
        funding: FUNDING,
        account_registry: REGISTRY,
        oracle: ORACLE,
        stork: STORK,
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    s.set_market(
        M,
        Market {
            step_size: 1_000_000_000_000_000,
            step_price: 10_000_000_000_000,
            max_leverage: 20,
            maintenance_margin_factor: U256::ZERO,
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

// Order-book events. All carry `protocol`, so a test can send a foreign one.

/// The wide id of a resting order in slot 0.
pub fn resting_wide(owner: u32, side: Side) -> u64 {
    (((u64::from(owner) << 1) | side as u64) << 1) | 1
}
pub fn ephemeral_wide(owner: u32, side: Side) -> u64 {
    (u64::from(owner) << 2) | ((side as u64) << 1)
}
/// A `PlaceOrder` with its size, tick and `(maker, taker, builder)` rates.
pub fn place_order(
    protocol: Address,
    wide_id: u64,
    size_steps: u32,
    tick: u32,
    fees: (i16, i16, u16),
    reduce_only: bool,
) -> Event {
    let mut e = E::PlaceOrder {
        protocol,
        marketId: M,
        orderId: Uint::from(wide_id),
        ..Default::default()
    };
    e.orderParams.sizeSteps = size_steps;
    e.orderParams.priceTicks = Uint::from(tick);
    e.orderParams.reduceOnly = reduce_only;
    (e.fee.makerFeeBps, e.fee.takerFeeBps, e.fee.builderFeeBps) = fees;
    Event::Risex(Ev::PlaceOrder(e))
}
/// A resting `PlaceOrder` of the perps protocol with no fees.
pub fn place_resting(owner: u32, side: Side, size_steps: u32, tick: u32) -> Event {
    place_order(
        PM,
        resting_wide(owner, side),
        size_steps,
        tick,
        (0, 0, 0),
        false,
    )
}
pub fn cancel(protocol: Address, wide_id: u64) -> Event {
    Event::Risex(Ev::CancelOrder(E::CancelOrder {
        protocol,
        marketId: M,
        orderId: Uint::from(wide_id),
    }))
}
pub fn reduce_only(
    protocol: Address,
    owner: u32,
    side: Side,
    old_open: u32,
    new_open: u32,
) -> Event {
    Event::Risex(Ev::ReduceOnlyOrderAdjusted(E::ReduceOnlyOrderAdjusted {
        protocol,
        marketId: M,
        orderId: resting(owner, side),
        oldOpenSteps: old_open,
        newOpenSteps: new_open,
    }))
}
pub fn progressed(protocol: Address, finalized: u32, completed: u32) -> Event {
    Event::Risex(Ev::SettlementProgressed(E::SettlementProgressed {
        protocol,
        marketId: M,
        finalizedOrders: finalized,
        completedSegments: completed,
        ..Default::default()
    }))
}
/// [`chunk`] with its `makerFullyClaimed` flag.
pub fn chunk_claimed(
    owner: u32,
    side: Side,
    tick: u32,
    size: i128,
    fee: i128,
    funding: i128,
    fully: bool,
) -> Event {
    let Event::Risex(Ev::OnSettleMakerChunk_1(mut e)) =
        chunk(owner, side, tick, size, fee, funding)
    else {
        unreachable!()
    };
    e.makerFullyClaimed = fully;
    Event::Risex(Ev::OnSettleMakerChunk_1(e))
}

// Order-book fixtures: one level at tick 100 with Sell orders A, B, C of users 1, 2, 3 (slot 0), queued
// 5, 3, 4, and a tombstone between A and B.

pub const TICK: u32 = 100;
pub const A: RestingOrderId = sell_id(1);
pub const B: RestingOrderId = sell_id(2);
pub const C: RestingOrderId = sell_id(3);

pub const fn sell_id(user: u64) -> RestingOrderId {
    RestingOrderId((user << 1) | 1)
}
pub const fn buy_id(user: u64) -> RestingOrderId {
    RestingOrderId(user << 1)
}
pub fn order(queued: u32, seq_id: u16) -> Order {
    Order {
        size_steps: queued,
        filled_steps: 0,
        claimed: 0,
        fee_ppm: 0,
        tick: TICK,
        seq_id,
        reduce_only: false,
    }
}
pub fn abc_orders() -> Vec<(RestingOrderId, Order)> {
    vec![(A, order(5, 1)), (B, order(3, 3)), (C, order(4, 4))]
}
pub fn abc_level(claimable: u64, settled: u64) -> Level {
    Level {
        entries: vec![A.0, 0, B.0, C.0],
        claimable,
        settled,
        ..Level::default()
    }
}
pub fn book_of(level: Level, orders: &[(RestingOrderId, Order)]) -> Book {
    let mut book = Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0);
    book.seed_level(TICK, level, orders).unwrap();
    book
}
/// The three-order level with nothing taken.
pub fn abc() -> Book {
    book_of(abc_level(0, 0), &abc_orders())
}

// Oracle events.

pub const INDEX_FEED: B256 = B256::repeat_byte(1);
pub const MARK_FEED: B256 = B256::repeat_byte(2);
pub const NS: u64 = 1_000_000_000;

pub fn value_update(id: B256, timestamp_ns: u64, value: i128) -> Event {
    Event::Stork(ValueUpdate {
        id,
        timestampNs: timestamp_ns,
        quantizedValue: I192::try_from(value).unwrap(),
    })
}
pub fn feeds_configured(market: u16, mark: B256, index: B256) -> Event {
    Event::Risex(Ev::PerpsFeedsConfigured(E::PerpsFeedsConfigured {
        marketId: market,
        markPriceId: mark,
        indexPriceId: index,
    }))
}
pub fn impact(market: u16, bid: U256, ask: U256) -> Event {
    Event::Risex(Ev::PerpsImpactPricesUpdated(E::PerpsImpactPricesUpdated {
        marketId: market,
        impactBidPrice: bid,
        impactAskPrice: ask,
    }))
}
pub fn premium_ema(market: u16, ema: i128) -> Event {
    Event::Risex(Ev::PerpsPremiumEmaUpdated(E::PerpsPremiumEmaUpdated {
        marketId: market,
        premiumEma: i(ema),
    }))
}
pub fn oracle_data(market: u16, mark: U256, index: U256) -> Event {
    Event::Risex(Ev::OracleData(E::OracleData {
        marketId: market,
        markPrice: mark,
        indexPrice: index,
    }))
}
pub fn fallback(id: B256, price: U256, timestamp_ns: u64) -> Event {
    Event::Risex(Ev::FallbackPriceUpdated(E::FallbackPriceUpdated {
        priceId: id,
        price: price.to(),
        timestampNs: timestamp_ns,
    }))
}
pub fn halt(id: B256, halted: bool) -> Event {
    Event::Risex(Ev::FeedHaltUpdated(E::FeedHaltUpdated {
        priceId: id,
        halted,
    }))
}
pub fn fallback_only(id: B256, on: bool) -> Event {
    Event::Risex(Ev::FeedFallbackOnlyUpdated(E::FeedFallbackOnlyUpdated {
        priceId: id,
        fallbackOnly: on,
    }))
}
pub fn feed_configured(id: B256, max_age_secs: u16) -> Event {
    let mut e = E::FeedConfigured {
        priceId: id,
        ..Default::default()
    };
    e.config.maxAgeSeconds = max_age_secs;
    Event::Risex(Ev::FeedConfigured(e))
}

/// `SetMarketLock` from the perps manager: `false` delists the market, `true` relists it (v0.1.31).
pub fn set_market_lock(market: u16, unlocked: bool) -> Event {
    Event::Risex(Ev::SetMarketLock(E::SetMarketLock {
        marketId: market,
        unlocked,
    }))
}

/// `DelistedPositionSettled` from the perps manager (v0.1.31): `user`'s position of `size` closed at the
/// settlement price, `pnl` credited.
pub fn delisted_settled(market: u16, user: u32, size: i128, pnl: i128) -> Event {
    Event::Risex(Ev::DelistedPositionSettled(E::DelistedPositionSettled {
        marketId: market,
        userId: user,
        size: i(size),
        realizedPnl: i(pnl),
    }))
}

/// Declares the test market's oracle words and its two feeds' policy as read from storage, all zero.
pub fn seed_oracle(s: &mut State) {
    s.oracle_mut().market_mut(M);
    s.oracle_mut().feed_mut(INDEX_FEED);
    s.oracle_mut().feed_mut(MARK_FEED);
}

/// A snapshot of `state` as the store writes it, and its decoding; the pairs the snapshot tests share.
pub fn encode(
    chain_id: u64,
    block: u64,
    hash: B256,
    timestamp: u64,
    state: &State,
) -> Result<(rise_store::Header, Vec<u8>), rise_store::StoreError> {
    rise_store::encode(
        &risex_state::reducer_version(),
        chain_id,
        block,
        hash,
        timestamp,
        state,
    )
}

pub fn decode(bytes: &[u8]) -> Result<(rise_store::Header, State), rise_store::StoreError> {
    rise_store::decode(bytes, &risex_state::reducer_version())
}

/// The state as the snapshot file encodes it, for comparing two states byte for byte.
pub fn encoded(state: &State) -> Vec<u8> {
    rise_store::encode(
        &risex_state::reducer_version(),
        4153,
        1,
        B256::ZERO,
        1,
        state,
    )
    .unwrap()
    .1
}

/// `n` tenths, WAD.
pub fn tenths(n: u64) -> U256 {
    U256::from(n) * U256::from(10u64.pow(17))
}

/// A settled chunk of `steps` steps at [`TICK`] for the resting order `maker`.
pub const fn resting_chunk(
    maker: RestingOrderId,
    steps: u32,
    funding: i128,
    fully_claimed: bool,
) -> Chunk {
    Chunk {
        maker,
        tick: TICK,
        steps,
        funding,
        fee_ppm: 0,
        fully_claimed,
    }
}
