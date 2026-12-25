//! The settled events that are not fills: collateral, margin settings, funding, fee tiers, registry, markets.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use alloy::primitives::{Address, U256};
use common::*;
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev};
use risex_state::{
    math::MathError,
    position::{MarginMode, Position},
    reduce::{Applied, ReduceError},
    state::{CustomFee, FeeTier, Funding},
};

fn deposit(receiver: Address, token: Address, amount: u64) -> Event {
    Event::Risex(Ev::DepositedCollateral(E::DepositedCollateral {
        payer: STRANGER,
        receiver,
        token,
        amount: U256::from(amount),
    }))
}
fn withdraw(sender: Address, to: Address, amount: u64) -> Event {
    Event::Risex(Ev::WithdrawnCollateral(E::WithdrawnCollateral {
        sender,
        to,
        token: USDC,
        amount: U256::from(amount),
    }))
}
fn leverage(new: U256) -> Event {
    Event::Risex(Ev::UpdateLeverage(E::UpdateLeverage {
        account: ALICE,
        marketId: M,
        oldLeverage: U256::ZERO,
        newLeverage: new,
    }))
}
fn margin_mode(new: u8) -> Event {
    Event::Risex(Ev::UpdateMarginMode(E::UpdateMarginMode {
        account: ALICE,
        marketId: M,
        oldMarginMode: 0,
        newMarginMode: new,
    }))
}
#[test]
fn a_margin_mode_that_is_neither_cross_nor_isolated_is_its_own_error() {
    let mut s = state();
    assert_eq!(
        s.apply(&PM, &margin_mode(2)),
        Err(ReduceError::UnknownMarginMode(2))
    );
}

fn settle_funding(rate: i128, accumulated: i128, end: u64) -> Event {
    Event::Risex(Ev::SettleFundingRate(E::SettleFundingRate {
        marketId: M,
        fundingRate: i(rate),
        newAccumulated: i(accumulated),
        endTimestamp: U256::from(end),
        ..Default::default()
    }))
}
fn registered(account: Address, user: u32) -> Event {
    Event::Risex(Ev::AccountRegistered(E::AccountRegistered {
        account,
        userId: user,
    }))
}
fn tier(maker: i16, taker: i16) -> FeeTier {
    FeeTier {
        maker: CustomFee {
            fee_ppm: maker,
            is_set: true,
        },
        taker: CustomFee {
            fee_ppm: taker,
            is_set: false,
        },
    }
}
/// Fills the event's `newFeeTier` with [`tier`]`(maker, taker)`.
macro_rules! with_tier {
    ($variant:ident, $e:expr, $maker:expr, $taker:expr) => {{
        let mut e = $e;
        e.newFeeTier.maker.feeBps = $maker;
        e.newFeeTier.maker.isSet = true;
        e.newFeeTier.taker.feeBps = $taker;
        Event::Risex(Ev::$variant(e))
    }};
}
fn market_config(max_leverage: u8, quote: Address) -> Event {
    let mut e = E::UpdateMarketConfig_0 {
        marketId: M,
        ..Default::default()
    };
    e.newConfig.maxLeverage = max_leverage;
    e.newConfig.quote = quote;
    e.newConfig.maintenanceMarginFactor = alloy::primitives::Uint::from(75);
    e.newConfig.stepSize = 5;
    e.newConfig.stepPrice = 6;
    Event::Risex(Ev::UpdateMarketConfig_0(e))
}

#[test]
fn deposited_collateral_credits_the_receiver_in_wad() {
    let mut s = state();
    assert_eq!(
        s.apply(&CM, &deposit(ALICE, USDC, 1_500_000)).unwrap(),
        Applied::Changed
    );
    assert_eq!(s.balance(USDC, 7), i(3 * W / 2));
}
#[test]
fn a_token_is_listed_once_a_balance_is_written_in_it() {
    let mut s = state();
    assert_eq!(s.balance_tokens().count(), 0);
    s.apply(&CM, &deposit(ALICE, USDC, 1)).unwrap();
    s.apply(&CM, &deposit(BOB, USDC, 1)).unwrap();
    assert_eq!(s.balance_tokens().collect::<Vec<_>>(), [USDC]);
}
#[test]
fn deposited_collateral_needs_a_registered_receiver_and_known_decimals() {
    let mut s = state();
    assert_eq!(
        s.apply(&CM, &deposit(STRANGER, USDC, 1)),
        Err(ReduceError::UnknownAccount(STRANGER))
    );
    assert_eq!(
        s.apply(&CM, &deposit(ALICE, STRANGER, 1)),
        Err(ReduceError::UnknownTokenDecimals(STRANGER))
    );
}
#[test]
fn withdrawn_collateral_debits_the_sender_not_the_destination() {
    let mut s = state();
    s.apply(&CM, &withdraw(ALICE, BOB, 2_000_000)).unwrap();
    assert_eq!(s.balance(USDC, 7), i(-2 * W)); // the ledger is signed
    assert_eq!(s.balance(USDC, 9), i(0));
}
#[test]
fn collected_liquidation_fees_credits_a_receiver() {
    let mut s = state();
    let fee = |receiver| {
        Event::Risex(Ev::CollectedLiquidationFees(E::CollectedLiquidationFees {
            protocol: PM,
            token: USDC,
            receiver,
            amount: u(5 * W),
        }))
    };
    assert_eq!(s.apply(&FM, &fee(BOB)).unwrap(), Applied::Changed);
    assert_eq!(s.balance(USDC, 9), i(5 * W)); // already WAD: not rescaled by the token's decimals
    // No receiver: the amount went to the protocol fee pool.
    let before = s.clone();
    s.apply(&FM, &fee(Address::ZERO)).unwrap();
    assert_eq!(s, before);
}
#[test]
fn update_leverage_stores_the_whole_number() {
    let mut s = state();
    s.apply(&PM, &leverage(u(10 * W))).unwrap();
    assert_eq!(
        s.position(M, 7),
        Position {
            leverage: 10,
            ..Position::default()
        }
    );
    // A fraction of a whole leverage, and a whole one that does not fit the byte: not arithmetic.
    assert_eq!(
        s.apply(&PM, &leverage(u(10 * W + 1))),
        Err(ReduceError::LeverageNotAByte(u(10 * W + 1)))
    );
    assert_eq!(
        s.apply(&PM, &leverage(u(256 * W))),
        Err(ReduceError::LeverageNotAByte(u(256 * W)))
    );
    assert_eq!(s.position(M, 7).leverage, 10);
}
#[test]
fn update_margin_mode_leaves_the_isolated_balance() {
    let mut s = state();
    s.set_position(
        M,
        7,
        Position {
            isolated_balance: 4,
            ..Position::default()
        },
    );
    s.apply(&PM, &margin_mode(1)).unwrap();
    assert_eq!(
        s.position(M, 7),
        Position {
            margin_mode: MarginMode::Isolated,
            isolated_balance: 4,
            ..Position::default()
        }
    );
    s.apply(&PM, &margin_mode(0)).unwrap();
    assert_eq!(s.position(M, 7).margin_mode, MarginMode::Cross);
}
#[test]
fn update_isolated_position_margin_balance_sets_it_without_moving_collateral() {
    let mut s = state();
    let e = |new: U256| {
        Event::Risex(Ev::UpdateIsolatedPositionMarginBalance(
            E::UpdateIsolatedPositionMarginBalance {
                account: ALICE,
                marketId: M,
                oldBalance: U256::ZERO,
                newBalance: new,
            },
        ))
    };
    s.apply(&PM, &e(u(9 * W))).unwrap();
    assert_eq!(s.position(M, 7).isolated_balance, (9 * W) as u128);
    assert_eq!(s.balance(USDC, 7), i(0));
    assert_eq!(
        s.apply(&PM, &e(U256::from(1) << 112)),
        Err(ReduceError::Math(MathError::Overflow))
    );
}
#[test]
fn settle_funding_rate_replaces_the_funding_state() {
    let mut s = state();
    s.apply(&FUNDING, &settle_funding(-3, 42, 1_700_000_000))
        .unwrap();
    assert_eq!(
        s.market(M).unwrap().funding,
        Funding {
            accumulated: 42,
            current_rate: -3,
            last_updated_at: 1_700_000_000
        }
    );
}
#[test]
fn set_dividend_yield_lowers_accumulated_funding() {
    let mut s = state();
    s.apply(&FUNDING, &settle_funding(0, 10, 1)).unwrap();
    let e = |y: U256| {
        Event::Risex(Ev::SetDividendYield(E::SetDividendYield {
            marketId: M,
            dividendYield: y,
        }))
    };
    s.apply(&FUNDING, &e(U256::from(25))).unwrap();
    assert_eq!(
        s.market(M).unwrap().funding,
        Funding {
            accumulated: -15,
            current_rate: 0,
            last_updated_at: 1
        }
    );
    assert_eq!(
        s.apply(&FUNDING, &e(U256::MAX)),
        Err(ReduceError::Math(MathError::Overflow))
    );
}
#[test]
fn account_registered_adds_the_mapping_and_rejects_conflicts() {
    let mut s = state();
    assert_eq!(
        s.apply(&REGISTRY, &registered(STRANGER, 11)).unwrap(),
        Applied::Changed
    );
    assert_eq!(s.user_id(&STRANGER), Some(11));
    // The same pair again is the same fact; a second address for the id, or a second id for the address, is not.
    s.apply(&REGISTRY, &registered(STRANGER, 11)).unwrap();
    assert_eq!(
        s.apply(&REGISTRY, &registered(USDC, 11)),
        Err(ReduceError::RegistryConflict {
            account: USDC,
            user: 11
        })
    );
    assert_eq!(
        s.apply(&REGISTRY, &registered(STRANGER, 12)),
        Err(ReduceError::RegistryConflict {
            account: STRANGER,
            user: 12
        })
    );
}
#[test]
fn update_fee_tier_is_stored_by_user() {
    let mut s = state();
    let e = E::UpdateFeeTier {
        protocol: PM,
        account: ALICE,
        ..Default::default()
    };
    s.apply(&FM, &with_tier!(UpdateFeeTier, e, -5, 7)).unwrap();
    assert_eq!(s.fee_tier(7), tier(-5, 7));
    assert_eq!(s.fee_tier(9), FeeTier::default());
}
#[test]
fn update_market_fee_tier_is_stored_by_market() {
    let mut s = state();
    let e = E::UpdateMarketFeeTier {
        protocol: PM,
        marketId: M,
        ..Default::default()
    };
    s.apply(&FM, &with_tier!(UpdateMarketFeeTier, e, 1, 2))
        .unwrap();
    assert_eq!(s.market_fee_tier(M), tier(1, 2));
}
#[test]
fn update_relayer_fee_tier_is_stored_by_address() {
    let mut s = state();
    let e = E::UpdateRelayerFeeTier {
        protocol: PM,
        relayer: STRANGER,
        ..Default::default()
    };
    s.apply(&FM, &with_tier!(UpdateRelayerFeeTier, e, 3, 4))
        .unwrap();
    assert_eq!(s.relayer_fee_tier(&STRANGER), tier(3, 4));
}
#[test]
fn update_default_fees_are_stored() {
    let mut s = state();
    let maker = E::UpdateDefaultMakerFee {
        protocol: PM,
        oldDefaultMakerFeeBps: 0,
        newDefaultMakerFeeBps: -10,
    };
    let taker = E::UpdateDefaultTakerFee {
        protocol: PM,
        oldDefaultTakerFeeBps: 0,
        newDefaultTakerFeeBps: 30,
    };
    s.apply(&FM, &Event::Risex(Ev::UpdateDefaultMakerFee(maker)))
        .unwrap();
    s.apply(&FM, &Event::Risex(Ev::UpdateDefaultTakerFee(taker)))
        .unwrap();
    assert_eq!(s.default_fees(), (-10, 30));
}

/// Contracts v0.1.33: a discount of zero turns it off, and leaves no entry.
#[test]
fn update_growth_discount_is_stored_by_market() {
    let mut s = state();
    let discount = |protocol, new| {
        Event::Risex(Ev::UpdateGrowthDiscount(E::UpdateGrowthDiscount {
            protocol,
            marketId: M,
            oldDiscountBps: 0,
            newDiscountBps: new,
        }))
    };
    let before = s.clone();
    assert_eq!(
        s.apply(&FM, &discount(STRANGER, 500_000)).unwrap(),
        Applied::Ignored
    );
    assert_eq!(s, before);
    s.apply(&FM, &discount(PM, 500_000)).unwrap();
    assert_eq!(s.growth_discount(M), 500_000);
    s.apply(&FM, &discount(PM, 0)).unwrap();
    assert_eq!(s.growth_discounts().count(), 0);
    assert_eq!(s, before);
}
#[test]
fn fee_events_of_another_protocol_are_ignored() {
    let mut s = state();
    let before = s.clone();
    let e = E::UpdateFeeTier {
        protocol: STRANGER,
        account: ALICE,
        ..Default::default()
    };
    assert_eq!(
        s.apply(&FM, &with_tier!(UpdateFeeTier, e, -5, 7)).unwrap(),
        Applied::Ignored
    );
    assert_eq!(s, before);
}
#[test]
fn update_market_config_leaves_the_steps_alone() {
    let mut s = state();
    let steps = (
        s.market(M).unwrap().step_size,
        s.market(M).unwrap().step_price,
    );
    s.apply(&PM, &market_config(50, STRANGER)).unwrap();
    let m = s.market(M).unwrap();
    assert_eq!((m.max_leverage, m.quote_token), (50, STRANGER));
    assert_eq!(m.maintenance_margin_factor, u(75));
    assert_eq!((m.step_size, m.step_price), steps);
}
/// `OpenMarket` with max leverage 40, quote USDC, margin factor 80 and the grid `(step size 5e14, step
/// price 2e13)`.
fn open_market(id: u16) -> Event {
    let mut e = E::OpenMarket_0 {
        marketId: id,
        ..Default::default()
    };
    e.perpsConfig.maxLeverage = 40;
    e.perpsConfig.quote = USDC;
    e.perpsConfig.maintenanceMarginFactor = alloy::primitives::Uint::from(80);
    e.perpsConfig.stepSize = NEW_STEP;
    e.perpsConfig.stepPrice = NEW_STEP_PRICE;
    Event::Risex(Ev::OpenMarket_0(e))
}
const NEW: u16 = 2;
const NEW_STEP: u64 = 500_000_000_000_000;
const NEW_STEP_PRICE: u64 = 20_000_000_000_000;

/// The same event in another market.
fn in_market(event: Event, market: u16) -> Event {
    let Event::Risex(mut event) = event else {
        unreachable!()
    };
    match &mut event {
        Ev::PlaceOrder(e) => e.marketId = market,
        Ev::OnTakeLevel_1(e) => e.marketId = market,
        Ev::OnSettleMakerChunk_1(e) => e.marketId = market,
        Ev::SettleFundingRate(e) => e.marketId = market,
        _ => unreachable!(),
    }
    Event::Risex(event)
}

#[test]
fn open_market_of_a_known_market_keeps_its_grid() {
    let mut s = state();
    assert_eq!(s.apply(&PM, &open_market(M)), Ok(Applied::Changed));
    let m = s.market(M).unwrap();
    assert_eq!((m.max_leverage, m.quote_token), (40, USDC));
    assert_eq!(m.maintenance_margin_factor, u(80));
    // The stored steps come from the book config, which emits nothing: the event's are not taken.
    assert_eq!(
        (m.step_size, m.step_price),
        (1_000_000_000_000_000, 10_000_000_000_000)
    );
    assert_eq!(s.book(M), None);
    assert_eq!(s.opened_markets(), Vec::<u16>::new());
}
#[test]
fn open_market_creates_a_market_with_an_empty_book() {
    let mut s = state();
    assert_eq!(s.apply(&PM, &open_market(NEW)), Ok(Applied::Changed));
    assert_eq!(
        s.market(NEW),
        Some(&risex_state::state::Market {
            step_size: NEW_STEP,
            step_price: NEW_STEP_PRICE,
            max_leverage: 40,
            maintenance_margin_factor: u(80),
            quote_token: USDC,
            open_interest: 0,
            funding: Funding::default(),
        })
    );
    let book = s.book(NEW).unwrap();
    assert_eq!(
        (book.step_size(), book.step_price(), book.next_match_seq()),
        (NEW_STEP, NEW_STEP_PRICE, 0)
    );
    assert_eq!((book.levels().count(), book.orders().count()), (0, 0));
    assert_eq!(s.gaps(NEW, 7), Some(risex_state::gaps::Gaps::default()));
    // From another emitter it is not the perps manager's market.
    assert_eq!(s.apply(&STRANGER, &open_market(3)), Ok(Applied::Ignored));
    assert_eq!(s.market(3), None);
}
#[test]
fn opened_markets_is_drained_by_reading_it() {
    let mut s = state();
    s.apply(&PM, &open_market(NEW)).unwrap();
    s.apply(&PM, &open_market(3)).unwrap();
    assert_eq!(s.opened_markets(), [NEW, 3]);
    assert_eq!(s.opened_markets(), Vec::<u16>::new());
}
#[test]
fn a_new_market_takes_its_first_order_and_fill() {
    use risex_state::ids::Side::{Buy, Sell};
    let mut s = state();
    s.apply(&PM, &open_market(NEW)).unwrap();
    let (tick, size) = (50_000, 2 * i128::from(NEW_STEP));
    // Bob rests a sell of two steps, Alice takes it, the cleaner settles Bob's chunk.
    s.apply(&OM, &in_market(place_resting(9, Sell, 2, tick), NEW))
        .unwrap();
    assert_eq!(s.book(NEW).unwrap().open_depth(tick), 2);
    s.apply(&PM, &in_market(take(7, Buy, tick, size, 0, 0, 0), NEW))
        .unwrap();
    let placed = place_order(PM, ephemeral_wide(7, Buy), 2, tick, (0, 0, 0), false);
    s.apply(&OM, &in_market(placed, NEW)).unwrap();
    s.end_tx().unwrap();
    assert_eq!(s.position(NEW, 7).size, size);
    assert_eq!(s.market(NEW).unwrap().open_interest, size as u128);
    assert_eq!(s.book(NEW).unwrap().open_depth(tick), 0);
    s.apply(&PM, &in_market(chunk(9, Sell, tick, size, 0, 0), NEW))
        .unwrap();
    assert_eq!(s.position(NEW, 9).size, -size);
    assert_eq!(s.market(NEW).unwrap().open_interest, 2 * size as u128);
    assert!(s.book(NEW).is_some());
}
fn premium_snapshot(market: u16, start: u64) -> Event {
    Event::Risex(Ev::SnapshotPremiumIndex(E::SnapshotPremiumIndex {
        marketId: market,
        startTimestamp: U256::from(start),
        endTimestamp: U256::from(start + 60),
        ..Default::default()
    }))
}
#[test]
fn a_new_market_settles_its_first_funding() {
    let mut s = state();
    s.apply(&PM, &open_market(NEW)).unwrap();
    // The first funding call set both cursors to its block time and emitted nothing (R§5.5): the first
    // premium snapshot starts there.
    assert_eq!(
        s.apply(&FUNDING, &premium_snapshot(NEW, 1_000)),
        Ok(Applied::Changed)
    );
    assert_eq!(
        s.market(NEW).unwrap().funding,
        Funding {
            accumulated: 0,
            current_rate: 0,
            last_updated_at: 1_000
        }
    );
    s.apply(&FUNDING, &in_market(settle_funding(5, 7, 3_600), NEW))
        .unwrap();
    let settled = Funding {
        accumulated: 7,
        current_rate: 5,
        last_updated_at: 3_600,
    };
    assert_eq!(s.market(NEW).unwrap().funding, settled);
    // A later snapshot starts at the last snapshot, not at the settlement cursor: it sets nothing.
    assert_eq!(
        s.apply(&FUNDING, &premium_snapshot(NEW, 3_660)),
        Ok(Applied::Ignored)
    );
    assert_eq!(s.market(NEW).unwrap().funding, settled);
    // A market the state does not hold is still ignored.
    assert_eq!(
        s.apply(&FUNDING, &premium_snapshot(9, 1_000)),
        Ok(Applied::Ignored)
    );
}
#[test]
fn liquidation_fee_of_another_protocol_is_ignored() {
    let mut s = state();
    let before = s.clone();
    let fee = Event::Risex(Ev::CollectedLiquidationFees(E::CollectedLiquidationFees {
        protocol: STRANGER,
        token: USDC,
        receiver: BOB,
        amount: u(5 * W),
    }));
    assert_eq!(s.apply(&FM, &fee), Ok(Applied::Ignored));
    assert_eq!(s, before);
}
/// `SetMarketLock` is reduced since contracts v0.1.31 (it delists and relists): `tests/reduce_delist.rs`.
#[test]
fn funding_snapshot_events_are_not_reduced_yet() {
    let mut s = state();
    let before = s.clone();
    let snapshot = Event::Risex(Ev::SnapshotPremiumIndex(E::SnapshotPremiumIndex {
        marketId: M,
        ..Default::default()
    }));
    assert_eq!(s.apply(&FUNDING, &snapshot).unwrap(), Applied::Ignored);
    assert_eq!(s, before);
}
#[test]
fn wrong_emitter_is_ignored() {
    let mut s = state();
    let before = s.clone();
    let fee = E::UpdateDefaultMakerFee {
        protocol: PM,
        oldDefaultMakerFeeBps: 0,
        newDefaultMakerFeeBps: -10,
    };
    let events = [
        deposit(ALICE, USDC, 1),                      // collateral manager
        Event::Risex(Ev::UpdateDefaultMakerFee(fee)), // fee manager
        leverage(u(10 * W)),                          // perps manager
        settle_funding(1, 2, 3),                      // funding
        registered(STRANGER, 11),                     // account registry
    ];
    for e in &events {
        assert_eq!(s.apply(&STRANGER, e).unwrap(), Applied::Ignored, "{e:?}");
    }
    assert_eq!(s, before);
}

#[test]
fn an_inexact_name_is_its_debug_text() {
    use risex_state::reduce::Inexact::{IsolatedMakerCredit, RestingGap, TakerFlip};
    for why in [TakerFlip, IsolatedMakerCredit, RestingGap] {
        assert_eq!(why.name(), format!("{why:?}"));
    }
}
