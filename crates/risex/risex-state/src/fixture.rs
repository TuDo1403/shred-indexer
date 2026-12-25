//! A state for pinning the snapshot encoding (`tests/snapshot.rs`). Not compiled into a normal build.
//!
//! Every field of every type the state holds has a value of its own that is not the type's default, so
//! that two fields changing places, or one being dropped, changes the encoding. It is not a state the
//! reducer could reach: the values only have to differ.
//!
//! The hash containers hold one entry each, which is enough to give every field a value of its own.

use std::collections::{BTreeMap, BTreeSet};

use crate::HashMap;

use alloy::primitives::{Address, B256, I256, U256};

use crate::{
    book::{Book, Level, Order, Segment},
    gaps::{GapBook, Gaps},
    ids::{RestingOrderId, Side, WideOrderId},
    limits::{Bucket, Limits, Policy, Token},
    oracle::Oracle,
    perps::{Perps, Release, TakerFill},
    position::{MarginMode, Position},
    reduce::Inexact,
    shared::Shared,
    spot::{Spot, SpotMarket, Take},
    state::{Contracts, CustomFee, FeeTier, Funding, Market, State},
    taker::TakenLevel,
};

const fn tier(maker: i16, taker: i16) -> FeeTier {
    FeeTier {
        maker: CustomFee {
            fee_ppm: maker,
            is_set: true,
        },
        taker: CustomFee {
            fee_ppm: taker,
            is_set: true,
        },
    }
}

/// The fixture state. The struct literal names every field of [`State`]: one added to the state does not
/// compile until it is given a value here.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn sample() -> State {
    let token = Address::repeat_byte(0x70);
    let account = Address::repeat_byte(0xaa);
    let feed = B256::repeat_byte(0xfe);
    let (market, user) = (2u16, 9u32);

    let order = RestingOrderId::new(Side::Sell, user, 3);
    let mut book = Book::new(1_000, 10, 41);
    let level = Level {
        entries: vec![0, order.0],
        claimable: 6,
        settled: 1,
        segment_head: 2,
        segment_offset: 3,
        segments: [Segment {
            size_steps: 5,
            match_seq: 41,
            funding: -7,
            taker_fee_ppm: Some(450),
        }]
        .into(),
    };
    let resting = Order {
        size_steps: 8,
        filled_steps: 1,
        claimed: 4,
        fee_ppm: -10,
        tick: 500,
        seq_id: 2,
        reduce_only: true,
    };
    // The values are fixed and consistent: seeding them cannot fail, and if it did the pin would say so.
    let _ = book.seed_level(500, level, &[(order, resting)]);
    book.call_finalized = 11;
    book.call_completed = 12;

    let mut oracle = Oracle::default();
    let observed = oracle.feed_mut(feed);
    observed.stork_value = I256::unchecked_from(-9);
    observed.stork_timestamp_ns = 111;
    observed.fallback_price = U256::from(3);
    observed.fallback_timestamp_ns = 222;
    observed.max_age_secs = 60;
    observed.halted = true;
    observed.fallback_only = true;
    let inputs = oracle.market_mut(market);
    inputs.impact_bid = U256::from(5);
    inputs.impact_ask = U256::from(6);
    inputs.premium_ema = -8;
    inputs.index_feed = Some(feed);
    inputs.mark_feed = Some(B256::repeat_byte(0xfd));
    inputs.delisted = true;
    inputs.trading_halted = true;

    let mut gaps = GapBook::default();
    gaps.seed(market, user, Gaps { bid: 1, ask: 2 });
    gaps.set_complete(market);
    gaps.set_unknown(3, 11);

    State {
        shared: Shared {
            contracts: Contracts {
                perps_manager: Address::repeat_byte(1),
                orders_manager: Address::repeat_byte(2),
                collateral_manager: Address::repeat_byte(3),
                collateral_limit_keeper: Address::repeat_byte(9),
                fee_manager: Address::repeat_byte(4),
                funding: Address::repeat_byte(5),
                account_registry: Address::repeat_byte(6),
                oracle: Address::repeat_byte(7),
                stork: Address::repeat_byte(8),
                spot_manager: Address::repeat_byte(0x5a),
                token_manager: Address::repeat_byte(0x5b),
            },
            oracle,
            now: 1_700_000_123,
            user_ids: HashMap::from_iter([(account, user)]),
            accounts: HashMap::from_iter([(user, account)]),
            balances: HashMap::from_iter([((token, user), I256::unchecked_from(-123))]),
            balance_tokens: BTreeSet::from([token, Address::repeat_byte(0x71)]),
            tokens: HashMap::from_iter([(
                token,
                Token {
                    decimals: 6,
                    manager_balance: U256::from(55),
                    supported: true,
                },
            )]),
            limits: Limits {
                policy: Policy {
                    token_cap_bps: 1_000,
                    global_cap_bps: 1_500,
                    token_window_blocks: 7_200,
                    global_window_blocks: 14_400,
                },
                global: Some(Bucket {
                    enabled: true,
                    capacity: 51,
                    refill_per_block: 52,
                }),
                pending: Some(Bucket {
                    enabled: true,
                    capacity: 53,
                    refill_per_block: 54,
                }),
            },
            touch: Default::default(),
        },
        perps: Perps {
            markets: HashMap::from_iter([(
                market,
                Market {
                    step_size: 1_000,
                    step_price: 10,
                    max_leverage: 20,
                    maintenance_margin_factor: U256::from(40),
                    quote_token: token,
                    open_interest: 77,
                    funding: Funding {
                        accumulated: -5,
                        current_rate: 3,
                        last_updated_at: 1_700_000_000,
                    },
                },
            )]),
            positions: HashMap::from_iter([(
                (market, user),
                Position {
                    size: -4,
                    quote: 400,
                    last_funding: -6,
                    leverage: 7,
                    margin_mode: MarginMode::Isolated,
                    isolated_balance: 12,
                },
            )]),
            fee_tiers: HashMap::from_iter([(user, tier(15, 310))]),
            relayer_fee_tiers: HashMap::from_iter([(Address::repeat_byte(0xbb), tier(-25, 120))]),
            market_fee_tiers: HashMap::from_iter([(market, tier(35, -45))]),
            default_maker_fee: -20,
            default_taker_fee: 450,
            growth_discounts: HashMap::from_iter([(market, 250_000)]),
            books: HashMap::from_iter([(market, book.clone())]),
            inexact: vec![(market, user, Inexact::RestingGap)],
            gaps,
            isolated_unknown: BTreeSet::from([(4, 12)]),
            forgotten: Default::default(),
            user_markets: Default::default(),
            own_cancels: vec![(5, 13, Side::Sell)],
            taker_fills: vec![TakerFill {
                market: 6,
                user: 14,
                side: Side::Sell,
                size: U256::from(21),
                quote: U256::from(22),
                fees: I256::unchecked_from(23),
                funding: -24,
                steps: 25,
                segments: vec![(500, 41)],
                levels: vec![TakenLevel {
                    price: U256::from(31),
                    size: U256::from(32),
                    quote: U256::from(33),
                    fees: I256::unchecked_from(34),
                    runs: Some([U256::from(35), U256::from(36), U256::from(37)]),
                    maker_side: Side::Sell,
                }],
                taker_fees: vec![I256::unchecked_from(38)],
            }],
            sliced_closes: vec![(7, 15)],
            adjust_removed: vec![(8, 16)],
            opened_markets: vec![17],
            isolated_release: true,
            maker_scales: HashMap::from_iter([(18, 500_000)]),
            releases: vec![Release {
                market: 19,
                user: 20,
                order: Some(WideOrderId(43)),
                pnl: I256::unchecked_from(-39),
                margin: 40,
            }],
        },
        spot: Some(Spot {
            markets: BTreeMap::from([(
                0x8001,
                SpotMarket {
                    base: Address::repeat_byte(0x72),
                    quote: token,
                },
            )]),
            books: BTreeMap::from([(0x8001, book)]),
            tokens: BTreeMap::from([(token, 6)]),
            balances: HashMap::from_iter([((token, user), I256::unchecked_from(45))]),
            fees: BTreeMap::from([(token, U256::from(46))]),
            takes: vec![Take {
                market: 0x8002,
                user: 21,
                side: Side::Sell,
                steps: 47,
                segments: vec![(501, 48)],
            }],
        }),
    }
}
