//! The order books of many markets read out of raw storage at one block (Q§5.2), a round of reads across all of
//! them at a time.
//!
//! Enumeration starts from the users: every user id up to the registry's counter, its two slot bitmaps, each
//! order's metadata and tick, then each tick's level. A level's FIFO is its `orderIds` array, not the bitmaps,
//! so an entry no bitmap names is still read. A level with pending segments and no live order is in no bitmap:
//! the dirty-tick heap lists it. What the mirror does not port fails the book: an entry without metadata (a
//! legacy entry) and the sentinel claimed counter. All the books are in the orders manager, so each round is
//! one read for every market that is still being read; a market whose book fails leaves the rounds, and the
//! others go on.

use std::collections::{BTreeSet, HashMap};

use alloy::primitives::U256;
use eyre::{bail, ensure, eyre};
use risex_layout::{
    decode::signed,
    locate::Step,
    ns::{MARKET_BOOK, key},
};
use risex_state::{
    book::{Book, Level, Order, Segment},
    ids::RestingOrderId,
};

use crate::import::{CHUNK, ImportCtx, Storage, members, narrow};

/// The most orders a level holds: the contract's `MAX_SEQ_ID`. A longer `orderIds` array is a layout that does not
/// match the deployment.
const MAX_LEVEL_ENTRIES: u64 = 32_768;
/// The most segments one level may have pending. A taker adds one a visit and settlement retires them, so a level
/// holds a handful; a head and a tail further apart than this are two words read from the wrong slots.
const MAX_PENDING_SEGMENTS: u32 = 1 << 20;
/// The most ticks the dirty heap holds: its positions are 16 bits wide (`HeapPositionOverflow`).
const MAX_DIRTY_TICKS: u64 = u16::MAX as u64;

/// The words of a book's header that are read for every market before the books are: its grid, the counters
/// and the length of its dirty-tick heap.
#[derive(Debug, Clone, Copy)]
pub struct BookHeader {
    /// The market.
    pub(crate) market: u16,
    /// The book's step size.
    pub(crate) step_size: U256,
    /// The book's step price.
    pub(crate) step_price: U256,
    next_match_seq: U256,
    dirty: U256,
    heap: U256,
}

/// The path of a member of one market's book, `tail` below `bookByMarketId[market]`.
fn book_path<'a>(ctx: &ImportCtx<'_>, market: u16, tail: &[Step<'a>]) -> Vec<Step<'a>> {
    let head = [
        Step::Scope(ctx.perps_manager),
        Step::Member("bookByMarketId"),
        key(market.into()),
    ];
    [&head[..], tail].concat()
}

/// The values of the members at `paths` of the books, which all live in the orders manager.
fn book_members<'a, P: AsRef<[Step<'a>]>>(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    paths: impl IntoIterator<Item = P>,
) -> eyre::Result<Vec<U256>> {
    members(storage, ctx, ctx.orders_manager, MARKET_BOOK, paths)
}

/// The header words of the books of `markets`, in one read.
pub fn book_headers(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    markets: &[u16],
) -> eyre::Result<Vec<BookHeader>> {
    const TAILS: [&[Step<'static>]; 5] = [
        &[
            Step::Member("queue"),
            Step::Member("config"),
            Step::Member("stepSize"),
        ],
        &[
            Step::Member("queue"),
            Step::Member("config"),
            Step::Member("stepPrice"),
        ],
        &[Step::Member("queue"), Step::Member("nextMatchSeq")],
        &[Step::Member("queue"), Step::Member("dirtyLevelCount")],
        &[
            Step::Member("queue"),
            Step::Member("dirtyHeadHeap"),
            Step::Member("keys"),
            Step::Length,
        ],
    ];
    let paths = markets
        .iter()
        .flat_map(|market| TAILS.map(|tail| book_path(ctx, *market, tail)));
    let values = book_members(storage, ctx, paths)?;
    Ok(markets
        .iter()
        .zip(values.chunks_exact(TAILS.len()))
        .map(|(market, v)| BookHeader {
            market: *market,
            step_size: v[0],
            step_price: v[1],
            next_match_seq: v[2],
            dirty: v[3],
            heap: v[4],
        })
        .collect())
}

/// A level's counters as read, before its entries and segments are.
struct Counters {
    tick: u32,
    /// The length of `orderIds`.
    entries: usize,
    head: u32,
    tail: u32,
    claimable: u64,
    settled: u64,
    offset: u32,
}

/// The members of a level that are counters: `orderIds`' length first, then these.
const COUNTERS: [&str; 5] = [
    "totalClaimableSteps",
    "totalSettledSteps",
    "segmentHead",
    "segmentTail",
    "segmentOffset",
];
/// The members of a pending segment.
const SEGMENT: [&str; 4] = [
    "sizeSteps",
    "matchSeq",
    "fundingSnapshotX128",
    "takerFeeBps",
];

impl Counters {
    /// The counters of the level at `tick` from the values of `orderIds` length and the `COUNTERS`.
    fn read(market: u16, tick: u32, c: &[U256]) -> eyre::Result<Self> {
        let what = |name: &str| format!("market {market} tick {tick}'s {name}");
        let entries: u64 = narrow(c[0], what("orderIds length"))?;
        ensure!(
            entries <= MAX_LEVEL_ENTRIES,
            "market {market} tick {tick}: {entries} entries, over the {MAX_LEVEL_ENTRIES} a level holds: the layout and the deployment disagree"
        );
        let (head, tail): (u32, u32) = (
            narrow(c[3], what("segmentHead"))?,
            narrow(c[4], what("segmentTail"))?,
        );
        ensure!(
            head <= tail,
            "market {market} tick {tick}: segmentHead {head} is past segmentTail {tail}"
        );
        ensure!(
            tail - head <= MAX_PENDING_SEGMENTS,
            "market {market} tick {tick}: {} pending segments: the layout and the deployment disagree",
            tail - head
        );
        Ok(Self {
            tick,
            entries: entries as usize,
            head,
            tail,
            claimable: narrow(c[1], what("totalClaimableSteps"))?,
            settled: narrow(c[2], what("totalSettledSteps"))?,
            offset: narrow(c[5], what("segmentOffset"))?,
        })
    }

    /// The paths of the level's counters, and of its entries and pending segments.
    fn counter_paths<'a>(ctx: &ImportCtx<'_>, market: u16, tick: u32) -> Vec<Vec<Step<'a>>> {
        let at = |tail: &[Step<'a>]| level_path(ctx, market, tick, tail);
        let mut paths = vec![at(&[Step::Member("orderIds"), Step::Length])];
        paths.extend(COUNTERS.map(|name| at(&[Step::Member(name)])));
        paths
    }

    fn content_paths<'a>(&self, ctx: &ImportCtx<'_>, market: u16) -> Vec<Vec<Step<'a>>> {
        let at = |tail: &[Step<'a>]| level_path(ctx, market, self.tick, tail);
        let entries =
            (0..self.entries as u64).map(|i| at(&[Step::Member("orderIds"), Step::Element(i)]));
        let segments = (self.head..self.tail).flat_map(|index| {
            SEGMENT.map(|name| {
                at(&[
                    Step::Member("fillSegmentByIndex"),
                    key(index.into()),
                    Step::Member(name),
                ])
            })
        });
        entries.chain(segments).collect()
    }

    /// The level from the values of its `content_paths`.
    fn level(&self, market: u16, values: &[U256]) -> eyre::Result<Level> {
        let (entries, segments) = values.split_at(self.entries);
        let what = |name: &str| format!("market {market} tick {}'s {name}", self.tick);
        let entries = entries
            .iter()
            .map(|id| narrow(*id, what("orderIds entry")))
            .collect::<eyre::Result<Vec<u64>>>()?;
        let segments = segments
            .chunks_exact(SEGMENT.len())
            .map(|v| {
                Ok(Segment {
                    size_steps: narrow(v[0], what("segment sizeSteps"))?,
                    match_seq: narrow(v[1], what("segment matchSeq"))?,
                    funding: signed(v[2], 16),
                    taker_fee_ppm: Some(signed(v[3], 2) as i16),
                })
            })
            .collect::<eyre::Result<_>>()?;
        Ok(Level {
            entries,
            claimable: self.claimable,
            settled: self.settled,
            segment_head: self.head,
            segment_offset: self.offset,
            segments,
        })
    }
}

/// What is known of one market's book between rounds.
struct Run {
    /// The position of the market's header in the list that was asked for.
    at: usize,
    market: u16,
    book: Book,
    /// `dirtyLevelCount`, which is also the length of the dirty heap (`begin` checks it).
    dirty: u32,
    /// The orders the bitmaps name, and the metadata read for them.
    ids: Vec<u64>,
    orders: HashMap<u64, Order>,
    /// The levels to read: those orders' ticks and the dirty heap's.
    ticks: BTreeSet<u32>,
    counters: Vec<Counters>,
    levels: Vec<(u32, Level)>,
}

impl Run {
    /// The entries of the levels that no bitmap named and whose metadata is not read yet.
    fn unnamed(&self) -> Vec<u64> {
        self.levels
            .iter()
            .flat_map(|(_, level)| &level.entries)
            .copied()
            .filter(|id| *id != 0 && !self.orders.contains_key(id))
            .collect()
    }

    /// The book once every level is read: the levels seeded with the orders they queue, and every check of the
    /// counters made.
    fn finish(mut self) -> eyre::Result<Book> {
        let market = self.market;
        // The levels with pending segments are the dirty ones: those the heap lists, and those with a live order.
        let found = self
            .levels
            .iter()
            .filter(|(_, level)| !level.segments.is_empty())
            .count();
        for (tick, level) in self.levels {
            let queued: Vec<(RestingOrderId, Order)> = level
                .entries
                .iter()
                .filter(|id| **id != 0)
                .filter_map(|id| Some((RestingOrderId(*id), *self.orders.get(id)?)))
                .collect();
            // An entry whose metadata is gone is reported here as a legacy entry, with its tick and index.
            self.book
                .seed_level(tick, level, &queued)
                .map_err(|e| eyre!("market {market}: {e}"))?;
        }
        if let Some(id) = self
            .ids
            .iter()
            .find(|id| self.book.order(RestingOrderId(**id)).is_none())
        {
            bail!(
                "market {market}: order {id:#x} has a slot bit and no entry in its level's queue"
            );
        }
        ensure!(
            found == self.dirty as usize,
            "market {market}: dirtyLevelCount {} in storage, found {found} levels with pending segments",
            self.dirty
        );
        Ok(self.book)
    }
}

/// Starts the run of one market: its book on its grid, and the counters it must come to.
fn begin(at: usize, header: &BookHeader) -> eyre::Result<Run> {
    let market = header.market;
    let what = |name: &str| format!("market {market}'s book {name}");
    let book = Book::new(
        narrow(header.step_size, what("stepSize"))?,
        narrow(header.step_price, what("stepPrice"))?,
        narrow(header.next_match_seq, what("nextMatchSeq"))?,
    );
    let dirty: u32 = narrow(header.dirty, what("dirtyLevelCount"))?;
    let heap: u64 = narrow(header.heap, what("dirty heap length"))?;
    ensure!(
        heap <= MAX_DIRTY_TICKS,
        "market {market}: the dirty heap claims {heap} ticks: the layout and the deployment disagree"
    );
    ensure!(
        u64::from(dirty) == heap,
        "market {market}: dirtyLevelCount is {dirty} and its heap lists {heap} ticks"
    );
    Ok(Run {
        at,
        market,
        book,
        dirty,
        ids: Vec::new(),
        orders: HashMap::new(),
        ticks: BTreeSet::new(),
        counters: Vec::new(),
        levels: Vec::new(),
    })
}

/// The paths of the metadata of each of `ids` in `market`.
fn order_paths<'a>(ctx: &ImportCtx<'_>, market: u16, ids: &[u64]) -> Vec<Vec<Step<'a>>> {
    const FIELDS: [&str; 7] = [
        "sizeSteps",
        "filledSteps",
        "feeBps",
        "tick",
        "seqId",
        "claimedStepsPlusOne",
        "flags",
    ];
    ids.iter()
        .flat_map(|id| {
            FIELDS.map(|name| {
                let tail = [
                    Step::Member("orderById"),
                    Step::Member("metadataByOrderId"),
                    key(*id),
                    Step::Member(name),
                ];
                book_path(ctx, market, &tail)
            })
        })
        .collect()
}

/// The [`Order`] of each of `ids` from its metadata `values`. An id without metadata comes back with
/// `size_steps == 0`.
fn decode_orders(market: u16, ids: &[u64], values: &[U256]) -> eyre::Result<Vec<Order>> {
    ids.iter()
        .zip(values.chunks_exact(7))
        .map(|(id, v)| {
            let what = |name: &str| format!("market {market} order {id:#x}'s {name}");
            // Raw 0 is an order older than the plus-one encoding with nothing claimed (Q§1.5).
            let claimed = match narrow::<u32>(v[5], what("claimedStepsPlusOne"))? {
                u32::MAX => bail!(
                    "order {id:#x} of market {market} has the sentinel claimedStepsPlusOne: not handled"
                ),
                raw => raw.saturating_sub(1),
            };
            Ok(Order {
                size_steps: narrow(v[0], what("sizeSteps"))?,
                filled_steps: narrow(v[1], what("filledSteps"))?,
                fee_ppm: signed(v[2], 2) as i16,
                tick: narrow(v[3], what("tick"))?,
                seq_id: narrow(v[4], what("seqId"))?,
                claimed,
                reduce_only: v[6].bit(0),
            })
        })
        .collect()
}

/// The path of a member of the level at `tick`, `tail` below it.
fn level_path<'a>(ctx: &ImportCtx<'_>, market: u16, tick: u32, tail: &[Step<'a>]) -> Vec<Step<'a>> {
    let head = [
        Step::Member("queue"),
        Step::Member("tickLevel"),
        key(tick.into()),
    ];
    book_path(ctx, market, &[&head[..], tail].concat())
}

/// The outcome of each market asked for, by the position of its header: `None` while it is being read.
type Done = Vec<Option<eyre::Result<Book>>>;

/// One read across the markets still being read, `per_read` of them at a time: `paths` are the members one market's
/// book is asked, and `apply` takes that market's values. A market whose `apply` fails is out of the later rounds,
/// and `done` says why. The read takes the paths as it goes, so only one market's are held at once.
fn round<'a>(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    (runs, done, per_read): (&mut Vec<Run>, &mut Done, usize),
    paths: impl Fn(&Run) -> Vec<Vec<Step<'a>>>,
    apply: impl Fn(&mut Run, &[U256]) -> eyre::Result<()>,
) -> eyre::Result<()> {
    let mut waiting = std::mem::take(runs);
    while !waiting.is_empty() {
        let group: Vec<Run> = waiting.drain(..per_read.min(waiting.len())).collect();
        let mut counts = Vec::with_capacity(group.len());
        let asked = group.iter().flat_map(|run| {
            let asked = paths(run);
            counts.push(asked.len());
            asked
        });
        let values = book_members(storage, ctx, asked)?;
        let mut rest = &values[..];
        for (mut run, count) in group.into_iter().zip(counts) {
            let (mine, after) = rest.split_at(count);
            rest = after;
            match apply(&mut run, mine) {
                Ok(()) => runs.push(run),
                Err(error) => done[run.at] = Some(Err(error)),
            }
        }
    }
    Ok(())
}

/// The paths of every user's two bitmaps in a market, and then of its dirty heap's keys.
fn scan_paths<'a>(ctx: &ImportCtx<'_>, run: &Run, users: u32) -> Vec<Vec<Step<'a>>> {
    let bitmaps = (1..=users).flat_map(|user| {
        ["buyBitmap", "sellBitmap"].map(|side| {
            let tail = [
                Step::Member("orderById"),
                Step::Member("openOrdersByUserId"),
                key(user.into()),
                Step::Member(side),
            ];
            book_path(ctx, run.market, &tail)
        })
    });
    let keys = (0..u64::from(run.dirty)).map(|i| {
        let tail = [
            Step::Member("queue"),
            Step::Member("dirtyHeadHeap"),
            Step::Member("keys"),
            Step::Element(i),
        ];
        book_path(ctx, run.market, &tail)
    });
    bitmaps.chain(keys).collect()
}

/// The ids of the orders one market's bitmaps name, and the ticks of its dirty heap's keys, from the values of its
/// `scan_paths`. Slot `s` of side `side` of a user's bitmaps is the order `s << 33 | user << 1 | side`, and a key is
/// `(matchSeq << 24) | tick`.
fn scan(run: &mut Run, values: &[U256], users: u32) -> eyre::Result<()> {
    let market = run.market;
    let (bitmaps, keys) = values.split_at(2 * users as usize);
    for (user, sides) in (1u64..).zip(bitmaps.chunks_exact(2)) {
        for (side, bitmap) in sides.iter().enumerate() {
            let bitmap: u128 = narrow(*bitmap, format!("market {market} user {user}'s bitmap"))?;
            run.ids.extend(
                (0..128u64)
                    .filter(|slot| bitmap >> slot & 1 == 1)
                    .map(|slot| (slot << 33) | (user << 1) | side as u64),
            );
        }
    }
    for key in keys {
        let key: u64 = narrow(*key, format!("market {market}'s dirty heap key"))?;
        run.ticks.insert((key & 0xff_ffff) as u32);
    }
    Ok(())
}

/// The books of the markets of `headers` as storage holds them: a book for each market whose import holds, and for
/// the others why it failed, in the order of `headers`. A storage error fails every market, and is the outer error.
///
/// `users` is the registry's counter, which the caller has read.
pub fn import_books(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    users: u32,
    headers: &[BookHeader],
) -> eyre::Result<Vec<(u16, eyre::Result<Book>)>> {
    let mut done: Done = headers.iter().map(|_| None).collect();
    let mut runs = Vec::with_capacity(headers.len());
    for (at, header) in headers.iter().enumerate() {
        match begin(at, header) {
            Ok(run) => runs.push(run),
            Err(error) => done[at] = Some(Err(error)),
        }
    }

    // 1. Every slot a user holds on either side, and the dirty heaps' ticks: the round with the most slots, read for
    // as many markets at a time as hold about one `CHUNK` of them. A user's two bitmaps are the halves of one word,
    // so a market's are `users` slots (read once each), not twice that.
    let per_read = (CHUNK / (users as usize).max(1)).max(1);
    round(
        storage,
        ctx,
        (&mut runs, &mut done, per_read),
        |run| scan_paths(ctx, run, users),
        |run, values| scan(run, values, users),
    )?;

    // 2. The metadata of the orders the bitmaps name.
    round(
        storage,
        ctx,
        (&mut runs, &mut done, usize::MAX),
        |run| order_paths(ctx, run.market, &run.ids),
        |run, values| {
            let orders = decode_orders(run.market, &run.ids, values)?;
            run.orders = run.ids.iter().copied().zip(orders).collect();
            // The lowest id, so the same storage names the same order.
            let bare = run.orders.iter().filter(|(_, order)| order.size_steps == 0);
            if let Some(id) = bare.map(|(id, _)| id).min() {
                bail!(
                    "market {}: order {id:#x} has a slot bit and no metadata",
                    run.market
                );
            }
            run.ticks
                .extend(run.orders.values().map(|order| order.tick));
            Ok(())
        },
    )?;

    // 3. The counters of the levels those orders rest at and the heap names.
    round(
        storage,
        ctx,
        (&mut runs, &mut done, usize::MAX),
        |run| {
            run.ticks
                .iter()
                .flat_map(|tick| Counters::counter_paths(ctx, run.market, *tick))
                .collect()
        },
        |run, values| {
            let ticks = run.ticks.iter();
            run.counters = ticks
                .zip(values.chunks_exact(1 + COUNTERS.len()))
                .map(|(tick, c)| Counters::read(run.market, *tick, c))
                .collect::<eyre::Result<_>>()?;
            Ok(())
        },
    )?;

    // 4. The entries and the pending segments those counters announce.
    round(
        storage,
        ctx,
        (&mut runs, &mut done, usize::MAX),
        |run| {
            run.counters
                .iter()
                .flat_map(|counters| counters.content_paths(ctx, run.market))
                .collect()
        },
        |run, values| {
            let mut from = 0;
            for counters in &run.counters {
                let len =
                    counters.entries + SEGMENT.len() * (counters.tail - counters.head) as usize;
                let level = counters.level(run.market, &values[from..from + len])?;
                run.levels.push((counters.tick, level));
                from += len;
            }
            Ok(())
        },
    )?;

    // 5. The metadata of entries no bitmap named: the array decides what is queued.
    round(
        storage,
        ctx,
        (&mut runs, &mut done, usize::MAX),
        |run| order_paths(ctx, run.market, &run.unnamed()),
        |run, values| {
            let unnamed = run.unnamed();
            let read = decode_orders(run.market, &unnamed, values)?;
            run.orders.extend(unnamed.into_iter().zip(read));
            Ok(())
        },
    )?;

    for run in runs {
        let at = run.at;
        done[at] = Some(run.finish());
    }
    let unread = |market| Err(eyre!("market {market}: no book was read"));
    let books = headers.iter().zip(done);
    Ok(books
        .map(|(header, book)| (header.market, book.unwrap_or_else(|| unread(header.market))))
        .collect())
}
