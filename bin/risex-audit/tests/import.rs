//! Importing an order book from raw storage: the inverse of writing one, slot by slot.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use std::{collections::BTreeMap, path::Path as FsPath};

use alloy::primitives::{Address, B256, U256, address};
use common::{LAYOUT_JSON, ROOTS_TOML};
use risex_audit::{
    import::{ImportCtx, MapStorage, RpcStorage, Storage, import_book},
    layout::Layout,
    locate::{Step, locate},
    resolve::Roots,
};
use risex_state::{
    book::Book,
    ids::{RestingOrderId, Side},
};

const MARKET_BOOK: &str = "risex.storage.orderbook.MarketBook";
const REGISTRY: &str = "risex.storage.shared.account.AccountRegistry";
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
        import_book(map, &self.ctx(), M)
    }

    /// Writes `book` as market `M` the way the contract stores it, with user ids up to `users`.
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
    f.put(
        &mut map,
        &[Step::Member("queue"), Step::Member("dirtyLevelCount")],
        2,
    );
    let error = f.import(&mut map).unwrap_err().to_string();
    assert!(
        error.contains("dirtyLevelCount 2") && error.contains("found 1"),
        "{error}"
    );
}

#[test]
fn users_beyond_the_registry_count_are_not_scanned() {
    let (f, book) = (Fixture::new(), small_book());
    // Only user 1 is scanned: D's level (user 2) is not found, and B's old slot is irrelevant.
    let imported = f.import(&mut f.write(&book, 1)).unwrap();
    assert_eq!(imported.level(90), None);
    assert_eq!(imported.level(100), book.level(100));
}

/// Opt-in: needs the network. `cargo test -p risex-audit --test import -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls the archive RPC"]
async fn rpc_storage_batches_in_hundreds() {
    let url = "https://archive.rpc.risechain.com".parse().unwrap();
    let mut storage = RpcStorage::new(url, 26_708_333);
    let slots: Vec<U256> = (0..250).map(U256::from).collect();
    let words = storage.words(OM, &slots).unwrap();
    assert_eq!(words.len(), 250);
    assert_eq!(storage.requests(), 3);
}
