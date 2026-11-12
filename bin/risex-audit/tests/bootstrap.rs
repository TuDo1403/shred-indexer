//! Importing the whole state from raw storage at one block: every word is placed where the layout says the
//! contract keeps it, and the import must read it back.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use std::{collections::BTreeMap, path::Path as FsPath};

use alloy::primitives::{Address, B256, I256, U256};
use common::{LAYOUT_JSON, ROOTS_TOML};
use risex_audit::{
    bootstrap::{BootstrapCtx, ImportReport, import_state},
    import::{ImportCtx, MapStorage, Storage},
    layout::Layout,
    locate::{Step, locate},
    resolve::Roots,
};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
    state::{Contracts, CustomFee, FeeTier, Funding, State},
};

const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
const PERPS_MARKET: &str = "risex.storage.perps.market.PerpsMarket";
const FUNDING_RATE: &str = "risex.storage.perps.market.CompactFundingRate";
const PORTFOLIO: &str = "risex.storage.perps.portfolio.Portfolio";
const TOKEN_NS: &str = "risex.storage.shared.token.Token";
const REGISTRY: &str = "risex.storage.shared.account.AccountRegistry";
const FEE: &str = "risex.storage.shared.fee.Fee";
const MARKET_BOOK: &str = "risex.storage.orderbook.MarketBook";
const PERPS_ORACLE: &str = "risex.storage.oracles.Perps";

const C: Contracts = Contracts {
    perps_manager: Address::repeat_byte(0xa1),
    orders_manager: Address::repeat_byte(0xa2),
    collateral_manager: Address::repeat_byte(0xa3),
    fee_manager: Address::repeat_byte(0xa4),
    funding: Address::repeat_byte(0xa5),
    account_registry: Address::repeat_byte(0xa6),
    oracle: Address::repeat_byte(0xa7),
    stork: Address::repeat_byte(0xa8),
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
}

impl Storage for Recording {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        self.asked
            .extend(slots.iter().map(|slot| (contract, *slot)));
        self.inner.words(contract, slots)
    }
}

struct Fixture {
    roots: Roots,
    layout: Layout,
    map: MapStorage,
}

impl Fixture {
    /// Three registered users and two markets with a config, an empty book and nothing else.
    fn new() -> Self {
        let mut f = Self {
            roots: Roots::load(FsPath::new(ROOTS_TOML)).unwrap(),
            layout: Layout::load(FsPath::new(LAYOUT_JSON)).unwrap(),
            map: MapStorage(BTreeMap::new()),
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
        for market in 1..=MARKETS {
            for (name, value) in [
                ("quote", U256::from_be_slice(TOKEN.as_slice())),
                ("maxLeverage", U256::from(20)),
                ("maintenanceMarginFactor", U256::from(40)),
                ("stepSize", U256::from(1_000)),
                ("stepPrice", U256::from(10)),
            ] {
                f.put(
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
            f.put_book(market, &["queue", "config", "stepSize"], 1_000);
            f.put_book(market, &["queue", "config", "stepPrice"], 10);
        }
        f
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

    fn book_path<'a>(market: u16, tail: &[Step<'a>]) -> Vec<Step<'a>> {
        let head = [
            Step::Scope(C.perps_manager),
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
            &Self::book_path(market, tail),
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
        let relayers = [RELAYER];
        import_state(
            storage,
            &BootstrapCtx {
                import: ImportCtx {
                    roots: &self.roots,
                    layout: &self.layout,
                    orders_manager: C.orders_manager,
                    perps_manager: C.perps_manager,
                    account_registry: C.account_registry,
                },
                contracts: C,
                tokens: &tokens,
                relayers: &relayers,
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
    let (state, report) = f.import();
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

/// Opt-in: needs the network. `cargo test -p risex-audit --test bootstrap -- --ignored --nocapture`.
///
/// The enumeration rests on "second position word zero implies no position and no gap". Sampled two ways
/// at block 26,708,333: 2,000 pairs with a zero second word chosen with a fixed seed, and every pair an
/// active-market bitmap names. The second is the directed search for a counter-example; the import reads
/// those pairs whatever their second word holds.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls the archive RPC"]
async fn mainnet_zero_second_slot_means_no_position_and_no_gap() {
    use risex_audit::import::RpcStorage;

    const BLOCK: u64 = 26_708_333;
    let url = std::env::var("RISEX_RPC")
        .unwrap_or_else(|_| "https://archive.rpc.risechain.com".to_owned());
    let emitters =
        risex_indexer::config::Emitters::load(FsPath::new(common::MAINNET_TOML)).unwrap();
    let address = |name| emitters.address(name).unwrap();
    let (pm, registry, oracle) = (
        address("perps_manager"),
        address("account_registry"),
        address("oracle"),
    );
    let f = Fixture::new();
    let mut storage = RpcStorage::new(url.parse().unwrap(), BLOCK);
    let word = |storage: &mut RpcStorage, contract, namespace, path: &[Step<'_>]| {
        storage.words(contract, &[f.slot(namespace, path)]).unwrap()[0]
    };
    let users: u32 = (word(
        &mut storage,
        registry,
        REGISTRY,
        &[Step::Member("s_currentUserId")],
    ) & U256::from(u32::MAX))
    .to();
    let markets: u16 = (word(
        &mut storage,
        oracle,
        PERPS_ORACLE,
        &[Step::Member("maxMarketId")],
    ) & U256::from(u16::MAX))
    .to();
    println!("{users} users, {markets} markets");
    let slots = |pairs: &[(u16, u32)], tail: [&'static str; 2]| -> Vec<U256> {
        pairs
            .iter()
            .map(|(market, user)| {
                f.slot(
                    TRADING_ACCOUNT,
                    &Fixture::account_path(*market, *user, tail),
                )
            })
            .collect()
    };

    // Fixed seed: a 64-bit linear congruential generator.
    let mut seed = 0x5eed_u64;
    let mut next = |bound: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % bound
    };
    let mut zero = Vec::new();
    while zero.len() < 2_000 {
        let pairs: Vec<(u16, u32)> = (0..2_500)
            .map(|_| {
                (
                    1 + next(markets.into()) as u16,
                    1 + next(users.into()) as u32,
                )
            })
            .collect();
        let second = storage
            .words(pm, &slots(&pairs, ["position", "leverage"]))
            .unwrap();
        zero.extend(
            pairs
                .into_iter()
                .zip(second)
                .filter(|(_, word)| word.is_zero())
                .map(|(pair, _)| pair),
        );
    }
    zero.truncate(2_000);
    let first = storage
        .words(pm, &slots(&zero, ["position", "size"]))
        .unwrap();
    let gaps = storage
        .words(pm, &slots(&zero, ["restingGaps", "bid"]))
        .unwrap();
    let broken: Vec<_> = zero
        .iter()
        .zip(first.iter().zip(&gaps))
        .filter(|(_, (first, gaps))| !first.is_zero() || !gaps.is_zero())
        .collect();
    assert!(broken.is_empty(), "zero second word, yet: {broken:?}");

    let bitmap_slots: Vec<U256> = (1..=users)
        .flat_map(|user| {
            ["crossMarkets", "isolatedMarkets"].map(|mode| {
                f.slot(
                    PORTFOLIO,
                    &[
                        Step::Member("portfolioByUserId"),
                        key(user.into()),
                        Step::Member(mode),
                        Step::Member("map"),
                        key(0),
                    ],
                )
            })
        })
        .collect();
    let bitmaps = storage.words(pm, &bitmap_slots).unwrap();
    let active: Vec<(u16, u32)> = (1..=users)
        .zip(bitmaps.chunks_exact(2))
        .flat_map(|(user, modes)| {
            let bits = modes[0] | modes[1];
            (1..=markets)
                .filter(move |market| bits.bit(usize::from(*market)))
                .map(move |market| (market, user))
        })
        .collect();
    let second = storage
        .words(pm, &slots(&active, ["position", "leverage"]))
        .unwrap();
    let hidden: Vec<(u16, u32)> = active
        .iter()
        .zip(&second)
        .filter(|(_, word)| word.is_zero())
        .map(|(pair, _)| *pair)
        .collect();
    let first = storage
        .words(pm, &slots(&hidden, ["position", "size"]))
        .unwrap();
    let gaps = storage
        .words(pm, &slots(&hidden, ["restingGaps", "bid"]))
        .unwrap();
    println!(
        "{} active (market, user) pairs; {} of them have a zero second word, of which {} hold a \
         position word and {} a gap: {:?}",
        active.len(),
        hidden.len(),
        first.iter().filter(|word| !word.is_zero()).count(),
        gaps.iter().filter(|word| !word.is_zero()).count(),
        &hidden[..hidden.len().min(20)]
    );
    println!("{} requests", storage.requests());
}

/// Opt-in: needs the network and about half an hour.
/// `cargo test --release -p risex-audit --test bootstrap mainnet_every -- --ignored --nocapture`.
///
/// The assumption of the test above, checked in full instead of sampled: at block 26,708,573, every
/// (market, user) whose second position word is zero has a zero first position word and a zero gap word.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls the archive RPC for every (market, user) pair"]
async fn mainnet_every_zero_second_slot_has_no_position_and_no_gap() {
    use risex_audit::import::RpcStorage;

    const BLOCK: u64 = 26_708_573;
    let started = std::time::Instant::now();
    let url = std::env::var("RISEX_RPC")
        .unwrap_or_else(|_| "https://archive.rpc.risechain.com".to_owned());
    let emitters =
        risex_indexer::config::Emitters::load(FsPath::new(common::MAINNET_TOML)).unwrap();
    let address = |name| emitters.address(name).unwrap();
    let pm = address("perps_manager");
    let f = Fixture::new();
    let mut storage = RpcStorage::new(url.parse().unwrap(), BLOCK);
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
