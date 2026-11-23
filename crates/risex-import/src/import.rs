//! One market's order book read out of raw storage at one block (Q§5.2).
//!
//! Enumeration starts from the users: every user id up to the registry's counter, its two slot bitmaps, each
//! order's metadata and tick, then each tick's level. A level's FIFO is its `orderIds` array, not the
//! bitmaps, so an entry no bitmap names is still read. What the mirror does not port fails the import:
//! an entry without metadata (a legacy entry) and the sentinel claimed counter.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    time::Duration,
};

use alloy::{
    eips::BlockNumberOrTag,
    primitives::{Address, B256, I256, U256, keccak256},
    providers::{Provider, RootProvider},
    rpc::client::BatchRequest,
};
use eyre::{WrapErr, bail, ensure, eyre};
use futures_util::{StreamExt, TryStreamExt, future::try_join_all, stream};
use risex_config::Emitters;
use risex_state::{
    book::{Book, Level, Order, Segment},
    gaps::Gaps,
    ids::RestingOrderId,
    oracle::Oracle,
};
use tracing::{info, warn};
use url::Url;

use risex_layout::{
    layout::Layout,
    locate::{Location, Step, extract, locate},
    roots::Roots,
};

use crate::{
    ns::{ACCOUNT_REGISTRY, FEEDS, MARKET_BOOK, PERPS_ORACLE, TRADING_ACCOUNT, key, signed},
    reader::{self, OVERRIDE_CHUNK, OVERRIDE_CONCURRENT, OVERRIDE_FLOOR, Outcome},
};

/// The mapping slot of Stork's latest value per feed id (M§2.9): the word is
/// `quantizedValue << 64 | timestampNs`.
const STORK_VALUES_SLOT: u8 = 3;

/// `eth_getStorageAt` calls sent as one JSON-RPC batch.
const BATCH: usize = 100;
/// Batches in flight at once. A book is tens of thousands of slots, most of them user bitmaps. The archive
/// node answers a batch in about two seconds whatever the load, so throughput is this over two per second
/// (measured 2026-11-12 at 8, 32 and 64).
const CONCURRENT_BATCHES: usize = 32;
/// A batch the node has not answered in this long has failed, and is tried again. The HTTP client has no
/// timeout of its own: a node that accepts the connection and never answers would otherwise hold the whole
/// import, and a service's start, for good. A batch takes about two seconds.
pub const BATCH_TIMEOUT: Duration = Duration::from_secs(60);
/// A read of fewer slots than this goes by batches even on [`Route::Override`]: that many slots are one wave
/// of batches, one round trip, and an override call and its spot check are two.
const OVERRIDE_MIN: usize = BATCH * CONCURRENT_BATCHES;

/// Runs `call` again, up to three more times with a growing pause, when it fails: a replay is thousands of
/// requests and the archive node resets a connection now and then.
pub async fn retry<T, F, Fut>(mut call: F) -> eyre::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = eyre::Result<T>>,
{
    let mut failures = 0;
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(e) if failures == 3 => return Err(e),
            Err(_) => {
                failures += 1;
                tokio::time::sleep(Duration::from_millis(500 * failures)).await;
            }
        }
    }
}

/// Reads storage words. The importer never sees the network.
pub trait Storage {
    /// The words at `slots` of `contract`, in the same order.
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>>;
}

/// `eth_getStorageAt` at one block number, in JSON-RPC batches of 100.
///
/// The trait is synchronous, so each batch blocks the calling thread: use it from a multi-threaded tokio
/// runtime only.
#[derive(Debug)]
pub struct RpcStorage {
    provider: RootProvider,
    block: u64,
    requests: u32,
    batch_timeout: Duration,
    route: Route,
    chunk: usize,
    announced: bool,
}

/// How [`RpcStorage`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Through `eth_call` with a code override (`reader.rs`): tens of thousands of slots a call. A node that
    /// rejects it gets smaller calls, and then [`Route::Batches`].
    Override,
    /// `eth_getStorageAt` in JSON-RPC batches of 100, the route that needs nothing of the node.
    Batches,
}

impl RpcStorage {
    /// Storage of the chain behind `rpc` as of the end of `block`, read through [`Route::Override`].
    pub fn new(rpc: Url, block: u64) -> Self {
        Self {
            provider: RootProvider::<alloy::network::Ethereum>::new_http(rpc),
            block,
            requests: 0,
            batch_timeout: BATCH_TIMEOUT,
            route: Route::Override,
            chunk: OVERRIDE_CHUNK,
            announced: false,
        }
    }

    /// The same, reading by `route`.
    #[must_use]
    pub const fn with_route(mut self, route: Route) -> Self {
        self.route = route;
        self
    }

    /// The route in use now: [`Route::Batches`] after the node has rejected overrides.
    pub const fn route(&self) -> Route {
        self.route
    }

    /// Slots an override call carries now: [`OVERRIDE_CHUNK`], or fewer after the node rejected a call.
    pub const fn chunk(&self) -> usize {
        self.chunk
    }

    /// The same, with a batch given up on after `timeout` instead of [`BATCH_TIMEOUT`].
    #[must_use]
    pub const fn with_batch_timeout(mut self, timeout: Duration) -> Self {
        self.batch_timeout = timeout;
        self
    }

    /// HTTP requests sent so far.
    pub const fn requests(&self) -> u32 {
        self.requests
    }
}

impl Storage for RpcStorage {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        while self.route == Route::Override && slots.len() >= OVERRIDE_MIN {
            if !self.announced {
                self.announced = true;
                info!(
                    chunk = self.chunk,
                    "reading storage through eth_call overrides"
                );
            }
            // Spread over the calls in flight, but not below one wave of batches a call.
            let wave = self
                .chunk
                .min(slots.len().div_ceil(OVERRIDE_CONCURRENT).max(OVERRIDE_MIN));
            let (provider, block, sizing) =
                (&self.provider, self.block, (wave, self.batch_timeout));
            let read = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current()
                    .block_on(reader::read_words(provider, contract, block, slots, sizing))
            })
            .wrap_err_with(|| format!("storage of {contract} at block {block}"))?;
            match read {
                Outcome::Read(read) => {
                    self.requests += read.requests;
                    return Ok(read.words);
                }
                Outcome::Rejected(message) if wave > OVERRIDE_FLOOR => {
                    self.chunk = (wave / 2).max(OVERRIDE_FLOOR);
                    info!(chunk = self.chunk, %message, "the node rejected an override read: trying fewer slots a call");
                }
                Outcome::Rejected(message) => {
                    warn!(%message, "the node rejects eth_call overrides: reading storage by batches");
                    self.route = Route::Batches;
                }
            }
        }
        self.words_by_batches(contract, slots)
    }
}

impl RpcStorage {
    /// The words by `eth_getStorageAt` in batches of [`BATCH`], [`CONCURRENT_BATCHES`] at a time.
    fn words_by_batches(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        let block = BlockNumberOrTag::Number(self.block);
        let (provider, limit) = (&self.provider, self.batch_timeout);
        // `buffered` keeps the batches, and so the words, in slot order.
        let batches = stream::iter(slots.chunks(BATCH))
            .map(|chunk| {
                retry(move || async move {
                    let read = async {
                        let mut batch = BatchRequest::new(provider.client());
                        let calls = chunk
                            .iter()
                            .map(|slot| {
                                batch.add_call::<_, U256>(
                                    "eth_getStorageAt",
                                    &(contract, slot, block),
                                )
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        batch.send().await?;
                        eyre::Ok(try_join_all(calls).await?)
                    };
                    tokio::time::timeout(limit, read)
                        .await
                        .wrap_err_with(|| format!("no answer within {limit:?}"))?
                })
            })
            .buffered(CONCURRENT_BATCHES)
            .try_collect::<Vec<_>>();
        let fetched =
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(batches))
                .wrap_err_with(|| format!("storage of {contract} at block {}", self.block))?;
        self.requests += fetched.len() as u32;
        Ok(fetched.into_iter().flatten().collect())
    }
}

/// A fixed map, for tests and for reading a recorded pre-state. A slot it does not hold reads as zero.
#[derive(Debug, Default)]
pub struct MapStorage(pub BTreeMap<(Address, U256), U256>);

impl Storage for MapStorage {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        Ok(slots
            .iter()
            .map(|slot| self.0.get(&(contract, *slot)).copied().unwrap_or_default())
            .collect())
    }
}

/// Where the books live.
#[derive(Debug, Clone, Copy)]
pub struct ImportCtx<'a> {
    /// Namespace roots.
    pub roots: &'a Roots,
    /// Storage layout.
    pub layout: &'a Layout,
    /// The contract holding the books.
    pub orders_manager: Address,
    /// The protocol whose books are read.
    pub perps_manager: Address,
    /// The contract holding the user id counter.
    pub account_registry: Address,
}

/// Locates members of one market's book and caches the words read for them.
struct Reader<'a, S> {
    storage: &'a mut S,
    ctx: &'a ImportCtx<'a>,
    market: u16,
    words: HashMap<U256, U256>,
}

impl<S: Storage> Reader<'_, S> {
    /// Where a member of this market's book lives in the orders manager.
    fn at(&self, path: &[Step<'_>]) -> eyre::Result<Location> {
        let head = [
            Step::Scope(self.ctx.perps_manager),
            Step::Member("bookByMarketId"),
            key(self.market.into()),
        ];
        locate(
            self.ctx.roots,
            self.ctx.layout,
            MARKET_BOOK,
            &[&head[..], path].concat(),
        )
        .ok_or_else(|| eyre!("the layout has no order-book member at {path:?}"))
    }

    /// Reads the slots of `at` that are not cached yet.
    fn load(&mut self, at: &[Location]) -> eyre::Result<()> {
        let slots: Vec<U256> = at
            .iter()
            .map(|at| at.slot)
            .filter(|slot| !self.words.contains_key(slot))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let words = self.storage.words(self.ctx.orders_manager, &slots)?;
        ensure!(
            words.len() == slots.len(),
            "asked for {} storage words, got {}",
            slots.len(),
            words.len()
        );
        self.words.extend(slots.into_iter().zip(words));
        Ok(())
    }

    /// A loaded member's value.
    fn value(&self, at: &Location) -> eyre::Result<U256> {
        let word = self
            .words
            .get(&at.slot)
            .ok_or_else(|| eyre!("slot {:#x} was not loaded", at.slot))?;
        Ok(extract(*word, at))
    }

    /// Loads `paths` and returns their values in order.
    fn read(&mut self, paths: &[Vec<Step<'_>>]) -> eyre::Result<Vec<U256>> {
        let at = paths
            .iter()
            .map(|path| self.at(path))
            .collect::<eyre::Result<Vec<_>>>()?;
        self.load(&at)?;
        at.iter().map(|at| self.value(at)).collect()
    }

    /// The metadata of each id as an [`Order`]. An id without metadata comes back with `size_steps == 0`.
    fn orders(&mut self, ids: &[u64]) -> eyre::Result<Vec<Order>> {
        const FIELDS: [&str; 7] = [
            "sizeSteps",
            "filledSteps",
            "feeBps",
            "tick",
            "seqId",
            "claimedStepsPlusOne",
            "flags",
        ];
        let paths: Vec<Vec<Step<'_>>> = ids
            .iter()
            .flat_map(|id| {
                FIELDS.map(|name| {
                    vec![
                        Step::Member("orderById"),
                        Step::Member("metadataByOrderId"),
                        key(*id),
                        Step::Member(name),
                    ]
                })
            })
            .collect();
        let values = self.read(&paths)?;
        ids.iter()
            .zip(values.chunks_exact(FIELDS.len()))
            .map(|(id, v)| {
                // Raw 0 is an order older than the plus-one encoding with nothing claimed (Q§1.5).
                let claimed = match v[5].to::<u32>() {
                    u32::MAX => bail!(
                        "order {id:#x} of market {} has the sentinel claimedStepsPlusOne: not handled",
                        self.market
                    ),
                    raw => raw.saturating_sub(1),
                };
                Ok(Order {
                    size_steps: v[0].to(),
                    filled_steps: v[1].to(),
                    fee_ppm: signed(v[2], 2) as i16,
                    tick: v[3].to(),
                    seq_id: v[4].to(),
                    claimed,
                    reduce_only: v[6].bit(0),
                })
            })
            .collect()
    }
}

/// The book of one market as storage holds it.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn import_book(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    market: u16,
) -> eyre::Result<Book> {
    let users_at = locate(
        ctx.roots,
        ctx.layout,
        ACCOUNT_REGISTRY,
        &[Step::Member("s_currentUserId")],
    )
    .ok_or_else(|| eyre!("the layout has no user id counter"))?;
    let users = storage.words(ctx.account_registry, &[users_at.slot])?;
    let users: u32 = extract(*users.first().ok_or_else(|| eyre!("no word"))?, &users_at).to();

    let mut reader = Reader {
        storage,
        ctx,
        market,
        words: HashMap::new(),
    };
    let queue = |name| vec![Step::Member("queue"), Step::Member(name)];
    let config = |name| {
        vec![
            Step::Member("queue"),
            Step::Member("config"),
            Step::Member(name),
        ]
    };
    let header = reader.read(&[
        config("stepSize"),
        config("stepPrice"),
        queue("nextMatchSeq"),
        queue("dirtyLevelCount"),
    ])?;
    let mut book = Book::new(header[0].to(), header[1].to(), header[2].to());
    let dirty: u32 = header[3].to();

    // Every slot a user holds on either side.
    let bitmaps: Vec<Vec<Step<'_>>> = (1..=users)
        .flat_map(|user| {
            ["buyBitmap", "sellBitmap"].map(|name| {
                vec![
                    Step::Member("orderById"),
                    Step::Member("openOrdersByUserId"),
                    key(user.into()),
                    Step::Member(name),
                ]
            })
        })
        .collect();
    let bitmaps = reader.read(&bitmaps)?;
    let mut ids = Vec::new();
    for (user, sides) in (1..=u64::from(users)).zip(bitmaps.chunks_exact(2)) {
        for (side, bitmap) in sides.iter().enumerate() {
            let bitmap: u128 = bitmap.to();
            ids.extend(
                (0..128u64)
                    .filter(|slot| bitmap >> slot & 1 == 1)
                    .map(|slot| (slot << 33) | (user << 1) | side as u64),
            );
        }
    }
    let mut orders: HashMap<u64, Order> = ids.iter().copied().zip(reader.orders(&ids)?).collect();
    if let Some((id, _)) = orders.iter().find(|(_, order)| order.size_steps == 0) {
        bail!("market {market}: order {id:#x} has a slot bit and no metadata");
    }

    // The levels those orders rest at: counters first, then the entries and segments they announce.
    let ticks: BTreeSet<u32> = orders.values().map(|order| order.tick).collect();
    let level_at = |tick: u32, tail: &[Step<'static>]| {
        let head = [
            Step::Member("queue"),
            Step::Member("tickLevel"),
            key(tick.into()),
        ];
        [&head[..], tail].concat()
    };
    const COUNTERS: [&str; 5] = [
        "totalClaimableSteps",
        "totalSettledSteps",
        "segmentHead",
        "segmentTail",
        "segmentOffset",
    ];
    let counters: Vec<Vec<Step<'_>>> = ticks
        .iter()
        .flat_map(|tick| {
            let mut paths = vec![level_at(*tick, &[Step::Member("orderIds"), Step::Length])];
            paths.extend(COUNTERS.map(|name| level_at(*tick, &[Step::Member(name)])));
            paths
        })
        .collect();
    let counters = reader.read(&counters)?;

    const SEGMENT: [&str; 4] = [
        "sizeSteps",
        "matchSeq",
        "fundingSnapshotX128",
        "takerFeeBps",
    ];
    let mut contents = Vec::new();
    for (tick, c) in ticks.iter().zip(counters.chunks_exact(1 + COUNTERS.len())) {
        let (length, head, tail): (u64, u32, u32) = (c[0].to(), c[3].to(), c[4].to());
        ensure!(
            head <= tail,
            "market {market} tick {tick}: segmentHead {head} is past segmentTail {tail}"
        );
        contents.extend(
            (0..length).map(|i| level_at(*tick, &[Step::Member("orderIds"), Step::Element(i)])),
        );
        for index in head..tail {
            contents.extend(SEGMENT.map(|name| {
                level_at(
                    *tick,
                    &[
                        Step::Member("fillSegmentByIndex"),
                        key(index.into()),
                        Step::Member(name),
                    ],
                )
            }));
        }
    }
    let contents = reader.read(&contents)?;

    let mut contents = contents.into_iter();
    let mut levels = Vec::with_capacity(ticks.len());
    for (tick, c) in ticks.iter().zip(counters.chunks_exact(1 + COUNTERS.len())) {
        let (length, head, tail): (usize, u32, u32) = (c[0].to(), c[3].to(), c[4].to());
        let entries: Vec<u64> = contents.by_ref().take(length).map(|id| id.to()).collect();
        let segments = (head..tail)
            .map(|_| {
                let v: Vec<U256> = contents.by_ref().take(SEGMENT.len()).collect();
                Segment {
                    size_steps: v[0].to(),
                    match_seq: v[1].to(),
                    funding: signed(v[2], 16),
                    taker_fee_ppm: Some(signed(v[3], 2) as i16),
                }
            })
            .collect();
        levels.push((
            *tick,
            Level {
                entries,
                claimable: c[1].to(),
                settled: c[2].to(),
                segment_head: head,
                segment_offset: c[5].to(),
                segments,
            },
        ));
    }

    // Entries no bitmap named: the array decides what is queued.
    let unnamed: Vec<u64> = levels
        .iter()
        .flat_map(|(_, level)| &level.entries)
        .copied()
        .filter(|id| *id != 0 && !orders.contains_key(id))
        .collect();
    let read = reader.orders(&unnamed)?;
    orders.extend(unnamed.into_iter().zip(read));

    let found = levels
        .iter()
        .filter(|(_, level)| !level.segments.is_empty())
        .count();
    for (tick, level) in levels {
        let queued: Vec<(RestingOrderId, Order)> = level
            .entries
            .iter()
            .filter(|id| **id != 0)
            .filter_map(|id| Some((RestingOrderId(*id), *orders.get(id)?)))
            .collect();
        // An entry whose metadata is gone is reported here as a legacy entry, with its tick and index.
        book.seed_level(tick, level, &queued)
            .map_err(|e| eyre!("market {market}: {e}"))?;
    }
    if let Some(id) = ids
        .iter()
        .find(|id| book.order(RestingOrderId(**id)).is_none())
    {
        bail!("market {market}: order {id:#x} has a slot bit and no entry in its level's queue");
    }
    // A level with pending segments and no live order is found through no bitmap (Q§5.2 flag 2).
    ensure!(
        found == dirty as usize,
        "market {market}: dirtyLevelCount {dirty} in storage, found {found} levels with pending segments"
    );
    Ok(book)
}

/// The values of the members at `paths` of `namespace` in `contract`, in order, each slot read once.
pub(crate) fn members(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    contract: Address,
    namespace: &str,
    paths: &[Vec<Step<'_>>],
) -> eyre::Result<Vec<U256>> {
    let at = paths
        .iter()
        .map(|path| {
            locate(ctx.roots, ctx.layout, namespace, path)
                .ok_or_else(|| eyre!("the layout has no {namespace} member at {path:?}"))
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    let slots: Vec<U256> = at
        .iter()
        .map(|at| at.slot)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let words = storage.words(contract, &slots)?;
    ensure!(
        words.len() == slots.len(),
        "asked for {} storage words, got {}",
        slots.len(),
        words.len()
    );
    let words: HashMap<U256, U256> = slots.into_iter().zip(words).collect();
    Ok(at.iter().map(|at| extract(words[&at.slot], at)).collect())
}

/// The user id counter of the registry: every assigned id is at most this.
pub(crate) fn user_count(storage: &mut impl Storage, ctx: &ImportCtx<'_>) -> eyre::Result<u32> {
    let path = vec![Step::Member("s_currentUserId")];
    let users = members(
        storage,
        ctx,
        ctx.account_registry,
        ACCOUNT_REGISTRY,
        &[path],
    )?;
    Ok(users[0].to())
}

/// The highest market id the oracle has state for (`maxMarketId`).
pub fn oracle_market_count(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    oracle: Address,
) -> eyre::Result<u16> {
    let path = vec![Step::Member("maxMarketId")];
    Ok(members(storage, ctx, oracle, PERPS_ORACLE, &[path])?[0].to())
}

/// The oracle's inputs of the mark as storage holds them (M§2.1, M§6.1): the two words of each market
/// `1..=markets`, the price id and policy word of each feed a market is bound to, and Stork's word for
/// that id. A feed's freshness limit is its own `maxAgeSeconds`, not the market's cached read limit.
pub fn import_oracle(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    oracle: Address,
    stork: Address,
    markets: u16,
) -> eyre::Result<Oracle> {
    const MARKET: [(&str, &str); 5] = [
        ("price", "impactBidPrice"),
        ("price", "impactAskPrice"),
        ("price", "externalIndexFeedSlot"),
        ("price", "externalMarkFeedSlot"),
        ("ema", "premiumEma"),
    ];
    const FEED: [&str; 6] = [
        "priceId",
        "fallbackPrice",
        "fallbackTimestampNs",
        "halted",
        "maxAgeSeconds",
        "fallbackOnly",
    ];
    let paths: Vec<Vec<Step<'_>>> = (1..=markets)
        .flat_map(|market| {
            MARKET.map(|(part, member)| {
                vec![
                    Step::Member("markets"),
                    Step::Index(market.into()),
                    Step::Member(part),
                    Step::Member(member),
                ]
            })
        })
        .collect();
    let values = members(storage, ctx, oracle, PERPS_ORACLE, &paths)?;

    let mut result = Oracle::default();
    // Feed slot to price id; slot 0 means "not bound".
    let mut feeds: BTreeMap<u64, B256> = BTreeMap::new();
    let mut bindings = Vec::with_capacity(usize::from(markets));
    for (market, v) in (1..=markets).zip(values.chunks_exact(MARKET.len())) {
        let state = result.market_mut(market);
        state.impact_bid = v[0];
        state.impact_ask = v[1];
        // An int96 on chain.
        state.premium_ema = signed(v[4], 12);
        let (index, mark): (u64, u64) = (v[2].to(), v[3].to());
        feeds.extend(
            [index, mark]
                .into_iter()
                .filter(|slot| *slot != 0)
                .map(|slot| (slot, B256::ZERO)),
        );
        bindings.push((market, index, mark));
    }

    let slots: Vec<u64> = feeds.keys().copied().collect();
    let paths: Vec<Vec<Step<'_>>> = slots
        .iter()
        .flat_map(|slot| {
            FEED.map(|member| {
                vec![
                    Step::Member("feeds"),
                    Step::Index(*slot),
                    Step::Member(member),
                ]
            })
        })
        .collect();
    let values = members(storage, ctx, oracle, FEEDS, &paths)?;
    for (slot, v) in slots.iter().zip(values.chunks_exact(FEED.len())) {
        let id = B256::from(v[0]);
        feeds.insert(*slot, id);
        let feed = result.feed_mut(id);
        feed.fallback_price = v[1];
        feed.fallback_timestamp_ns = v[2].to();
        feed.halted = !v[3].is_zero();
        feed.max_age_secs = v[4].to();
        feed.fallback_only = !v[5].is_zero();
    }
    let ids: Vec<B256> = feeds.values().copied().collect();
    let stork_slots: Vec<U256> = ids
        .iter()
        .map(|id| {
            let mut preimage = [0u8; 64];
            preimage[..32].copy_from_slice(&id.0);
            preimage[63] = STORK_VALUES_SLOT;
            U256::from_be_bytes(keccak256(preimage).0)
        })
        .collect();
    let words = storage.words(stork, &stork_slots)?;
    ensure!(
        words.len() == ids.len(),
        "asked for {} Stork words, got {}",
        ids.len(),
        words.len()
    );
    for (id, word) in ids.into_iter().zip(words) {
        let feed = result.feed_mut(id);
        feed.stork_timestamp_ns = word.as_limbs()[0];
        // The high 192 bits are an int192: an arithmetic shift keeps its sign.
        feed.stork_value = I256::from_raw(word).asr(64);
    }
    for (market, index, mark) in bindings {
        let state = result.market_mut(market);
        state.index_feed = feeds.get(&index).copied();
        state.mark_feed = feeds.get(&mark).copied();
    }
    Ok(result)
}

/// The non-zero `restingGaps` of users `1..=s_currentUserId` in one market (M§4.1). A gap outlives the
/// orders it was written for, so every trading account is read, not only those with an order.
pub fn import_gaps(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    market: u16,
) -> eyre::Result<Vec<(u32, Gaps)>> {
    let users = user_count(storage, ctx)?;
    let paths: Vec<Vec<Step<'_>>> = (1..=users)
        .flat_map(|user| {
            ["bid", "ask"].map(|side| {
                vec![
                    Step::Member("tradingAccountByMarketId"),
                    key(market.into()),
                    key(user.into()),
                    Step::Member("restingGaps"),
                    Step::Member(side),
                ]
            })
        })
        .collect();
    let values = members(storage, ctx, ctx.perps_manager, TRADING_ACCOUNT, &paths)?;
    Ok((1..=users)
        .zip(values.chunks_exact(2))
        .map(|(user, v)| {
            (
                user,
                Gaps {
                    bid: v[0].to(),
                    ask: v[1].to(),
                },
            )
        })
        .filter(|(_, gaps)| *gaps != Gaps::default())
        .collect())
}

/// The three addresses an import reads from, by their names in the config.
pub fn import_addresses(emitters: &Emitters) -> eyre::Result<(Address, Address, Address)> {
    let contracts = emitters.contracts()?;
    Ok((
        contracts.orders_manager,
        contracts.perps_manager,
        contracts.account_registry,
    ))
}
