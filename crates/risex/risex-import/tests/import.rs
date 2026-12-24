//! Importing an order book from raw storage: the inverse of writing one, slot by slot.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use alloy::eips::BlockId;
use std::{collections::BTreeMap, path::Path as FsPath};

use alloy::primitives::{Address, B256, U256, address};
use common::{LAYOUT_JSON, ROOTS_TOML};
use risex_import::{
    book::{book_headers, import_books},
    import::{ImportCtx, MapStorage, RpcStorage, Storage, import_gaps, import_oracle, user_count},
};
use risex_layout::{
    fields::Slots,
    layout::Layout,
    locate::{Step, locate},
    ns::{ACCOUNT_REGISTRY as REGISTRY, FEEDS, MARKET_BOOK, PERPS_ORACLE, TRADING_ACCOUNT},
    roots::Roots,
};
use risex_state::{
    book::{Book, Level, Segment},
    ids::{RestingOrderId, Side},
};

const PM: Address = address!("53f10facfc8965750494e6965f5d6da39b41d852");
const OM: Address = address!("e03c1d5081eb2d0e6bfd62a949c5b12efa44f2cd");
const AR: Address = address!("00000000000000000000000000000000000000a6");
const M: u16 = 1;

struct Fixture {
    roots: Roots,
    layout: Layout,
}

impl Fixture {
    fn new() -> Self {
        Self {
            roots: Roots::load(FsPath::new(ROOTS_TOML)).unwrap(),
            layout: Layout::load(FsPath::new(LAYOUT_JSON)).unwrap(),
        }
    }
    fn ctx(&self) -> ImportCtx<'_> {
        ImportCtx {
            roots: &self.roots,
            layout: &self.layout,
            orders_manager: OM,
            perps_manager: PM,
            account_registry: AR,
        }
    }
    /// Writes `value` into the member at `path` of market `M`'s book, replacing what the member held.
    fn put(&self, map: &mut MapStorage, path: &[Step<'_>], value: u64) {
        let head = [
            Step::Scope(PM),
            Step::Member("bookByMarketId"),
            key(M.into()),
        ];
        let at = locate(
            &self.roots,
            &self.layout,
            MARKET_BOOK,
            &[&head[..], path].concat(),
        )
        .unwrap();
        let shift = 8 * usize::from(at.byte_offset);
        let mask = if at.bytes >= 32 {
            U256::MAX
        } else {
            ((U256::from(1) << (8 * usize::from(at.bytes))) - U256::from(1)) << shift
        };
        let word = map.0.entry((OM, at.slot)).or_default();
        *word = (*word & !mask) | ((U256::from(value) << shift) & mask);
    }
    fn import(&self, map: &mut MapStorage) -> eyre::Result<Book> {
        let users = user_count(map, &self.ctx())?;
        let headers = book_headers(map, &self.ctx(), &[M])?;
        let (_, book) = import_books(map, &self.ctx(), users, &headers)?.remove(0);
        book
    }
    /// The slots of the perps manager's fields, which the gaps import reads by.
    fn slots(&self) -> Slots<'_> {
        Slots {
            roots: &self.roots,
            layout: &self.layout,
            perps_manager: PM,
            collateral_manager: Address::ZERO,
        }
    }

    /// Writes `book` as market `M` the way the contract stores it, with user ids up to `users`.
    #[expect(
        clippy::too_many_lines,
        reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
    )]
    fn write(&self, book: &Book, users: u32) -> MapStorage {
        let mut map = MapStorage(BTreeMap::new());
        let registry = locate(
            &self.roots,
            &self.layout,
            REGISTRY,
            &[Step::Member("s_currentUserId")],
        );
        map.0
            .insert((AR, registry.unwrap().slot), U256::from(users));

        let queue = |name| [Step::Member("queue"), Step::Member(name)];
        let config = |name| {
            [
                Step::Member("queue"),
                Step::Member("config"),
                Step::Member(name),
            ]
        };
        self.put(&mut map, &config("stepSize"), book.step_size());
        self.put(&mut map, &config("stepPrice"), book.step_price());
        self.put(
            &mut map,
            &queue("nextMatchSeq"),
            book.next_match_seq().into(),
        );
        let dirty = book
            .levels()
            .filter(|(_, l)| !l.segments.is_empty())
            .count();
        self.put(&mut map, &queue("dirtyLevelCount"), dirty as u64);
        // The dirty heap lists each of those levels, by the match sequence of its head segment.
        let keys = |tail: &[Step<'static>]| [&queue("dirtyHeadHeap")[..], tail].concat();
        self.put(
            &mut map,
            &keys(&[Step::Member("keys"), Step::Length]),
            dirty as u64,
        );
        let pending = book.levels().filter(|(_, l)| !l.segments.is_empty());
        for (index, (tick, level)) in pending.enumerate() {
            let key = (u64::from(level.segments[0].match_seq) << 24) | u64::from(tick);
            let path = keys(&[Step::Member("keys"), Step::Element(index as u64)]);
            self.put(&mut map, &path, key);
        }

        let mut bitmaps: BTreeMap<(u32, bool), u128> = BTreeMap::new();
        for (id, order) in book.orders() {
            *bitmaps
                .entry((id.owner(), id.side() == Side::Sell))
                .or_default() |= 1 << id.slot();
            for (name, value) in [
                ("sizeSteps", u64::from(order.size_steps)),
                ("filledSteps", order.filled_steps.into()),
                ("feeBps", u64::from(order.fee_ppm as u16)),
                ("tick", order.tick.into()),
                ("seqId", order.seq_id.into()),
                ("claimedStepsPlusOne", u64::from(order.claimed) + 1),
                ("flags", 0x40 | u64::from(order.reduce_only)),
            ] {
                self.put(&mut map, &metadata(id, name), value);
            }
        }
        for ((user, sell), bitmap) in bitmaps {
            let name = if sell { "sellBitmap" } else { "buyBitmap" };
            let path = [
                Step::Member("orderById"),
                Step::Member("openOrdersByUserId"),
                key(user.into()),
                Step::Member(name),
            ];
            // The test orders use low slots only.
            self.put(&mut map, &path, bitmap as u64);
        }

        for (tick, level) in book.levels() {
            let at = |tail: &[Step<'static>]| [&tick_level(tick)[..], tail].concat();
            self.put(
                &mut map,
                &at(&[Step::Member("orderIds"), Step::Length]),
                level.entries.len() as u64,
            );
            for (index, id) in level.entries.iter().enumerate() {
                self.put(
                    &mut map,
                    &at(&[Step::Member("orderIds"), Step::Element(index as u64)]),
                    *id,
                );
            }
            let live = level.entries.iter().filter(|id| **id != 0).count();
            for (name, value) in [
                ("liveOrders", live as u64),
                ("totalClaimableSteps", level.claimable),
                ("totalSettledSteps", level.settled),
                ("segmentHead", level.segment_head.into()),
                (
                    "segmentTail",
                    u64::from(level.segment_head) + level.segments.len() as u64,
                ),
                ("segmentOffset", level.segment_offset.into()),
            ] {
                self.put(&mut map, &at(&[Step::Member(name)]), value);
            }
            for (n, segment) in level.segments.iter().enumerate() {
                let index = u64::from(level.segment_head) + n as u64;
                // The funding snapshots of the test segments are small and non-negative.
                for (name, value) in [
                    ("sizeSteps", u64::from(segment.size_steps)),
                    ("matchSeq", segment.match_seq.into()),
                    (
                        "fundingSnapshotX128",
                        u64::try_from(segment.funding).unwrap(),
                    ),
                    (
                        "takerFeeBps",
                        u64::from(segment.taker_fee_ppm.unwrap() as u16),
                    ),
                ] {
                    let path = at(&[
                        Step::Member("fillSegmentByIndex"),
                        key(index),
                        Step::Member(name),
                    ]);
                    self.put(&mut map, &path, value);
                }
            }
        }
        map
    }
}

fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}
fn tick_level(tick: u32) -> [Step<'static>; 3] {
    [
        Step::Member("queue"),
        Step::Member("tickLevel"),
        key(tick.into()),
    ]
}
fn metadata(id: RestingOrderId, name: &'static str) -> [Step<'static>; 4] {
    [
        Step::Member("orderById"),
        Step::Member("metadataByOrderId"),
        key(id.0),
        Step::Member(name),
    ]
}

const fn id(user: u64, side: Side, slot: u64) -> RestingOrderId {
    RestingOrderId((slot << 33) | (user << 1) | side as u64)
}
const A: RestingOrderId = id(1, Side::Sell, 0);
const B: RestingOrderId = id(2, Side::Sell, 0);
const A2: RestingOrderId = id(1, Side::Sell, 1);
const D: RestingOrderId = id(2, Side::Buy, 0);

/// Two users, three orders over two ticks, one tombstone, one pending segment.
fn small_book() -> Book {
    let mut book = Book::new(1_000_000_000_000_000, 10_000_000_000_000, 41);
    book.rest(A, 5, 1, 100, -30, false).unwrap();
    book.rest(B, 3, 0, 100, 20, false).unwrap();
    book.rest(A2, 4, 0, 100, 10, true).unwrap();
    book.rest(D, 9, 0, 90, 0, false).unwrap();
    book.cancel(B).unwrap();
    let match_seq = book.take(100, 6, 77).unwrap();
    book.set_taker_fee(100, match_seq, -15).unwrap();
    book
}

#[test]
fn import_round_trips_a_small_book() {
    let (f, book) = (Fixture::new(), small_book());
    assert_eq!(book.level(100).unwrap().entries, vec![A.0, 0, A2.0]);
    let imported = f.import(&mut f.write(&book, 3)).unwrap();
    assert_eq!(imported, book);
}

#[test]
fn import_round_trips_a_partly_settled_book() {
    let (f, mut book) = (Fixture::new(), small_book());
    // A's four queued steps are claimed and finalized; the segment stays with two steps left for A2.
    let next = book.next_chunk().unwrap().unwrap();
    book.settle_chunk(next).unwrap();
    book.settlement_progressed(1, 0).unwrap();
    let level = book.level(100).unwrap();
    assert_eq!((level.settled, level.segment_offset), (4, 4));
    assert_eq!(f.import(&mut f.write(&book, 2)).unwrap(), book);
}

#[test]
fn import_reads_the_grid_and_match_seq() {
    let (f, empty) = (Fixture::new(), Book::new(5, 7, 42));
    let imported = f.import(&mut f.write(&empty, 10)).unwrap();
    assert_eq!(
        (
            imported.step_size(),
            imported.step_price(),
            imported.next_match_seq()
        ),
        (5, 7, 42)
    );
    assert_eq!(imported, empty);
}

#[test]
fn raw_zero_claimed_is_zero() {
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    f.put(&mut map, &metadata(A, "claimedStepsPlusOne"), 0);
    assert_eq!(f.import(&mut map).unwrap().order(A).unwrap().claimed, 0);

    f.put(
        &mut map,
        &metadata(A, "claimedStepsPlusOne"),
        u64::from(u32::MAX),
    );
    let error = f.import(&mut map).unwrap_err().to_string();
    assert!(error.contains("claimedStepsPlusOne"), "{error}");
}

#[test]
fn legacy_entry_fails_the_import() {
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    // The entry stays in `orderIds`; its metadata and its slot bit are gone.
    f.put(&mut map, &metadata(A2, "sizeSteps"), 0);
    let bitmap = [
        Step::Member("orderById"),
        Step::Member("openOrdersByUserId"),
        key(1),
        Step::Member("sellBitmap"),
    ];
    f.put(&mut map, &bitmap, 1);
    let error = f.import(&mut map).unwrap_err().to_string();
    assert!(error.contains("legacy entry"), "{error}");
    assert!(
        error.contains("tick 100") && error.contains("index 2"),
        "{error}"
    );

    // A slot bit whose metadata is gone is a different inconsistency, and also fails.
    let mut map = f.write(&book, 3);
    f.put(&mut map, &metadata(A2, "sizeSteps"), 0);
    let error = f.import(&mut map).unwrap_err().to_string();
    assert!(error.contains("slot bit and no metadata"), "{error}");
}

#[test]
fn entry_without_a_slot_bit_is_still_imported() {
    // The FIFO comes from `orderIds`, not from the bitmaps: an order only the array names is read too.
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    let path = [
        Step::Member("orderById"),
        Step::Member("openOrdersByUserId"),
        key(2),
        Step::Member("buyBitmap"),
    ];
    f.put(&mut map, &path, 0);
    // D's level is then found through no bitmap, so D is not imported: the book differs from storage.
    assert_ne!(f.import(&mut map).unwrap(), book);

    let mut map = f.write(&book, 3);
    let path = [
        Step::Member("orderById"),
        Step::Member("openOrdersByUserId"),
        key(1),
        Step::Member("sellBitmap"),
    ];
    // A2's bit is cleared; its level is still found through A.
    f.put(&mut map, &path, 1);
    assert_eq!(f.import(&mut map).unwrap(), book);
}

#[test]
fn dirty_count_mismatch_fails_the_import() {
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    let heap = |tail: &[Step<'static>]| {
        [
            &[Step::Member("queue"), Step::Member("dirtyHeadHeap")][..],
            tail,
        ]
        .concat()
    };
    f.put(
        &mut map,
        &[Step::Member("queue"), Step::Member("dirtyLevelCount")],
        2,
    );
    // The count and the heap that holds the ticks must agree.
    let error = f.import(&mut map).unwrap_err().to_string();
    assert!(
        error.contains("dirtyLevelCount is 2 and its heap lists 1"),
        "{error}"
    );
    // A heap that lists a tick with no pending segment agrees with the count and not with the levels.
    f.put(&mut map, &heap(&[Step::Member("keys"), Step::Length]), 2);
    f.put(
        &mut map,
        &heap(&[Step::Member("keys"), Step::Element(1)]),
        (9 << 24) | 90,
    );
    let error = f.import(&mut map).unwrap_err().to_string();
    assert!(
        error.contains("dirtyLevelCount 2") && error.contains("found 1"),
        "{error}"
    );
}

#[test]
fn a_dirty_level_with_no_live_order_is_found_through_the_heap() {
    // A is settled away and A2 cancelled: level 100 keeps its pending segment and has no live order, so no
    // user's bitmap leads to it, and only the dirty heap lists it.
    let f = Fixture::new();
    let mut book = Book::new(1_000_000_000_000_000, 10_000_000_000_000, 41);
    let level = Level {
        entries: vec![0, 0],
        claimable: 4,
        settled: 4,
        segment_head: 0,
        segment_offset: 0,
        segments: [Segment {
            size_steps: 4,
            match_seq: 41,
            funding: 77,
            taker_fee_ppm: Some(-15),
        }]
        .into(),
    };
    book.seed_level(100, level, &[]).unwrap();
    // No bitmap names an order at all.
    let mut map = f.write(&book, 2);
    assert_eq!(f.import(&mut map).unwrap(), book);
}

#[test]
fn users_beyond_the_registry_count_are_not_scanned() {
    let (f, book) = (Fixture::new(), small_book());
    // Only user 1 is scanned: D's level (user 2) is not found, and B's old slot is irrelevant.
    let imported = f.import(&mut f.write(&book, 1)).unwrap();
    assert_eq!(imported.level(90), None);
    assert_eq!(imported.level(100), book.level(100));
}

/// Opt-in: needs the network. `cargo test -p risex-import --test import -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls the archive RPC"]
async fn rpc_storage_batches_in_hundreds() {
    let url = "https://archive.rpc.risechain.com".parse().unwrap();
    let mut storage = RpcStorage::new(url, BlockId::number(26_708_333));
    let slots: Vec<U256> = (0..250).map(U256::from).collect();
    let words = storage.words(OM, &slots).unwrap();
    assert_eq!(words.len(), 250);
    assert_eq!(storage.requests(), 3);
}

// The oracle and the resting gaps.

const ORACLE: Address = address!("00000000000000000000000000000000000000a7");
const STORK: Address = address!("00000000000000000000000000000000000000a8");
const INDEX_ID: B256 = B256::repeat_byte(1);
const MARK_ID: B256 = B256::repeat_byte(2);
const NS: u64 = 1_000_000_000;

fn e18(n: u64) -> U256 {
    U256::from(n) * U256::from(10u64.pow(18))
}

impl Fixture {
    /// Writes `value` into the member at `path` of `namespace` in `contract`.
    fn set(
        &self,
        map: &mut MapStorage,
        contract: Address,
        namespace: &str,
        path: &[Step<'_>],
        value: U256,
    ) {
        let at = locate(&self.roots, &self.layout, namespace, path).unwrap();
        let word = map.0.entry((contract, at.slot)).or_default();
        *word |= value << (8 * usize::from(at.byte_offset));
    }

    /// Market 1 bound to feed slots 1 (index, 100) and 2 (external mark, 100.2), both stamped 850 s by
    /// Stork; impact prices 99 and 102, premium EMA +1: the mark at block time 1000 is 100.5.
    fn oracle(&self) -> MapStorage {
        let mut map = MapStorage(BTreeMap::new());
        let mut market = |part, member, value: U256| {
            let path = [
                Step::Member("markets"),
                Step::Index(1),
                Step::Member(part),
                Step::Member(member),
            ];
            self.set(&mut map, ORACLE, PERPS_ORACLE, &path, value);
        };
        market("price", "impactBidPrice", e18(99));
        market("price", "impactAskPrice", e18(102));
        market("price", "externalIndexFeedSlot", U256::from(1));
        market("price", "externalMarkFeedSlot", U256::from(2));
        market("ema", "premiumEma", e18(1));
        for (slot, id, value) in [
            (1, INDEX_ID, e18(100)),
            (2, MARK_ID, e18(1002) / U256::from(10)),
        ] {
            self.feed(&mut map, slot, "priceId", U256::from_be_bytes(id.0));
            map.0.insert(
                (STORK, stork_slot(id)),
                (value << 64) | U256::from(850 * NS),
            );
        }
        map
    }

    fn feed(&self, map: &mut MapStorage, slot: u64, member: &str, value: U256) {
        let path = [
            Step::Member("feeds"),
            Step::Index(slot),
            Step::Member(member),
        ];
        self.set(map, ORACLE, FEEDS, &path, value);
    }
}

/// Stork keeps a feed's latest value in a mapping at slot 3.
fn stork_slot(id: B256) -> U256 {
    let mut preimage = [0u8; 64];
    preimage[..32].copy_from_slice(&id.0);
    preimage[63] = 3;
    U256::from_be_bytes(alloy::primitives::keccak256(preimage).0)
}

#[test]
fn oracle_import_reads_market_and_feeds() {
    let f = Fixture::new();
    let mut map = f.oracle();
    f.feed(&mut map, 1, "fallbackPrice", e18(98));
    f.feed(&mut map, 1, "fallbackTimestampNs", U256::from(990 * NS));
    f.feed(&mut map, 1, "maxAgeSeconds", U256::from(200));
    f.feed(&mut map, 2, "fallbackOnly", U256::from(1));

    let oracle = import_oracle(&mut map, &f.ctx(), ORACLE, STORK, 2).unwrap();
    let market = oracle.market(1).unwrap();
    assert_eq!(
        (market.index_feed, market.mark_feed),
        (Some(INDEX_ID), Some(MARK_ID))
    );
    assert_eq!(market.premium_ema, 10i128.pow(18));
    let index = oracle.feed(&INDEX_ID).unwrap();
    assert_eq!(index.stork_value.into_raw(), e18(100));
    assert_eq!(index.stork_timestamp_ns, 850 * NS);
    assert_eq!(
        (index.fallback_price, index.fallback_timestamp_ns),
        (e18(98), 990 * NS)
    );
    assert_eq!(
        (index.max_age_secs, index.halted, index.fallback_only),
        (200, false, false)
    );
    assert!(oracle.feed(&MARK_ID).unwrap().fallback_only);
    // Market 2 has no words: imported, unbound, no mark.
    assert_eq!(oracle.market(2).unwrap().index_feed, None);
    assert_eq!(oracle.prices(2, 1000), None);

    // Without the fallback-only flag the mark is the median of the fixture's prices.
    let oracle = import_oracle(&mut f.oracle(), &f.ctx(), ORACLE, STORK, 1).unwrap();
    let prices = oracle.prices(1, 1000).unwrap();
    assert_eq!(prices.mark, e18(1005) / U256::from(10));
    assert_eq!(prices.index, e18(100));
    assert!(oracle.market(2).is_none());
}

#[test]
fn halted_feed_imports_as_halted() {
    let f = Fixture::new();
    let mut map = f.oracle();
    f.feed(&mut map, 1, "halted", U256::from(1));
    let oracle = import_oracle(&mut map, &f.ctx(), ORACLE, STORK, 1).unwrap();
    assert!(oracle.feed(&INDEX_ID).unwrap().halted);
    assert_eq!(oracle.prices(1, 1000), None);
}

/// v0.1.31: a delisted market's `price.delisted` bit. Its prices are then the stored impact bid, with no feed
/// read: here the feeds are halted.
#[test]
fn import_reads_the_delisted_flag() {
    let f = Fixture::new();
    let mut map = f.oracle();
    let path = [
        Step::Member("markets"),
        Step::Index(1),
        Step::Member("price"),
        Step::Member("delisted"),
    ];
    f.set(&mut map, ORACLE, PERPS_ORACLE, &path, U256::from(1));
    f.feed(&mut map, 1, "halted", U256::from(1));
    let oracle = import_oracle(&mut map, &f.ctx(), ORACLE, STORK, 1).unwrap();
    assert!(oracle.market(1).unwrap().delisted);
    let prices = oracle.prices(1, 1000).unwrap();
    assert_eq!(
        (prices.index, prices.mark, prices.bid, prices.ask),
        (e18(99), e18(99), e18(99), e18(99))
    );
    let live = import_oracle(&mut f.oracle(), &f.ctx(), ORACLE, STORK, 1).unwrap();
    assert!(!live.market(1).unwrap().delisted);
}

/// v0.1.32: a halted market's `tradingHalted` bit. Its prices are read as before.
#[test]
fn import_reads_the_trading_halt() {
    let f = Fixture::new();
    let mut map = f.oracle();
    let live = import_oracle(&mut map, &f.ctx(), ORACLE, STORK, 1).unwrap();
    assert!(!live.trading_halted(1));
    let path = [
        Step::Member("markets"),
        Step::Index(1),
        Step::Member("price"),
        Step::Member("tradingHalted"),
    ];
    f.set(&mut map, ORACLE, PERPS_ORACLE, &path, U256::from(1));
    let halted = import_oracle(&mut map, &f.ctx(), ORACLE, STORK, 1).unwrap();
    assert!(halted.trading_halted(1));
    assert_eq!(halted.prices(1, 1000), live.prices(1, 1000));
}

#[test]
fn negative_stork_value_imports_signed() {
    let f = Fixture::new();
    let mut map = f.oracle();
    // int192 -1 in the high 192 bits, timestamp 7 in the low 64.
    map.0.insert(
        (STORK, stork_slot(INDEX_ID)),
        (U256::MAX << 64) | U256::from(7),
    );
    let oracle = import_oracle(&mut map, &f.ctx(), ORACLE, STORK, 1).unwrap();
    let feed = oracle.feed(&INDEX_ID).unwrap();
    assert_eq!(feed.stork_value, alloy::primitives::I256::MINUS_ONE);
    assert_eq!(feed.stork_timestamp_ns, 7);
}

#[test]
fn gaps_import_skips_zero_slots() {
    let f = Fixture::new();
    let mut map = MapStorage(BTreeMap::new());
    let users = locate(
        &f.roots,
        &f.layout,
        REGISTRY,
        &[Step::Member("s_currentUserId")],
    )
    .unwrap();
    map.0.insert((AR, users.slot), U256::from(3));
    let gap = |market: u16, user: u64, member| {
        [
            Step::Member("tradingAccountByMarketId"),
            key(market.into()),
            key(user),
            Step::Member("restingGaps"),
            Step::Member(member),
        ]
    };
    f.set(
        &mut map,
        PM,
        TRADING_ACCOUNT,
        &gap(M, 2, "bid"),
        U256::from(5),
    );
    f.set(
        &mut map,
        PM,
        TRADING_ACCOUNT,
        &gap(M, 2, "ask"),
        U256::from(7),
    );
    // Another market's gap, and a user past the counter, are not this market's.
    f.set(
        &mut map,
        PM,
        TRADING_ACCOUNT,
        &gap(M + 1, 1, "bid"),
        U256::from(9),
    );
    f.set(
        &mut map,
        PM,
        TRADING_ACCOUNT,
        &gap(M, 4, "bid"),
        U256::from(9),
    );

    let gaps = import_gaps(&mut map, &f.slots(), M, 3).unwrap();
    assert_eq!(gaps, [(2, risex_state::gaps::Gaps { bid: 5, ask: 7 })]);
    // The bid is the low half of the word.
    let at = locate(&f.roots, &f.layout, TRADING_ACCOUNT, &gap(M, 2, "bid")).unwrap();
    assert_eq!(
        map.0[&(PM, at.slot)],
        (U256::from(7) << 128) | U256::from(5)
    );
}

/// Opt-in: needs the network. `cargo test -p risex-import --test import -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls the archive RPC"]
async fn mainnet_oracle_and_gaps_import_agree_with_the_views() {
    use alloy::{
        eips::BlockNumberOrTag,
        primitives::Bytes,
        providers::{Provider, RootProvider},
        sol_types::SolCall,
    };
    alloy::sol! {
        struct PerpsPrices { uint256 indexPrice; uint256 markPrice; uint256 impactBidPrice; uint256 impactAskPrice; }
        function getPerpsPrices(uint16 marketId) external view returns (PerpsPrices memory);
    }
    const BLOCK: u64 = 26_812_400;
    // `RISEX_RPC` overrides the archive node, for when it is down and another node still has the block.
    let url = std::env::var("RISEX_RPC")
        .unwrap_or_else(|_| "https://archive.rpc.risechain.com".to_owned());
    let url: url::Url = url.parse().unwrap();
    let emitters = risex_config::Emitters::load(FsPath::new(common::MAINNET_TOML)).unwrap();
    let address = |name| emitters.address(name).unwrap();
    let (oracle, stork) = (address("oracle"), address("stork"));
    let f = Fixture::new();
    let ctx = ImportCtx {
        account_registry: address("account_registry"),
        ..f.ctx()
    };

    let provider = RootProvider::<alloy::network::Ethereum>::new_http(url.clone());
    let block = provider
        .get_block_by_number(BlockNumberOrTag::Number(BLOCK))
        .await
        .unwrap()
        .unwrap();
    let call = serde_json::json!({
        "to": oracle,
        "data": Bytes::from(getPerpsPricesCall { marketId: M }.abi_encode()),
    });
    let data: Bytes = provider
        .raw_request("eth_call".into(), (call, BlockNumberOrTag::Number(BLOCK)))
        .await
        .unwrap();
    let view = getPerpsPricesCall::abi_decode_returns(&data).unwrap();

    let mut storage = RpcStorage::new(url, BlockId::number(BLOCK));
    let imported = import_oracle(&mut storage, &ctx, oracle, stork, M).unwrap();
    let prices = imported.prices(M, block.header.timestamp).unwrap();
    assert_eq!(
        (prices.index, prices.mark, prices.bid, prices.ask),
        (
            view.indexPrice,
            view.markPrice,
            view.impactBidPrice,
            view.impactAskPrice
        )
    );

    // M§4.1: user 2400 keeps a bid gap with no order on the book.
    let users = user_count(&mut storage, &ctx).unwrap();
    let slots = Slots {
        perps_manager: address("perps_manager"),
        ..f.slots()
    };
    let gaps = import_gaps(&mut storage, &slots, M, users).unwrap();
    let (_, of_2400) = gaps.iter().find(|(user, _)| *user == 2400).unwrap();
    assert_eq!(of_2400.bid, 1_924_585_085_587_971_880);
}

/// A level's length no contract allows is a layout read from the wrong slots: the book fails with why, and the
/// import does not build the array of billions of paths it would take to read it.
#[test]
fn a_level_longer_than_the_contract_allows_fails_its_book_naming_the_layout() {
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    let at = [
        Step::Member("queue"),
        Step::Member("tickLevel"),
        key(100),
        Step::Member("orderIds"),
        Step::Length,
    ];
    f.put(&mut map, &at, 1 << 40);
    let error = format!("{:#}", f.import(&mut map).unwrap_err());
    assert!(
        error.contains("market 1 tick 100") && error.contains("disagree"),
        "{error}"
    );
}

/// The same storage names the same order when several have no metadata: the lowest id.
#[test]
fn several_orders_without_metadata_name_the_lowest_id() {
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    f.put(&mut map, &metadata(A2, "sizeSteps"), 0);
    f.put(&mut map, &metadata(D, "sizeSteps"), 0);
    let lowest = format!("{:#x}", A2.0.min(D.0));
    // The map order differs from one import to the next: the first order found is the lowest one in 1 try of 2^40.
    for _ in 0..40 {
        let error = f.import(&mut map).unwrap_err().to_string();
        assert!(error.contains(&lowest), "{error}");
    }
}

/// Two words of one level that no deployment holds apart: a segment head and tail further than any level has
/// pending. The import fails the book, and does not ask for the millions of segments between them.
#[test]
fn a_level_with_more_pending_segments_than_a_level_holds_fails_its_book() {
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    let at = [&tick_level(100)[..], &[Step::Member("segmentTail")]].concat();
    f.put(&mut map, &at, 1 << 21);
    let error = format!("{:#}", f.import(&mut map).unwrap_err());
    assert!(
        error.contains("market 1 tick 100") && error.contains("pending segments"),
        "{error}"
    );
}

/// The dirty heap's positions are 16 bits wide: a length past 65,535 is a word read from the wrong slot, and the
/// book fails before the import asks for its keys.
#[test]
fn a_dirty_heap_longer_than_the_contract_allows_fails_its_book() {
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    let at = [
        Step::Member("queue"),
        Step::Member("dirtyHeadHeap"),
        Step::Member("keys"),
        Step::Length,
    ];
    f.put(&mut map, &at, 70_000);
    let error = format!("{:#}", f.import(&mut map).unwrap_err());
    assert!(
        error.contains("the dirty heap claims 70000 ticks"),
        "{error}"
    );
}

/// `replay --markets 3 3` asks for a market twice: each copy is read, and neither fails for the other.
#[test]
fn a_market_listed_twice_is_read_twice() {
    let (f, book) = (Fixture::new(), small_book());
    let mut map = f.write(&book, 3);
    let headers = book_headers(&mut map, &f.ctx(), &[M, M]).unwrap();
    let books = import_books(&mut map, &f.ctx(), 3, &headers).unwrap();
    assert_eq!(books.len(), 2);
    for (market, imported) in books {
        assert_eq!((market, imported.unwrap()), (M, book.clone()));
    }
}

/// A registry that has assigned no id is an import of empty books, and reads no bitmap.
#[test]
fn a_registry_with_no_user_imports_empty_books() {
    let (f, empty) = (Fixture::new(), Book::new(5, 7, 42));
    assert_eq!(f.import(&mut f.write(&empty, 0)).unwrap(), empty);
}
