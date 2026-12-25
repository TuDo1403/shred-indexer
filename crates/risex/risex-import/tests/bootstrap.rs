//! Importing the whole state from raw storage at one block: every word is placed where the layout says the
//! contract keeps it, and the import must read it back.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use alloy::eips::BlockId;
use std::{collections::BTreeMap, path::Path as FsPath};

use alloy::primitives::{Address, B256, I256, U256};
use common::{LAYOUT_JSON, ROOTS_TOML};
use risex_import::{
    import::{ImportCtx, MapStorage, Storage},
    state::{BootstrapCtx, ImportReport, import_state},
};
use risex_layout::{
    layout::Layout,
    locate::{Step, locate, token_balance_slot},
    ns::{
        ACCOUNT_REGISTRY as REGISTRY, FEE, FUNDING_RATE, GUARD, LIMIT_KEEPER, MARKET_BOOK,
        PERPS_MARKET, PERPS_ORACLE, PORTFOLIO, SPOT_MARKET, TOKEN as TOKEN_NS, TRADING_ACCOUNT,
        TRUSTED_MAKER,
    },
    roots::Roots,
};
use risex_state::{
    gaps::Gaps,
    limits::{Bucket, Policy},
    position::{MarginMode, Position},
    state::{Contracts, CustomFee, FeeTier, Funding, State},
};

/// The slot of the token's balance mapping: Circle's USDC keeps it at 9.
const BALANCES_AT: u64 = 9;

const C: Contracts = Contracts {
    perps_manager: Address::repeat_byte(0xa1),
    orders_manager: Address::repeat_byte(0xa2),
    collateral_manager: Address::repeat_byte(0xa3),
    collateral_limit_keeper: Address::repeat_byte(0xa9),
    fee_manager: Address::repeat_byte(0xa4),
    funding: Address::repeat_byte(0xa5),
    account_registry: Address::repeat_byte(0xa6),
    oracle: Address::repeat_byte(0xa7),
    stork: Address::repeat_byte(0xa8),
    spot_manager: Address::repeat_byte(0x5a),
    token_manager: Address::repeat_byte(0x5b),
};
const TOKEN: Address = Address::repeat_byte(0x70);
const RELAYER: Address = Address::repeat_byte(0x4e);
const USERS: u32 = 3;
const MARKETS: u16 = 2;

fn account(user: u32) -> Address {
    Address::repeat_byte(0x10 + user as u8)
}

fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}

/// A storage that remembers every slot it was asked for.
struct Recording {
    inner: MapStorage,
    asked: Vec<(Address, U256)>,
    /// The contract of each call, in order.
    calls: Vec<Address>,
}

impl Storage for Recording {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        self.calls.push(contract);
        self.asked
            .extend(slots.iter().map(|slot| (contract, *slot)));
        self.inner.words(contract, slots)
    }
}

struct Fixture {
    roots: Roots,
    layout: Layout,
    map: MapStorage,
    /// The protocol whose books are written.
    protocol: Address,
    /// The spot tokens of the config; `None` = the release is not one spot is followed at.
    spot: Option<Vec<(Address, u8)>>,
}

impl Fixture {
    /// Three registered users and two markets with a config, an empty book and nothing else.
    fn new() -> Self {
        let mut f = Self {
            roots: Roots::load(FsPath::new(ROOTS_TOML)).unwrap(),
            layout: Layout::load(FsPath::new(LAYOUT_JSON)).unwrap(),
            map: MapStorage(BTreeMap::new()),
            protocol: C.perps_manager,
            spot: None,
        };
        f.put(
            C.account_registry,
            REGISTRY,
            &[Step::Member("s_currentUserId")],
            U256::from(USERS),
        );
        // The registry packs the addresses end to end, big-endian, across consecutive words.
        let mut stream: Vec<u8> = (1..=USERS).flat_map(|user| account(user).0.0).collect();
        stream.resize(stream.len().div_ceil(32) * 32, 0);
        for (index, word) in stream.chunks_exact(32).enumerate() {
            let at = f.slot(
                REGISTRY,
                &[Step::Member("s_packedAddresses"), key(index as u64)],
            );
            f.map
                .0
                .insert((C.account_registry, at), U256::from_be_slice(word));
        }
        f.put(
            C.oracle,
            PERPS_ORACLE,
            &[Step::Member("maxMarketId")],
            U256::from(MARKETS),
        );
        f.put(
            C.perps_manager,
            PERPS_MARKET,
            &[Step::Member("marketCount")],
            U256::from(MARKETS),
        );
        for market in 1..=MARKETS {
            f.put_market(market);
        }
        f
    }

    /// Market `market`'s config, and an empty book on the same grid.
    fn put_market(&mut self, market: u16) {
        for (name, value) in [
            ("quote", U256::from_be_slice(TOKEN.as_slice())),
            ("maxLeverage", U256::from(20)),
            ("maintenanceMarginFactor", U256::from(40)),
            ("stepSize", U256::from(1_000)),
            ("stepPrice", U256::from(10)),
        ] {
            self.put(
                C.perps_manager,
                PERPS_MARKET,
                &[
                    Step::Member("marketById"),
                    key(market.into()),
                    Step::Member("config"),
                    Step::Member(name),
                ],
                value,
            );
        }
        self.put_book(market, &["queue", "config", "stepSize"], 1_000);
        self.put_book(market, &["queue", "config", "stepPrice"], 10);
    }

    /// The order `id` (slot 0) of `market` resting at `tick` as entry `index` of its level: its metadata, and its bit
    /// in its owner's bitmap when `named`.
    fn put_order(&mut self, (market, id): (u16, u64), (tick, index): (u32, u64), named: bool) {
        let order = |name| {
            [
                Step::Member("orderById"),
                Step::Member("metadataByOrderId"),
                key(id),
                Step::Member(name),
            ]
        };
        for (name, value) in [
            ("sizeSteps", 5),
            ("tick", tick.into()),
            ("seqId", index + 1),
            ("claimedStepsPlusOne", 1),
        ] {
            self.put_book_at(market, &order(name), value);
        }
        if named {
            let side = if id & 1 == 0 {
                "buyBitmap"
            } else {
                "sellBitmap"
            };
            let bitmap = [
                Step::Member("orderById"),
                Step::Member("openOrdersByUserId"),
                key(id >> 1),
                Step::Member(side),
            ];
            self.put_book_at(market, &bitmap, 1);
        }
        let level = [
            Step::Member("queue"),
            Step::Member("tickLevel"),
            key(tick.into()),
        ];
        let ids = |tail| [&level[..], &[Step::Member("orderIds"), tail]].concat();
        self.put_book_at(market, &ids(Step::Element(index)), id);
        self.put_book_at(market, &ids(Step::Length), index + 1);
    }

    fn slot(&self, namespace: &str, path: &[Step<'_>]) -> U256 {
        locate(&self.roots, &self.layout, namespace, path)
            .unwrap()
            .slot
    }

    /// Writes `value` into the member at `path`, keeping the rest of its word. A value wider than the
    /// member is cut to it, so a negative number is passed sign-extended.
    fn put(&mut self, contract: Address, namespace: &str, path: &[Step<'_>], value: U256) {
        let at = locate(&self.roots, &self.layout, namespace, path).unwrap();
        let shift = 8 * usize::from(at.byte_offset);
        let mask = if at.bytes >= 32 {
            U256::MAX
        } else {
            ((U256::from(1) << (8 * usize::from(at.bytes))) - U256::from(1)) << shift
        };
        let word = self.map.0.entry((contract, at.slot)).or_default();
        *word = (*word & !mask) | ((value << shift) & mask);
    }

    fn book_path<'a>(&self, market: u16, tail: &[Step<'a>]) -> Vec<Step<'a>> {
        let head = [
            Step::Scope(self.protocol),
            Step::Member("bookByMarketId"),
            key(market.into()),
        ];
        [&head[..], tail].concat()
    }

    fn put_book(&mut self, market: u16, members: &[&'static str], value: u64) {
        let tail: Vec<Step<'_>> = members.iter().map(|name| Step::Member(name)).collect();
        self.put_book_at(market, &tail, value);
    }

    fn put_book_at(&mut self, market: u16, tail: &[Step<'_>], value: u64) {
        self.put(
            C.orders_manager,
            MARKET_BOOK,
            &self.book_path(market, tail),
            U256::from(value),
        );
    }

    fn account_path(market: u16, user: u32, tail: [&'static str; 2]) -> [Step<'static>; 5] {
        [
            Step::Member("tradingAccountByMarketId"),
            key(market.into()),
            key(user.into()),
            Step::Member(tail[0]),
            Step::Member(tail[1]),
        ]
    }

    fn put_account(&mut self, market: u16, user: u32, tail: [&'static str; 2], value: i128) {
        self.put(
            C.perps_manager,
            TRADING_ACCOUNT,
            &Self::account_path(market, user, tail),
            I256::try_from(value).unwrap().into_raw(),
        );
    }

    fn put_fee(&mut self, tail: &[Step<'_>], value: i16) {
        let path = [&[Step::Scope(C.perps_manager)][..], tail].concat();
        self.put(
            C.fee_manager,
            FEE,
            &path,
            I256::try_from(value).unwrap().into_raw(),
        );
    }

    fn put_tier(&mut self, map: &'static str, key: Step<'static>, maker: i16, taker: i16) {
        for (side, rate) in [("maker", maker), ("taker", taker)] {
            self.put_fee(
                &[
                    Step::Member(map),
                    key,
                    Step::Member(side),
                    Step::Member("feeBps"),
                ],
                rate,
            );
            self.put_fee(
                &[
                    Step::Member(map),
                    key,
                    Step::Member(side),
                    Step::Member("isSet"),
                ],
                1,
            );
        }
    }

    fn import_from(&self, storage: &mut impl Storage) -> eyre::Result<(State, ImportReport)> {
        let tokens = [(TOKEN, 6)];
        let balance_slots = [(TOKEN, BALANCES_AT)];
        let relayers = [RELAYER];
        import_state(
            storage,
            &BootstrapCtx {
                import: ImportCtx::new(&self.roots, &self.layout, &C),
                contracts: C,
                tokens: &tokens,
                balance_slots: &balance_slots,
                relayers: &relayers,
                spot_tokens: self.spot.as_deref(),
            },
        )
    }

    fn import(&mut self) -> (State, ImportReport) {
        let mut map = MapStorage(std::mem::take(&mut self.map.0));
        let result = self.import_from(&mut map).unwrap();
        self.map = map;
        result
    }
}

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

/// Lists `tokens` as the values of the manager's supported-token set, as the contract's library stores a set of up to
/// three: in the high bits of the root slot and the two after it, the root being the hash of the set's slot and the
/// library's seed.
fn list_tokens(f: &mut Fixture, tokens: &[Address]) {
    list_tokens_at(f, C.collateral_manager, tokens);
}

fn list_tokens_at(f: &mut Fixture, manager: Address, tokens: &[Address]) {
    let set = f.slot(
        TOKEN_NS,
        &[Step::Member("supportedTokens"), Step::Member("_spacer")],
    );
    let root = alloy::primitives::keccak256(
        [&set.to_be_bytes::<32>()[..], &[0x97, 0x8a, 0xab, 0x92]].concat(),
    );
    for (i, token) in tokens.iter().enumerate() {
        f.map.0.insert(
            (manager, U256::from_be_bytes(root.0) + U256::from(i)),
            U256::from_be_slice(token.as_slice()) << 96,
        );
    }
}

fn list_token(f: &mut Fixture, token: Address) {
    list_tokens(f, &[token]);
}

/// The manager's balance of the token is the entry of the token's own mapping, with the holder's blacklist flag
/// in the word's top bit; the policy is the keeper's, the global bucket the manager's.
#[test]
fn the_managers_balance_of_a_token_the_keepers_policy_and_the_global_bucket_are_imported() {
    let mut f = Fixture::new();
    list_token(&mut f, TOKEN);
    f.map.0.insert(
        (TOKEN, token_balance_slot(C.collateral_manager, BALANCES_AT)),
        U256::from(5_000_000) | (U256::from(1) << 255),
    );
    for (name, value) in [
        ("tokenCapBps", 1_000),
        ("globalCapBps", 1_500),
        ("tokenWindowBlocks", 7_200),
        ("globalWindowBlocks", 14_400),
    ] {
        f.put(
            C.collateral_limit_keeper,
            LIMIT_KEEPER,
            &[Step::Member("policy"), Step::Member(name)],
            U256::from(value),
        );
    }
    for (name, value) in [("capacity", 1_050), ("refillPerBlock", 7), ("enabled", 1)] {
        f.put(
            C.collateral_manager,
            GUARD,
            &[Step::Member("globalBucket"), Step::Member(name)],
            U256::from(value),
        );
    }
    let (state, report) = f.import();
    assert_eq!(state.manager_balance(&TOKEN), Some(U256::from(5_000_000)));
    // 5 tokens of 6 decimals, in WAD.
    let tvl = U256::from(5_000_000_000_000_000_000_u64);
    assert_eq!(state.manager_tvl(), Some(tvl));
    assert_eq!(report.manager_tvl, tvl);
    assert_eq!(state.token_supported(&TOKEN), Some(true));
    assert_eq!(
        state.limit_policy(),
        Policy {
            token_cap_bps: 1_000,
            global_cap_bps: 1_500,
            token_window_blocks: 7_200,
            global_window_blocks: 14_400,
        }
    );
    assert_eq!(
        state.global_bucket(),
        Some(Bucket {
            enabled: true,
            capacity: 1_050,
            refill_per_block: 7,
        })
    );
}

/// The keeper sums the tokens the manager lists, and a token it dropped can still be withdrawn: the state follows it (its
/// decimals, its balance) and does not sum it.
#[test]
fn a_token_the_manager_does_not_list_is_followed_and_not_in_the_tvl() {
    let mut f = Fixture::new();
    f.map.0.insert(
        (TOKEN, token_balance_slot(C.collateral_manager, BALANCES_AT)),
        U256::from(5_000_000),
    );
    let (state, report) = f.import();
    assert_eq!(state.token_supported(&TOKEN), Some(false));
    assert_eq!(state.manager_balance(&TOKEN), Some(U256::from(5_000_000)));
    assert_eq!(state.manager_tvl(), Some(U256::ZERO));
    assert_eq!(report.manager_tvl, U256::ZERO);
}

/// A balance the import cannot place is no balance of zero: a token the config gives no slot for is refused.
#[test]
fn a_token_with_no_balance_slot_is_refused_naming_it() {
    let f = Fixture::new();
    let mut map = MapStorage(f.map.0.clone());
    let error = import_state(
        &mut map,
        &BootstrapCtx {
            import: ImportCtx::new(&f.roots, &f.layout, &C),
            contracts: C,
            tokens: &[(TOKEN, 6)],
            balance_slots: &[],
            relayers: &[],
            spot_tokens: None,
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains(&TOKEN.to_string()), "{error}");
}

#[test]
fn flat_position_keeps_leverage_and_mode() {
    let mut f = Fixture::new();
    f.put_account(1, 2, ["position", "leverage"], 7);
    f.put_account(1, 2, ["position", "marginMode"], 1);
    f.put_account(1, 2, ["restingGaps", "ask"], 9);
    let (state, report) = f.import();
    assert_eq!(
        state.position(1, 2),
        Position {
            leverage: 7,
            margin_mode: MarginMode::Isolated,
            ..Position::default()
        }
    );
    assert_eq!(state.gaps(1, 2), Some(Gaps { bid: 0, ask: 9 }));
    // Every gap of a market was read where one can be: an account without an entry has none.
    assert_eq!(state.gaps(1, 3), Some(Gaps::default()));
    assert_eq!(
        (report.positions, report.nonzero_positions, report.gaps),
        (1, 0, 1)
    );
}

#[test]
fn every_position_field_is_imported() {
    let mut f = Fixture::new();
    for (name, value) in [
        ("size", -4),
        ("quoteAmount", 400),
        ("lastFundingPayment", -5),
        ("leverage", 3),
        ("isolatedUsdcBalance", 12),
    ] {
        f.put_account(2, 3, ["position", name], value);
    }
    let (state, report) = f.import();
    assert_eq!(
        state.position(2, 3),
        Position {
            size: -4,
            quote: 400,
            last_funding: -5,
            leverage: 3,
            margin_mode: MarginMode::Cross,
            isolated_balance: 12,
        }
    );
    assert_eq!((report.positions, report.nonzero_positions), (1, 1));
}

#[test]
fn zero_second_slot_reads_nothing_else() {
    let f = Fixture::new();
    let first = f.slot(
        TRADING_ACCOUNT,
        &Fixture::account_path(1, 2, ["position", "size"]),
    );
    let second = f.slot(
        TRADING_ACCOUNT,
        &Fixture::account_path(1, 2, ["position", "leverage"]),
    );
    let gaps = f.slot(
        TRADING_ACCOUNT,
        &Fixture::account_path(1, 2, ["restingGaps", "bid"]),
    );
    let mut storage = Recording {
        inner: MapStorage(f.map.0.clone()),
        asked: Vec::new(),
        calls: Vec::new(),
    };
    f.import_from(&mut storage).unwrap();
    let asked = |slot| storage.asked.contains(&(C.perps_manager, slot));
    assert!(asked(second));
    assert!(!asked(first) && !asked(gaps));
}

#[test]
fn active_market_with_a_zero_second_slot_is_still_read() {
    // A position opened before the market's first funding settlement, with no leverage set: its second
    // slot is all zero, and only the account's active-market bitmap says it exists.
    let mut f = Fixture::new();
    f.put_account(2, 3, ["position", "size"], 5);
    f.put(
        C.perps_manager,
        PORTFOLIO,
        &[
            Step::Member("portfolioByUserId"),
            key(3),
            Step::Member("crossMarkets"),
            Step::Member("map"),
            key(0),
        ],
        U256::from(1 << 2),
    );
    let (state, report) = f.import();
    assert_eq!(state.position(2, 3).size, 5);
    assert_eq!(report.nonzero_positions, 1);
}

#[test]
fn registry_maps_both_directions() {
    let (state, report) = Fixture::new().import();
    for user in 1..=USERS {
        assert_eq!(state.user_id(&account(user)), Some(user));
        assert_eq!(state.account(user), Some(account(user)));
    }
    assert_eq!(state.account(USERS + 1), None);
    assert_eq!(report.users, USERS);
}

#[test]
fn markets_are_imported_with_config_open_interest_and_funding() {
    let mut f = Fixture::new();
    f.put(
        C.perps_manager,
        PERPS_MARKET,
        &[
            Step::Member("marketById"),
            key(2),
            Step::Member("openInterest"),
        ],
        U256::from(77),
    );
    for (name, value) in [
        ("accumulated", -5),
        ("currentFundingRate", -3),
        ("lastUpdatedAt", 1_700),
    ] {
        f.put(
            C.funding,
            FUNDING_RATE,
            &[Step::Member("marketState"), key(2), Step::Member(name)],
            I256::try_from(value).unwrap().into_raw(),
        );
    }
    let (state, report) = f.import();
    let market = state.market(2).unwrap();
    assert_eq!(
        (
            market.step_size,
            market.step_price,
            market.max_leverage,
            market.quote_token
        ),
        (1_000, 10, 20, TOKEN)
    );
    assert_eq!(market.maintenance_margin_factor, U256::from(40));
    assert_eq!(market.open_interest, 77);
    assert_eq!(
        market.funding,
        Funding {
            accumulated: -5,
            current_rate: -3,
            last_updated_at: 1_700,
        }
    );
    assert_eq!(state.market(1).unwrap().open_interest, 0);
    assert!(state.market(3).is_none());
    assert_eq!((report.markets, report.books), (MARKETS, MARKETS));
    assert!(state.book(1).is_some() && state.book(2).is_some());
}

#[test]
fn market_whose_book_grid_differs_from_its_config_is_imported_without_a_book() {
    let mut f = Fixture::new();
    f.put_book(1, &["queue", "config", "stepSize"], 999);
    let (state, report) = f.import();
    assert_eq!(state.market(1).unwrap().step_size, 1_000);
    assert!(state.book(1).is_none());
    assert!(state.book(2).is_some());
    assert_eq!(report.books_failed.len(), 1);
    assert_eq!(report.books_failed[0].0, 1);
    assert!(
        report.books_failed[0].1.contains("step size"),
        "{:?}",
        report.books_failed
    );
}

#[test]
fn market_with_a_failing_book_is_imported_without_one() {
    let mut f = Fixture::new();
    // User 1 holds buy slot 0 at tick 100; the level's queue also holds an entry with no metadata.
    let (order, legacy) = (2u64, 4u64);
    f.put_book_at(
        2,
        &[
            Step::Member("orderById"),
            Step::Member("openOrdersByUserId"),
            key(1),
            Step::Member("buyBitmap"),
        ],
        1,
    );
    for (name, value) in [
        ("sizeSteps", 5),
        ("tick", 100),
        ("seqId", 1),
        ("claimedStepsPlusOne", 1),
    ] {
        f.put_book_at(
            2,
            &[
                Step::Member("orderById"),
                Step::Member("metadataByOrderId"),
                key(order),
                Step::Member(name),
            ],
            value,
        );
    }
    let level = [Step::Member("queue"), Step::Member("tickLevel"), key(100)];
    f.put_book_at(
        2,
        &[&level[..], &[Step::Member("orderIds"), Step::Length]].concat(),
        2,
    );
    for (index, id) in [order, legacy].into_iter().enumerate() {
        f.put_book_at(
            2,
            &[
                &level[..],
                &[Step::Member("orderIds"), Step::Element(index as u64)],
            ]
            .concat(),
            id,
        );
    }
    let (state, report) = f.import();
    assert!(state.market(2).is_some());
    assert!(state.book(2).is_none());
    assert!(state.book(1).is_some());
    assert_eq!(report.books, 1);
    assert_eq!(report.books_failed.len(), 1);
    assert_eq!(report.books_failed[0].0, 2);
}

#[test]
fn balances_and_fee_tiers_are_imported() {
    let mut f = Fixture::new();
    f.put(
        C.collateral_manager,
        TOKEN_NS,
        &[
            Step::Member("balance"),
            Step::Key(TOKEN.into_word()),
            key(2),
        ],
        I256::try_from(-7).unwrap().into_raw(),
    );
    f.put_fee(&[Step::Member("defaultMakerFeeBps")], -20);
    f.put_fee(&[Step::Member("defaultTakerFeeBps")], 450);
    f.put_tier("marketFeeTiers", key(1), -5, 300);
    f.put_tier("feeTiers", key(3), 0, 100);
    f.put_tier("relayerFeeTiers", Step::Key(RELAYER.into_word()), 10, 200);
    // Contracts v0.1.33: a full discount, the widest value the word holds.
    let path = [
        Step::Scope(C.perps_manager),
        Step::Member("growthDiscountBps"),
        key(2),
    ];
    f.put(C.fee_manager, FEE, &path, U256::from(1_000_000));
    let (state, report) = f.import();
    assert_eq!(
        state.growth_discounts().collect::<Vec<_>>(),
        [(2, 1_000_000)]
    );
    assert_eq!(state.balance(TOKEN, 2), I256::try_from(-7).unwrap());
    assert_eq!(state.balance(TOKEN, 1), I256::ZERO);
    assert_eq!(state.default_fees(), (-20, 450));
    assert_eq!(state.market_fee_tier(1), tier(-5, 300));
    assert_eq!(state.market_fee_tier(2), FeeTier::default());
    assert_eq!(state.fee_tier(3), tier(0, 100));
    assert_eq!(state.fee_tier(1), FeeTier::default());
    assert_eq!(state.relayer_fee_tier(&RELAYER), tier(10, 200));
    assert_eq!(
        (report.balances, report.fee_tiers, report.relayers),
        (1, 3, 1)
    );
}

/// Contracts v0.1.32: the scale shares its word with the trusted flag, which alone is no scale.
#[test]
fn the_makers_margin_scales_are_imported() {
    let mut f = Fixture::new();
    for (user, member, value) in [
        (2, "trusted", 1),
        (3, "trusted", 1),
        (3, "marginScale", 500_000),
    ] {
        let path = [Step::Member("makers"), key(user), Step::Member(member)];
        f.put(C.perps_manager, TRUSTED_MAKER, &path, U256::from(value));
    }
    let (state, _) = f.import();
    assert_eq!(state.maker_scales().collect::<Vec<_>>(), [(3, 500_000)]);
}

/// Opt-in: needs the network and about half an hour.
/// `cargo test --release -p risex-import --test bootstrap mainnet_every -- --ignored --nocapture`.
///
/// The assumption the import's position read rests on, checked in full instead of sampled: at block 26,708,573, every
/// (market, user) whose second position word is zero has a zero first position word and a zero gap word.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls the archive RPC for every (market, user) pair"]
async fn mainnet_every_zero_second_slot_has_no_position_and_no_gap() {
    use risex_import::import::RpcStorage;

    const BLOCK: u64 = 26_708_573;
    let started = std::time::Instant::now();
    let url = std::env::var("RISEX_RPC")
        .unwrap_or_else(|_| "https://archive.rpc.risechain.com".to_owned());
    let emitters = risex_config::Emitters::load(FsPath::new(common::MAINNET_TOML)).unwrap();
    let address = |name| emitters.address(name).unwrap();
    let pm = address("perps_manager");
    let f = Fixture::new();
    let mut storage = RpcStorage::new(url.parse().unwrap(), BlockId::number(BLOCK));
    let mut count = |contract, namespace, member| -> u32 {
        let slot = f.slot(namespace, &[Step::Member(member)]);
        (storage.words(contract, &[slot]).unwrap()[0] & U256::from(u32::MAX)).to()
    };
    let users = count(address("account_registry"), REGISTRY, "s_currentUserId");
    let markets = count(address("oracle"), PERPS_ORACLE, "maxMarketId") as u16;
    println!("{users} users, {markets} markets");

    let (mut zero, mut non_zero) = (0u64, 0u64);
    let mut broken = Vec::new();
    for market in 1..=markets {
        let slots = |users: &[u32], tail: [&'static str; 2]| -> Vec<U256> {
            users
                .iter()
                .map(|user| f.slot(TRADING_ACCOUNT, &Fixture::account_path(market, *user, tail)))
                .collect()
        };
        let all: Vec<u32> = (1..=users).collect();
        let second = storage
            .words(pm, &slots(&all, ["position", "leverage"]))
            .unwrap();
        let empty: Vec<u32> = all
            .into_iter()
            .zip(second)
            .filter(|(_, word)| word.is_zero())
            .map(|(user, _)| user)
            .collect();
        non_zero += u64::from(users) - empty.len() as u64;
        zero += empty.len() as u64;
        let first = storage
            .words(pm, &slots(&empty, ["position", "size"]))
            .unwrap();
        let gaps = storage
            .words(pm, &slots(&empty, ["restingGaps", "bid"]))
            .unwrap();
        broken.extend(
            empty
                .iter()
                .zip(first.iter().zip(&gaps))
                .filter(|(_, (first, gaps))| !first.is_zero() || !gaps.is_zero())
                .map(|(user, words)| (market, *user, *words.0, *words.1)),
        );
    }
    println!(
        "{zero} pairs with a zero second word, {non_zero} without; {} of the zero ones hold a position \
         word or a gap; {} requests, {} s",
        broken.len(),
        storage.requests(),
        started.elapsed().as_secs()
    );
    assert!(broken.is_empty(), "zero second word, yet: {broken:?}");
}

#[test]
fn bootstrap_fails_on_a_failed_book_and_passes_without() {
    let clean = ImportReport {
        markets: 1,
        books: 1,
        ..ImportReport::default()
    };
    assert!(!clean.failed());
    let failed = ImportReport {
        books_failed: vec![(2, "level 5 does not decode".to_owned())],
        ..clean
    };
    assert!(failed.failed());
}

/// What an import of the fixture's storage fails with.
fn refusal(f: &Fixture) -> String {
    let mut map = MapStorage(f.map.0.clone());
    format!("{:#}", f.import_from(&mut map).unwrap_err())
}

/// The perps manager's count says which markets exist, and each one has a quote token: a market that reads none is
/// storage the layout does not describe, not a market to skip.
#[test]
fn a_counted_market_with_no_quote_token_is_refused_naming_it() {
    let mut f = Fixture::new();
    let quote = |market| {
        [
            Step::Member("marketById"),
            key(market),
            Step::Member("config"),
            Step::Member("quote"),
        ]
    };
    f.put(C.perps_manager, PERPS_MARKET, &quote(2), U256::ZERO);
    let error = refusal(&f);
    assert!(
        error.contains("market 2 of the 2") && error.contains("no quote token"),
        "{error}"
    );
    // A market above the oracle's count is read too: the perps manager's count decides.
    let mut f = Fixture::new();
    f.put(
        C.perps_manager,
        PERPS_MARKET,
        &[Step::Member("marketCount")],
        U256::from(3),
    );
    assert!(refusal(&f).contains("market 3 of the 3"));
}

/// The keeper sums the tokens the manager lists, so a listed token the config lacks has balances the import would miss.
#[test]
fn a_token_the_manager_lists_and_the_config_lacks_is_refused() {
    let mut f = Fixture::new();
    let unknown = Address::repeat_byte(0x71);
    list_tokens(&mut f, &[TOKEN, unknown]);
    let error = refusal(&f);
    assert!(
        error.contains(&unknown.to_string()) && error.contains("[tokens]"),
        "{error}"
    );
    // The listed token the config does know is not a reason to refuse.
    list_token(&mut f, TOKEN);
    f.map
        .0
        .retain(|_, word| *word != U256::from_be_slice(unknown.as_slice()) << 96);
    assert!(f.import().1.markets > 0);
}

/// A counter no deployment has is a layout read from the wrong slot, and fails before it makes the import ask for
/// billions of slots.
#[test]
fn a_user_counter_no_registry_has_is_refused_before_it_is_read_through() {
    let mut f = Fixture::new();
    f.put(
        C.account_registry,
        REGISTRY,
        &[Step::Member("s_currentUserId")],
        U256::from(5_000_000),
    );
    let error = refusal(&f);
    assert!(
        error.contains("s_currentUserId is 5000000") && error.contains("disagree"),
        "{error}"
    );
}

/// The calls the orders manager is asked in: one set of rounds for every book, not one for each: the headers, the
/// bitmaps, the metadata of the orders they name, the levels' counters, their entries, and the metadata of the
/// entries no bitmap named.
#[test]
fn the_books_of_all_markets_are_read_in_the_same_rounds() {
    let rounds = |markets: u16| {
        let mut f = Fixture::new();
        f.put(
            C.perps_manager,
            PERPS_MARKET,
            &[Step::Member("marketCount")],
            U256::from(markets),
        );
        // An order the bitmaps name and one only its level's queue names: every round has words to read.
        for market in 1..=markets {
            f.put_order((market, 2), (100, 0), true);
            f.put_order((market, 4), (100, 1), false);
        }
        let mut storage = Recording {
            inner: MapStorage(f.map.0.clone()),
            asked: Vec::new(),
            calls: Vec::new(),
        };
        let (state, _) = f.import_from(&mut storage).unwrap();
        assert!(
            (1..=markets).all(|market| state.book(market).is_some()),
            "every book is read whole"
        );
        storage
            .calls
            .iter()
            .filter(|contract| **contract == C.orders_manager)
            .count()
    };
    assert_eq!((rounds(1), rounds(2)), (6, 6));
}

/// A market that fails leaves the rounds, and the markets after it are still read from their own words: market 1
/// fails in the third round, market 2 in the second, and market 3, behind both, is read whole.
#[test]
fn markets_that_fail_in_different_rounds_leave_the_others_their_own_words() {
    let mut f = Fixture::new();
    f.put_market(3);
    f.put(
        C.perps_manager,
        PERPS_MARKET,
        &[Step::Member("marketCount")],
        U256::from(3),
    );
    let level = [Step::Member("queue"), Step::Member("tickLevel"), key(100)];
    f.put_order((1, 2), (100, 0), true);
    f.put_book_at(
        1,
        &[&level[..], &[Step::Member("orderIds"), Step::Length]].concat(),
        1 << 40,
    );
    f.put_order((2, 2), (100, 0), true);
    f.put_book_at(
        2,
        &[
            Step::Member("orderById"),
            Step::Member("metadataByOrderId"),
            key(2),
            Step::Member("sizeSteps"),
        ],
        0,
    );
    f.put_order((3, 2), (100, 0), true);
    f.put_order((3, 6), (100, 1), true);
    let (state, report) = f.import();
    let failed: Vec<(u16, bool)> = report
        .books_failed
        .iter()
        .map(|(market, why)| {
            (
                *market,
                why.contains("disagree") || why.contains("no metadata"),
            )
        })
        .collect();
    assert_eq!(failed, [(1, true), (2, true)], "{:?}", report.books_failed);
    assert_eq!(report.books, 1);
    assert_eq!(
        state.book(3).unwrap().level(100).unwrap().entries,
        [2, 6],
        "market 3's words"
    );
}

/// A storage that fails once the books are being read.
struct FailsOnBooks {
    inner: MapStorage,
    orders_manager: Address,
    reads: usize,
}

impl Storage for FailsOnBooks {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        if contract == self.orders_manager {
            self.reads += 1;
            // The first read of the orders manager is the books' headers; the next is their bitmaps.
            if self.reads == 2 {
                eyre::bail!("the node did not answer");
            }
        }
        self.inner.words(contract, slots)
    }
}

/// A book that cannot be read because the node failed is not a book the mirror cannot hold: the whole import fails,
/// where a book that fails on what it holds is reported and left out.
#[test]
fn a_storage_error_inside_the_books_fails_the_whole_import() {
    let f = Fixture::new();
    let mut storage = FailsOnBooks {
        inner: MapStorage(f.map.0.clone()),
        orders_manager: C.orders_manager,
        reads: 0,
    };
    let error = f.import_from(&mut storage).unwrap_err();
    assert!(format!("{error:#}").contains("did not answer"), "{error:#}");
}

const ETH: Address = Address::repeat_byte(0xe7);
const SPOT_ID: u16 = 0x8001;

/// The fixture with one spot market, ETH against [`TOKEN`] on a grid of 1,000 by 10, at a followed release.
fn spot_fixture() -> Fixture {
    let mut f = Fixture::new();
    f.spot = Some(vec![(TOKEN, 6), (ETH, 18)]);
    f.protocol = C.spot_manager;
    list_tokens_at(&mut f, C.token_manager, &[TOKEN, ETH]);
    f.put(
        C.spot_manager,
        SPOT_MARKET,
        &[Step::Member("totalMarkets")],
        U256::from(1),
    );
    for (name, value) in [
        ("baseToken", U256::from_be_slice(ETH.as_slice())),
        ("quoteToken", U256::from_be_slice(TOKEN.as_slice())),
        ("stepSize", U256::from(1_000)),
        ("stepPrice", U256::from(10)),
    ] {
        put_spot_config(&mut f, name, value);
    }
    f.put_book(SPOT_ID, &["queue", "config", "stepSize"], 1_000);
    f.put_book(SPOT_ID, &["queue", "config", "stepPrice"], 10);
    f
}

fn put_spot_config(f: &mut Fixture, name: &'static str, value: U256) {
    let path = [
        Step::Member("spotMarketConfig"),
        key(SPOT_ID.into()),
        Step::Member(name),
    ];
    f.put(C.spot_manager, SPOT_MARKET, &path, value);
}

#[test]
fn spot_markets_books_balances_and_fees_are_imported() {
    let mut f = spot_fixture();
    // User 2's sell, in the spot protocol's book of the shared orders manager.
    f.put_order((SPOT_ID, (2 << 1) | 1), (500, 0), true);
    let balance = [
        Step::Member("balance"),
        Step::Key(TOKEN.into_word()),
        key(3),
    ];
    let minus = I256::try_from(-45).unwrap().into_raw();
    f.put(C.token_manager, TOKEN_NS, &balance, minus);
    let fees = [
        Step::Scope(C.spot_manager),
        Step::Member("feeBalances"),
        Step::Key(TOKEN.into_word()),
        Step::Member("totalCollected"),
    ];
    f.put(C.fee_manager, FEE, &fees, U256::from(46));

    let (state, report) = f.import();
    let spot = state.spot().unwrap();
    let market = spot.markets().next().unwrap();
    assert_eq!(
        (market.0, market.1.base, market.1.quote),
        (SPOT_ID, ETH, TOKEN)
    );
    let book = spot.book(SPOT_ID).unwrap();
    assert_eq!((book.step_size(), book.step_price()), (1_000, 10));
    assert_eq!(book.user_orders(2).count(), 1);
    assert_eq!(spot.balance(TOKEN, 3), I256::try_from(-45).unwrap());
    // Another token, and the same token at the collateral manager, are other balances.
    assert!(spot.balance(ETH, 3).is_zero() && state.balance(TOKEN, 3).is_zero());
    assert_eq!(spot.fees(TOKEN), U256::from(46));
    let read = report.spot.unwrap();
    assert_eq!((read.markets, read.orders, read.balances), (1, 1, 1));
    // The perps market of the same number has its own, empty book.
    assert_eq!(state.book(1).unwrap().orders().count(), 0);
}

#[test]
fn a_release_spot_is_not_followed_at_imports_without_it() {
    let mut f = spot_fixture();
    f.spot = None;
    let (state, report) = f.import();
    assert!(state.spot().is_none() && report.spot.is_none());
}

/// Spot has no way to go on without a part of it, so each of these ends the import and names what it found.
#[test]
fn spot_storage_the_config_or_the_book_disagrees_with_is_refused() {
    let unknown = Address::repeat_byte(0x71);
    let named = unknown.to_string();
    let mut listed = spot_fixture();
    list_tokens_at(&mut listed, C.token_manager, &[TOKEN, ETH, unknown]);
    assert!(refusal(&listed).contains(&named));
    let mut traded = spot_fixture();
    let word = U256::from_be_slice(unknown.as_slice());
    put_spot_config(&mut traded, "baseToken", word);
    assert!(refusal(&traded).contains(&named));
    let mut grid = spot_fixture();
    grid.put_book(SPOT_ID, &["queue", "config", "stepPrice"], 11);
    assert!(refusal(&grid).contains("1000 by 11"), "{}", refusal(&grid));
    // An order in its owner's bitmap with no metadata: the book cannot be read.
    let mut broken = spot_fixture();
    let bitmap = [
        Step::Member("orderById"),
        Step::Member("openOrdersByUserId"),
        key(2),
        Step::Member("buyBitmap"),
    ];
    broken.put_book_at(SPOT_ID, &bitmap, 1);
    let error = refusal(&broken);
    assert!(error.contains("the book of spot market 32769"), "{error}");
}
