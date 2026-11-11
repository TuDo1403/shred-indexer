//! One market's order book read out of raw storage at one block (Q§5.2).
//!
//! Enumeration starts from the users: every user id up to the registry's counter, its two slot bitmaps, each
//! order's metadata and tick, then each tick's level. A level's FIFO is its `orderIds` array, not the
//! bitmaps, so an entry no bitmap names is still read. What the mirror does not port fails the import:
//! an entry without metadata (a legacy entry) and the sentinel claimed counter.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    time::{Duration, Instant},
};

use alloy::{
    eips::BlockNumberOrTag,
    primitives::{Address, B256, U256},
    providers::{Provider, RootProvider},
    rpc::client::BatchRequest,
};
use eyre::{WrapErr, bail, ensure, eyre};
use futures_util::{StreamExt, TryStreamExt, future::try_join_all, stream};
use risex_indexer::config::Emitters;
use risex_state::{
    book::{Book, Level, Order, Segment},
    ids::RestingOrderId,
};
use url::Url;

use crate::{
    layout::Layout,
    locate::{Location, Step, extract, locate},
    resolve::Roots,
    verify::signed,
};

const MARKET_BOOK: &str = "risex.storage.orderbook.MarketBook";
const ACCOUNT_REGISTRY: &str = "risex.storage.shared.account.AccountRegistry";

/// `eth_getStorageAt` calls sent as one JSON-RPC batch.
const BATCH: usize = 100;
/// Batches in flight at once. A book is tens of thousands of slots, most of them user bitmaps.
const CONCURRENT_BATCHES: usize = 8;

/// Runs `call` again, up to three more times with a growing pause, when it fails: a replay is thousands of
/// requests and the archive node resets a connection now and then.
pub(crate) async fn retry<T, F, Fut>(mut call: F) -> eyre::Result<T>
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
}

impl RpcStorage {
    /// Storage of the chain behind `rpc` as of the end of `block`.
    pub fn new(rpc: Url, block: u64) -> Self {
        Self {
            provider: RootProvider::<alloy::network::Ethereum>::new_http(rpc),
            block,
            requests: 0,
        }
    }

    /// HTTP requests sent so far.
    pub const fn requests(&self) -> u32 {
        self.requests
    }
}

impl Storage for RpcStorage {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        let block = BlockNumberOrTag::Number(self.block);
        let provider = &self.provider;
        // `buffered` keeps the batches, and so the words, in slot order.
        let batches = stream::iter(slots.chunks(BATCH))
            .map(|chunk| {
                retry(move || async move {
                    let mut batch = BatchRequest::new(provider.client());
                    let calls = chunk
                        .iter()
                        .map(|slot| {
                            batch.add_call::<_, U256>("eth_getStorageAt", &(contract, slot, block))
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    batch.send().await?;
                    Ok(try_join_all(calls).await?)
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

fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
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

/// Arguments of the `import-book` command.
#[derive(Debug, clap::Args)]
pub struct ImportArgs {
    /// Config file listing the tracked contracts.
    #[arg(long)]
    pub config: PathBuf,
    /// Storage roots file (`audit/roots.toml`).
    #[arg(long)]
    pub roots: PathBuf,
    /// Storage layout file (`audit/layout/layout.json`).
    #[arg(long)]
    pub layout: PathBuf,
    /// JSON-RPC endpoint with historical state.
    #[arg(long)]
    pub rpc: Url,
    /// Block whose end state is read.
    #[arg(long)]
    pub block: u64,
    /// Markets to import.
    #[arg(long = "market", required = true)]
    pub markets: Vec<u16>,
}

/// The three addresses an import reads from, by their names in the config.
pub fn import_addresses(emitters: &Emitters) -> eyre::Result<(Address, Address, Address)> {
    let address = |name: &str| {
        emitters
            .address(name)
            .ok_or_else(|| eyre!("config has no `{name}` emitter"))
    };
    Ok((
        address("orders_manager")?,
        address("perps_manager")?,
        address("account_registry")?,
    ))
}

/// Runs the `import-book` command: imports each market and prints what it holds.
pub fn run(args: &ImportArgs) -> eyre::Result<()> {
    let emitters = Emitters::load(&args.config)?;
    let (roots, layout) = (Roots::load(&args.roots)?, Layout::load(&args.layout)?);
    let (orders_manager, perps_manager, account_registry) = import_addresses(&emitters)?;
    let ctx = ImportCtx {
        roots: &roots,
        layout: &layout,
        orders_manager,
        perps_manager,
        account_registry,
    };
    for market in &args.markets {
        let started = Instant::now();
        let mut storage = RpcStorage::new(args.rpc.clone(), args.block);
        let book = import_book(&mut storage, &ctx, *market)?;
        let (levels, entries, segments) = book.levels().fold((0, 0, 0), |(l, e, s), (_, level)| {
            (l + 1, e + level.entries.len(), s + level.segments.len())
        });
        println!(
            "market {market} block {}: step size {} step price {} levels {levels} entries {entries} orders {} \
             pending segments {segments} next match seq {} requests {} in {:.1?}",
            args.block,
            book.step_size(),
            book.step_price(),
            book.orders().count(),
            book.next_match_seq(),
            storage.requests(),
            started.elapsed()
        );
    }
    Ok(())
}
