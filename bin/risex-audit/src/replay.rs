//! Proves the order-book mirror, the mark price, the resting gaps and margin against mainnet over a window
//! of recorded blocks.
//!
//! The books and resting gaps of the listed markets and the oracle's inputs of every market are imported
//! from storage at the block before the window. Every recorded transaction is then applied in order, with
//! its block's timestamp: books, oracle and gaps are carried from one transaction to the next, and settled
//! state is verified per transaction as the `verify` command does. At the end the mirrored books, gaps and
//! oracle are compared with a second import, and the projection, the marks and a sample of accounts'
//! margin numbers with the contract's own views.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
};

use alloy::{
    eips::BlockNumberOrTag,
    primitives::{Address, B256, Bytes, U256},
    providers::{Provider, RootProvider},
    sol,
    sol_types::SolCall,
};
use eyre::{WrapErr, eyre};
use futures_util::{StreamExt, TryStreamExt, stream};
use risex_abi::{Event, RisexEventsEvents as Ev, decode};
use risex_indexer::config::{Emitters, load_tokens};
use risex_source::{BlockSource, FileSource, TxLogs};
use risex_state::{
    book::{Book, ProjectedChunk},
    gaps::{GapBook, Gaps},
    ids::{RestingOrderId, Side},
    margin::{Facts, MarketInput, balances, health, market_facts},
    oracle::Oracle,
    position::{MarginMode, Position},
    projection::project,
    sol::{
        FixedPointMathLib::mulWad, LibMarginTotals, LibOrderBookQuote::quoteMakerFill,
        LibTick::toPriceUnchecked,
    },
    state::Contracts,
};
use serde::Serialize;
use serde_json::json;
use url::Url;

use crate::{
    collect::class_of,
    import::{
        ImportCtx, RpcStorage, Storage, import_addresses, import_book, import_gaps, import_oracle,
        oracle_market_count, retry,
    },
    layout::Layout,
    locate::{Step, extract, locate},
    resolve::Roots,
    verify::{
        Carried, VerifyCtx, book_event, fetch_states, names_settled_state, signed, verify_tx,
    },
};

const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
const PERPS_MARKET: &str = "risex.storage.perps.market.PerpsMarket";
const FUNDING_RATE: &str = "risex.storage.perps.market.CompactFundingRate";

/// Accounts whose margin numbers are compared with the views at the end of the window.
const MARGIN_SAMPLE: usize = 200;

/// Transactions traced, and views called, at once.
const CONCURRENT_FETCHES: usize = 8;

sol! {
    struct ProjectedFillChunkV2 {
        uint128 claimSize;
        uint128 claimQuoteAmount;
        uint256 packedOrderContext;
        int128 fundingSnapshotX128;
        int16 feeBps;
        uint8 side;
    }
    function getProjectedFillChunksV2(address protocol, uint16 marketId, uint32 userId)
        external view returns (ProjectedFillChunkV2[] memory chunks);

    struct ViewPosition {
        int128 size;
        int128 quoteAmount;
        int128 lastFundingPayment;
        uint8 leverage;
        uint8 marginMode;
        uint112 isolatedUsdcBalance;
    }
    function getPosition(uint16 marketId, address account) external view returns (ViewPosition memory);

    function getAddress(uint32 userId) external view returns (address);

    struct PerpsPrices {
        uint256 indexPrice;
        uint256 markPrice;
        uint256 impactBidPrice;
        uint256 impactAskPrice;
    }
    function getPerpsPrices(uint16 marketId) external view returns (PerpsPrices memory);

    function getActiveMarkets(address account) external view returns (uint256[] memory);
    function getTotalCrossInitialMargin(address account) external view returns (uint256);
    function getTotalCrossMaintenanceMargin(address account) external view returns (uint256);
    function getTotalCrossUnsettledUsdc(address account) external view returns (int256);
    function getTotalIsolatedMarginUsage(address account) external view returns (uint256);
    function getProjectedRealizedPnlAndFunding(address account)
        external view returns (int256 pnl, int256 funding);
    function getCrossMarginBalance(int256 totalTokenBalanceInUSDC, address account)
        external view returns (int256);
    function getTotalTokenBalanceInUSDC(address account) external view returns (int256);
    function getStoredTotalTokenBalanceInUSDCByUserId(uint32 userId) external view returns (int256);
}

/// One account whose mirrored resting gaps differ from storage, as `(bid, ask)`.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct GapDiff {
    /// The market.
    pub market: u16,
    /// The account.
    pub user: u32,
    /// The mirror's gaps.
    pub mirrored: (u128, u128),
    /// The gaps in storage; zero when storage holds none.
    pub stored: (u128, u128),
}

/// The accounts of one market whose mirrored gaps differ from `stored`, the market's non-zero gaps in
/// storage. An account whose gaps the mirror reports as unknown is not a difference: it was reported when
/// it became unknown.
pub fn diff_gaps(market: u16, mirrored: &GapBook, stored: &[(u32, Gaps)]) -> Vec<GapDiff> {
    let stored: BTreeMap<u32, Gaps> = stored.iter().copied().collect();
    let users: BTreeSet<u32> = mirrored
        .entries()
        .filter(|((m, _), _)| *m == market)
        .map(|((_, user), _)| user)
        .chain(stored.keys().copied())
        .collect();
    users
        .into_iter()
        .filter_map(|user| {
            let held = mirrored.get(market, user)?;
            let in_storage = stored.get(&user).copied().unwrap_or_default();
            (held != in_storage).then_some(GapDiff {
                market,
                user,
                mirrored: (held.bid, held.ask),
                stored: (in_storage.bid, in_storage.ask),
            })
        })
        .collect()
}

/// One part of the mirrored oracle that differs from the oracle imported from storage.
#[derive(Debug, Serialize)]
pub(crate) struct OracleDiff {
    /// `market 3` or `feed 0x…`.
    pub(crate) what: String,
    pub(crate) mirrored: String,
    pub(crate) storage: String,
}

/// Field differences between the mirrored oracle and the imported one, for markets `1..=markets` and the
/// feeds storage binds them to.
pub(crate) fn diff_oracle(mirrored: &Oracle, imported: &Oracle, markets: u16) -> Vec<OracleDiff> {
    let mut out = Vec::new();
    let mut feeds = BTreeSet::new();
    for market in 1..=markets {
        let of = |oracle: &Oracle| oracle.market(market).copied().unwrap_or_default();
        let (a, b) = (of(mirrored), of(imported));
        if a != b {
            out.push(OracleDiff {
                what: format!("market {market}"),
                mirrored: format!("{a:?}"),
                storage: format!("{b:?}"),
            });
        }
        feeds.extend([b.index_feed, b.mark_feed].into_iter().flatten());
    }
    for id in feeds {
        let (a, b) = (mirrored.feed(&id), imported.feed(&id));
        if a != b {
            out.push(OracleDiff {
                what: format!("feed {id}"),
                mirrored: format!("{a:?}"),
                storage: format!("{b:?}"),
            });
        }
    }
    out
}

/// One market's prices at the end of the window: the mirror against `getPerpsPrices`, each as
/// `[index, mark, bid, ask]`. `None` is "no mark": the view reverted.
#[derive(Debug, Serialize)]
struct MarkRow {
    market: u16,
    mirrored: Option<[String; 4]>,
    view: Option<[String; 4]>,
    equal: bool,
}

/// One account's margin numbers at the end of the window, the mirror against the views.
#[derive(Debug, Serialize)]
struct MarginRow {
    block: u64,
    user: u32,
    account: Address,
    /// The account's active markets.
    markets: Vec<u16>,
    /// Why nothing was compared: an input the mirror does not hold.
    skipped: Option<String>,
    /// `[name, mirrored, view]` of each compared number.
    numbers: Vec<[String; 3]>,
    /// The liquidation predicate on the mirrored Cross balance and maintenance margin. No view returns it.
    health: String,
    /// How many of `numbers` differ.
    differing: usize,
}

/// One field on which a mirrored book and the book imported from storage disagree.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct BookDiff {
    /// The market.
    pub market: u16,
    /// The level, or the order's level. 0 for a field of the book itself.
    pub tick: u32,
    /// What inside the level the field belongs to: an order id, `entry 3`, `segment 12`. `None` for a field
    /// of the level or the book.
    pub order: Option<String>,
    /// The field, by its storage name.
    pub field: &'static str,
    /// The mirror's value.
    pub mirrored: String,
    /// The value in storage.
    pub storage: String,
}

/// Field-by-field differences of two books of one market; empty when equal. The book's own fields come
/// first, then the levels by tick, then the orders by id.
pub fn diff_books(market: u16, mirrored: &Book, imported: &Book) -> Vec<BookDiff> {
    let mut out = Vec::new();
    let mut field = |tick, order: Option<String>, field, mirrored: String, storage: String| {
        if mirrored != storage {
            out.push(BookDiff {
                market,
                tick,
                order,
                field,
                mirrored,
                storage,
            });
        }
    };
    let presence = |held: bool| if held { "present" } else { "absent" }.to_owned();
    macro_rules! same {
        ($tick:expr, $order:expr, $name:expr, $a:expr, $b:expr) => {
            field($tick, $order, $name, $a.to_string(), $b.to_string())
        };
    }

    same!(
        0,
        None,
        "config.stepSize",
        mirrored.step_size(),
        imported.step_size()
    );
    same!(
        0,
        None,
        "config.stepPrice",
        mirrored.step_price(),
        imported.step_price()
    );
    same!(
        0,
        None,
        "nextMatchSeq",
        mirrored.next_match_seq(),
        imported.next_match_seq()
    );

    let ticks: BTreeSet<u32> = mirrored
        .levels()
        .chain(imported.levels())
        .map(|(tick, _)| tick)
        .collect();
    for tick in ticks {
        let (Some(a), Some(b)) = (mirrored.level(tick), imported.level(tick)) else {
            let held = |book: &Book| presence(book.level(tick).is_some());
            field(tick, None, "level", held(mirrored), held(imported));
            continue;
        };
        same!(
            tick,
            None,
            "orderIds.length",
            a.entries.len(),
            b.entries.len()
        );
        for (index, (x, y)) in a.entries.iter().zip(&b.entries).enumerate() {
            let entry = Some(format!("entry {index}"));
            field(
                tick,
                entry,
                "orderIds",
                format!("{x:#x}"),
                format!("{y:#x}"),
            );
        }
        same!(tick, None, "totalClaimableSteps", a.claimable, b.claimable);
        same!(tick, None, "totalSettledSteps", a.settled, b.settled);
        same!(tick, None, "segmentHead", a.segment_head, b.segment_head);
        let tail = |level: &risex_state::book::Level| {
            u64::from(level.segment_head) + level.segments.len() as u64
        };
        same!(tick, None, "segmentTail", tail(a), tail(b));
        same!(
            tick,
            None,
            "segmentOffset",
            a.segment_offset,
            b.segment_offset
        );
        for (n, (x, y)) in a.segments.iter().zip(&b.segments).enumerate() {
            let segment = || Some(format!("segment {}", u64::from(a.segment_head) + n as u64));
            same!(
                tick,
                segment(),
                "segment.sizeSteps",
                x.size_steps,
                y.size_steps
            );
            same!(
                tick,
                segment(),
                "segment.matchSeq",
                x.match_seq,
                y.match_seq
            );
            same!(
                tick,
                segment(),
                "segment.fundingSnapshotX128",
                x.funding,
                y.funding
            );
            field(
                tick,
                segment(),
                "segment.takerFeeBps",
                format!("{:?}", x.taker_fee_ppm),
                format!("{:?}", y.taker_fee_ppm),
            );
        }
    }

    let ids: BTreeSet<u64> = mirrored
        .orders()
        .chain(imported.orders())
        .map(|(id, _)| id.0)
        .collect();
    for id in ids {
        let name = || Some(format!("{id:#x}"));
        let (a, b) = (
            mirrored.order(RestingOrderId(id)),
            imported.order(RestingOrderId(id)),
        );
        let (Some(x), Some(y)) = (a, b) else {
            let tick = a.or(b).map_or(0, |order| order.tick);
            field(
                tick,
                name(),
                "order",
                presence(a.is_some()),
                presence(b.is_some()),
            );
            continue;
        };
        same!(x.tick, name(), "sizeSteps", x.size_steps, y.size_steps);
        same!(
            x.tick,
            name(),
            "filledSteps",
            x.filled_steps,
            y.filled_steps
        );
        same!(x.tick, name(), "claimedSteps", x.claimed, y.claimed);
        same!(x.tick, name(), "feeBps", x.fee_ppm, y.fee_ppm);
        same!(x.tick, name(), "tick", x.tick, y.tick);
        same!(x.tick, name(), "seqId", x.seq_id, y.seq_id);
        same!(x.tick, name(), "reduceOnly", x.reduce_only, y.reduce_only);
    }
    out
}

/// A book the reducer dropped: the transaction and the error it reported.
#[derive(Debug, Serialize)]
struct BookFailure {
    tx: B256,
    block: u64,
    market: u16,
    error: String,
}

/// One user's projection in one market, mirror against the contract's views.
#[derive(Debug, Serialize)]
struct ProjectionRow {
    /// The block whose end state was compared.
    block: u64,
    market: u16,
    user: u32,
    /// Chunks the mirror projects.
    chunks: usize,
    /// Chunks `getProjectedFillChunksV2` returned.
    view_chunks: usize,
    chunks_equal: bool,
    /// `None` when neither side has a chunk: the position was not fetched.
    position_equal: Option<bool>,
    /// False for an Isolated position whose resting gaps the mirror does not know: its margin balance was
    /// left out of the comparison.
    exact: bool,
    differences: Vec<String>,
}

/// The counts that decide the `replay` command's exit code.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReplayTotals {
    /// Transactions with a settled-state value that differs from storage.
    pub mismatching: u64,
    /// Transactions with a reducer error or a missing slot.
    pub errors: u64,
    /// Books the reducer dropped.
    pub book_errors: u64,
    /// `OracleData` checkpoints the mirrored mark failed.
    pub mark_errors: u64,
    /// Book fields that differ from storage at the end block.
    pub book_diffs: u64,
    /// Accounts whose gaps differ from storage at the end block.
    pub gap_diffs: u64,
    /// Oracle parts that differ from storage at the end block.
    pub oracle_diffs: u64,
    /// Margin numbers that differ from the views.
    pub margin_differing: u64,
    /// Projections whose chunk list or position differs from the views.
    pub projection_differing: u64,
    /// Markets listed.
    pub markets: u64,
    /// Of those, the ones whose book was held to the end. The book of any other was never compared.
    pub books_held: u64,
}

impl ReplayTotals {
    /// Whether the command exits non-zero.
    pub const fn failed(&self) -> bool {
        self.mismatching != 0
            || self.errors != 0
            || self.book_errors != 0
            || self.mark_errors != 0
            || self.book_diffs != 0
            || self.gap_diffs != 0
            || self.oracle_diffs != 0
            || self.margin_differing != 0
            || self.projection_differing != 0
            || self.books_held < self.markets
    }
}

/// Arguments of the `replay` command.
#[derive(Debug, clap::Args)]
pub struct ReplayArgs {
    /// Config file listing the tracked contracts and token decimals.
    #[arg(long)]
    pub config: PathBuf,
    /// Storage roots file (`audit/roots.toml`).
    #[arg(long)]
    pub roots: PathBuf,
    /// Storage layout file (`audit/layout/layout.json`).
    #[arg(long)]
    pub layout: PathBuf,
    /// JSON-RPC endpoint with historical state and `debug_traceTransaction`.
    #[arg(long)]
    pub rpc: Url,
    /// Directory of recorded blocks, `<number>.json`.
    #[arg(long)]
    pub dir: PathBuf,
    /// First block of the window.
    #[arg(long)]
    pub from: u64,
    /// Last block of the window.
    #[arg(long)]
    pub to: u64,
    /// Markets whose books are mirrored. The others are reduced without a book.
    #[arg(long = "market", required = true)]
    pub markets: Vec<u16>,
    /// Output directory.
    #[arg(long)]
    pub out: PathBuf,
}

pub(crate) fn write_jsonl<T: Serialize>(path: &Path, rows: &[T]) -> eyre::Result<()> {
    let file =
        std::fs::File::create(path).wrap_err_with(|| format!("creating {}", path.display()))?;
    let mut out = std::io::BufWriter::new(file);
    for row in rows {
        serde_json::to_writer(&mut out, row)?;
        out.write_all(b"\n")?;
    }
    Ok(out.flush()?)
}

/// The order-book events of the listed markets in one transaction, by market and kind (see
/// [`book_event`]).
fn book_events(tx: &TxLogs, ctx: &VerifyCtx<'_>, markets: &[u16]) -> BTreeMap<u16, [u64; 6]> {
    let mut counts: BTreeMap<u16, [u64; 6]> = BTreeMap::new();
    for log in &tx.logs {
        let Ok(event) = decode(log) else { continue };
        if let Some((market, kind)) = book_event(&ctx.contracts, &log.address, &event)
            && markets.contains(&market)
        {
            counts.entry(market).or_default()[kind] += 1;
        }
    }
    counts
}

/// Whether the transaction logs a Stork update and, after it, an event of a path that reads the oracle:
/// the one case where the contract's transaction pin and the mirror can see different Stork values
/// (M§2.2).
fn reads_oracle_after_stork(tx: &TxLogs, c: &Contracts) -> bool {
    let mut updated = false;
    for log in &tx.logs {
        match decode(log) {
            Ok(Event::Stork(_)) if log.address == c.stork => updated = true,
            Ok(Event::Risex(
                Ev::PlaceOrder(_) | Ev::OracleData(_) | Ev::SnapshotPremiumIndex(_),
            )) if updated => return true,
            _ => {}
        }
    }
    false
}

/// [`view`] of a call that may revert: `None` when the node answers that the execution reverted.
async fn view_or_revert<C: SolCall>(
    provider: &RootProvider,
    to: Address,
    call: C,
    block: u64,
) -> eyre::Result<Option<C::Return>> {
    let params = (
        json!({ "to": to, "data": Bytes::from(call.abi_encode()) }),
        BlockNumberOrTag::Number(block),
    );
    let data: Option<Bytes> = retry(|| async {
        match provider.raw_request("eth_call".into(), &params).await {
            Ok(data) => Ok(Some(data)),
            Err(e) => match e.as_error_resp() {
                Some(resp) if resp.code == 3 || resp.message.contains("revert") => Ok(None),
                _ => Err(e.into()),
            },
        }
    })
    .await
    .wrap_err_with(|| format!("{} on {to} at block {block}", C::SIGNATURE))?;
    data.map(|data| {
        C::abi_decode_returns(&data).wrap_err_with(|| format!("decoding {}", C::SIGNATURE))
    })
    .transpose()
}

/// `eth_call` of `call` on `to` at the end of `block`.
pub(crate) async fn view<C: SolCall>(
    provider: &RootProvider,
    to: Address,
    call: C,
    block: u64,
) -> eyre::Result<C::Return> {
    let params = (
        json!({ "to": to, "data": Bytes::from(call.abi_encode()) }),
        BlockNumberOrTag::Number(block),
    );
    let data: Bytes =
        retry(|| async { Ok(provider.raw_request("eth_call".into(), &params).await?) })
            .await
            .wrap_err_with(|| format!("{} on {to} at block {block}", C::SIGNATURE))?;
    C::abi_decode_returns(&data).wrap_err_with(|| format!("decoding {}", C::SIGNATURE))
}

/// A chunk in the units both sides can be compared in: size, quote, price, funding, rate, side.
type ChunkKey = (U256, U256, U256, i128, i16, u8);

fn mirrored_chunk(
    chunk: &ProjectedChunk,
    step_size: u64,
    step_price: u64,
) -> eyre::Result<ChunkKey> {
    let size = U256::from(chunk.steps) * U256::from(step_size);
    let price = toPriceUnchecked(chunk.tick, step_price);
    Ok((
        size,
        quoteMakerFill(chunk.side, size, price)?,
        price,
        chunk.funding,
        chunk.fee_ppm,
        chunk.side as u8,
    ))
}

fn view_chunk(chunk: &ProjectedFillChunkV2) -> ChunkKey {
    (
        U256::from(chunk.claimSize),
        U256::from(chunk.claimQuoteAmount),
        // Bits 0 to 127 of the packed context are the order's price.
        chunk.packedOrderContext & U256::from(u128::MAX),
        chunk.fundingSnapshotX128,
        chunk.feeBps,
        chunk.side,
    )
}

fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}

/// One storage member of `contract` at the storage's block.
fn member(
    storage: &mut impl Storage,
    ctx: &VerifyCtx<'_>,
    contract: Address,
    namespace: &str,
    path: &[Step<'_>],
) -> eyre::Result<U256> {
    let at = locate(ctx.roots, ctx.layout, namespace, path)
        .ok_or_else(|| eyre!("the layout has no member at {path:?}"))?;
    let words = storage.words(contract, &[at.slot])?;
    let word = words.first().ok_or_else(|| eyre!("no storage word"))?;
    Ok(extract(*word, &at))
}

/// The stored position of a user at the storage's block, and the market's max leverage.
fn stored_position(
    storage: &mut impl Storage,
    ctx: &VerifyCtx<'_>,
    market: u16,
    user: u32,
) -> eyre::Result<(Position, u8)> {
    let mut read = |namespace, path: &[Step<'_>]| {
        member(storage, ctx, ctx.contracts.perps_manager, namespace, path)
    };
    let mut field = |name| {
        let path = [
            Step::Member("tradingAccountByMarketId"),
            key(market.into()),
            key(user.into()),
            Step::Member("position"),
            Step::Member(name),
        ];
        read(TRADING_ACCOUNT, &path)
    };
    let position = Position {
        size: signed(field("size")?, 16),
        quote: signed(field("quoteAmount")?, 16),
        last_funding: signed(field("lastFundingPayment")?, 16),
        leverage: field("leverage")?.to(),
        margin_mode: if field("marginMode")?.is_zero() {
            MarginMode::Cross
        } else {
            MarginMode::Isolated
        },
        isolated_balance: field("isolatedUsdcBalance")?.to(),
    };
    let max_leverage = [
        Step::Member("marketById"),
        key(market.into()),
        Step::Member("config"),
        Step::Member("maxLeverage"),
    ];
    Ok((position, read(PERPS_MARKET, &max_leverage)?.to()))
}

/// Compares the projection of every user holding an order in `book` with the contract's views at `block`.
#[allow(clippy::too_many_arguments)]
async fn compare_projection(
    provider: &RootProvider,
    rpc: &Url,
    ctx: &VerifyCtx<'_>,
    registry: Address,
    market: u16,
    book: &Book,
    gaps: &GapBook,
    block: u64,
) -> eyre::Result<Vec<ProjectionRow>> {
    let c = ctx.contracts;
    let mut projected: BTreeMap<u32, Vec<ProjectedChunk>> = BTreeMap::new();
    for (maker, chunk) in book
        .projected_fills()
        .map_err(|e| eyre!("market {market}: {e}"))?
    {
        projected.entry(maker.owner()).or_default().push(chunk);
    }
    // Only a user with an order in the book can have a chunk; asking for all of them also checks that the
    // view projects nothing where the mirror projects nothing.
    let users: BTreeSet<u32> = book.orders().map(|(id, _)| id.owner()).collect();
    let views: Vec<Vec<ProjectedFillChunkV2>> = stream::iter(&users)
        .map(|user| {
            let call = getProjectedFillChunksV2Call {
                protocol: c.perps_manager,
                marketId: market,
                userId: *user,
            };
            view(provider, c.orders_manager, call, block)
        })
        .buffered(CONCURRENT_FETCHES)
        .try_collect()
        .await?;

    let mut storage = RpcStorage::new(rpc.clone(), block);
    let mut rows = Vec::with_capacity(users.len());
    for (user, viewed) in users.into_iter().zip(views) {
        let chunks = projected.remove(&user).unwrap_or_default();
        let mirrored = chunks
            .iter()
            .map(|chunk| mirrored_chunk(chunk, book.step_size(), book.step_price()))
            .collect::<eyre::Result<Vec<_>>>()?;
        let viewed_keys: Vec<ChunkKey> = viewed.iter().map(view_chunk).collect();
        let mut row = ProjectionRow {
            block,
            market,
            user,
            chunks: chunks.len(),
            view_chunks: viewed.len(),
            chunks_equal: mirrored == viewed_keys,
            position_equal: None,
            exact: true,
            differences: Vec::new(),
        };
        if !row.chunks_equal {
            row.differences.push(format!(
                "chunks: mirrored {mirrored:?}, view {viewed_keys:?}"
            ));
        }
        if !chunks.is_empty() || !viewed.is_empty() {
            let (stored, max_leverage) = stored_position(&mut storage, ctx, market, user)?;
            let p = project(
                stored,
                &chunks,
                book.step_size(),
                book.step_price(),
                max_leverage,
                gaps.get(market, user),
            )?;
            let account = view(provider, registry, getAddressCall { userId: user }, block).await?;
            let call = getPositionCall {
                marketId: market,
                account,
            };
            let got = view(provider, c.perps_manager, call, block).await?;
            row.exact = !p.credit_unknown;
            let mut differ = |name: &str, mirrored: String, view: String| {
                if mirrored != view {
                    row.differences
                        .push(format!("{name}: mirrored {mirrored}, view {view}"));
                }
            };
            let (m, v) = (p.position, &got);
            differ("size", m.size.to_string(), v.size.to_string());
            differ(
                "quoteAmount",
                m.quote.to_string(),
                v.quoteAmount.to_string(),
            );
            differ(
                "lastFundingPayment",
                m.last_funding.to_string(),
                v.lastFundingPayment.to_string(),
            );
            differ("leverage", m.leverage.to_string(), v.leverage.to_string());
            differ(
                "marginMode",
                (m.margin_mode as u8).to_string(),
                v.marginMode.to_string(),
            );
            // Without the account's gaps the resting-gap credit of an Isolated maker is not added.
            if !p.credit_unknown {
                differ(
                    "isolatedUsdcBalance",
                    m.isolated_balance.to_string(),
                    v.isolatedUsdcBalance.to_string(),
                );
            }
            row.position_equal = Some(row.chunks_equal && row.differences.is_empty());
        }
        rows.push(row);
    }
    Ok(rows)
}

/// The market ids set in `getActiveMarkets`' bitmaps: bit `b` of word `w` is market `256 * w + b`.
pub(crate) fn active_markets(bitmaps: &[U256]) -> Vec<u16> {
    bitmaps
        .iter()
        .enumerate()
        .flat_map(|(word, bits)| {
            (0..256)
                .filter(|bit| bits.bit(*bit))
                .map(move |bit| (word * 256 + bit) as u16)
        })
        .collect()
}

/// The margin numbers of one account folded from the mirror (M§5.1, M§5.2), against the views at `block`.
///
/// From the mirror: resting sizes and order notional (the books), gaps, marks. From storage: each
/// market's accumulated funding and maintenance factor (`config`). From views, as inputs: the projected
/// position of each market (compared on its own by the projection check), the stored collateral and the
/// pending realized profit.
#[allow(clippy::too_many_arguments)]
async fn margin_row(
    provider: &RootProvider,
    c: &Contracts,
    carried: &Carried,
    config: &BTreeMap<u16, (i128, U256)>,
    block: u64,
    timestamp: u64,
    user: u32,
    account: Address,
    markets: Vec<u16>,
) -> eyre::Result<MarginRow> {
    let mut row = MarginRow {
        block,
        user,
        account,
        markets,
        skipped: None,
        numbers: Vec::new(),
        health: String::new(),
        differing: 0,
    };
    let mut total = Facts::default();
    for &market in &row.markets {
        let inputs = carried.books.get(&market).zip(config.get(&market)).zip(
            carried
                .gaps
                .get(market, user)
                .zip(carried.oracle.prices(market, timestamp)),
        );
        let Some(((book, &(accumulated_funding, maintenance_margin_factor)), (gaps, prices))) =
            inputs
        else {
            row.skipped = Some(format!("market {market}: gaps or mark unknown"));
            return Ok(row);
        };
        let call = getPositionCall {
            marketId: market,
            account,
        };
        let p = view(provider, c.perps_manager, call, block).await?;
        let step = U256::from(book.step_size());
        let resting = |side| U256::from(book.resting_steps(user, side)) * step;
        // Per-order floors over the ordinary orders (M§5.7).
        let mut order_notional = U256::ZERO;
        for (id, order) in book.orders() {
            if id.owner() == user && !order.reduce_only {
                let open = U256::from(book.open_steps(id).unwrap_or(0)) * step;
                order_notional += mulWad(open, toPriceUnchecked(order.tick, book.step_price()))?;
            }
        }
        let input = MarketInput {
            position: Position {
                size: p.size,
                quote: p.quoteAmount,
                last_funding: p.lastFundingPayment,
                leverage: p.leverage,
                margin_mode: if p.marginMode == 0 {
                    MarginMode::Cross
                } else {
                    MarginMode::Isolated
                },
                isolated_balance: p.isolatedUsdcBalance.to(),
            },
            // The account's total is taken from the view below.
            pnl: alloy::primitives::I256::ZERO,
            buy: resting(Side::Buy),
            sell: resting(Side::Sell),
            order_notional,
            gaps,
            mark: prices.mark,
            accumulated_funding,
            maintenance_margin_factor,
        };
        LibMarginTotals::add(&mut total, &market_facts(&input)?)?;
    }

    let (pm, cm) = (c.perps_manager, c.collateral_manager);
    let pending = getProjectedRealizedPnlAndFundingCall { account };
    let pending = view(provider, pm, pending, block).await?;
    total.pnl = pending.pnl;
    let stored = getStoredTotalTokenBalanceInUSDCByUserIdCall { userId: user };
    let mirrored = balances(view(provider, cm, stored, block).await?, &total)?;
    let collateral = view(
        provider,
        cm,
        getTotalTokenBalanceInUSDCCall { account },
        block,
    )
    .await?;
    let cross = getCrossMarginBalanceCall {
        totalTokenBalanceInUSDC: collateral,
        account,
    };
    let number = |name: &str, mirrored: String, view: String| [name.to_owned(), mirrored, view];
    row.numbers = vec![
        number(
            "im",
            total.im.to_string(),
            view(
                provider,
                pm,
                getTotalCrossInitialMarginCall { account },
                block,
            )
            .await?
            .to_string(),
        ),
        number(
            "mm",
            total.mm.to_string(),
            view(
                provider,
                pm,
                getTotalCrossMaintenanceMarginCall { account },
                block,
            )
            .await?
            .to_string(),
        ),
        number(
            "unsettled",
            total.unsettled.to_string(),
            view(
                provider,
                pm,
                getTotalCrossUnsettledUsdcCall { account },
                block,
            )
            .await?
            .to_string(),
        ),
        number(
            "usage",
            total.usage.to_string(),
            view(
                provider,
                pm,
                getTotalIsolatedMarginUsageCall { account },
                block,
            )
            .await?
            .to_string(),
        ),
        number(
            "funding",
            total.funding.to_string(),
            pending.funding.to_string(),
        ),
        number(
            "collateral",
            mirrored.collateral.to_string(),
            collateral.to_string(),
        ),
        number(
            "crossBalance",
            mirrored.cross_balance.to_string(),
            view(provider, pm, cross, block).await?.to_string(),
        ),
    ];
    row.health = format!("{:?}", health(mirrored.cross_balance, total.mm)?);
    row.differing = row.numbers.iter().filter(|n| n[1] != n[2]).count();
    Ok(row)
}

/// Compares the margin numbers of up to [`MARGIN_SAMPLE`] accounts with the views at `block`: every user
/// holding an order in a carried book whose active markets all have a carried book, in user id order.
async fn compare_margin(
    provider: &RootProvider,
    rpc: &Url,
    ctx: &VerifyCtx<'_>,
    registry: Address,
    carried: &Carried,
    block: u64,
    timestamp: u64,
) -> eyre::Result<Vec<MarginRow>> {
    let c = &ctx.contracts;
    let users: BTreeSet<u32> = carried
        .books
        .values()
        .flat_map(|book| book.orders().map(|(id, _)| id.owner()))
        .collect();
    let active: Vec<(u32, Address, Vec<u16>)> = stream::iter(users)
        .map(|user| async move {
            let account = view(provider, registry, getAddressCall { userId: user }, block).await?;
            let call = getActiveMarketsCall { account };
            let bitmaps = view(provider, c.perps_manager, call, block).await?;
            Ok::<_, eyre::Report>((user, account, active_markets(&bitmaps)))
        })
        .buffered(CONCURRENT_FETCHES)
        .try_collect()
        .await?;
    let sample = active
        .into_iter()
        .filter(|(_, _, markets)| markets.iter().all(|m| carried.books.contains_key(m)))
        .take(MARGIN_SAMPLE);

    let mut storage = RpcStorage::new(rpc.clone(), block);
    let mut config = BTreeMap::new();
    for &market in carried.books.keys() {
        let accumulated = [
            Step::Member("marketState"),
            key(market.into()),
            Step::Member("accumulated"),
        ];
        let factor = [
            Step::Member("marketById"),
            key(market.into()),
            Step::Member("config"),
            Step::Member("maintenanceMarginFactor"),
        ];
        config.insert(
            market,
            (
                signed(
                    member(&mut storage, ctx, c.funding, FUNDING_RATE, &accumulated)?,
                    16,
                ),
                member(&mut storage, ctx, c.perps_manager, PERPS_MARKET, &factor)?,
            ),
        );
    }
    let config = &config;
    stream::iter(sample)
        .map(|(user, account, markets)| {
            margin_row(
                provider, c, carried, config, block, timestamp, user, account, markets,
            )
        })
        .buffered(CONCURRENT_FETCHES)
        .try_collect()
        .await
}

/// Runs the `replay` command. `Ok(false)` when its totals [`ReplayTotals::failed`].
pub async fn run(args: ReplayArgs) -> eyre::Result<bool> {
    let emitters = Emitters::load(&args.config)?;
    let tokens = load_tokens(&args.config)?;
    let (roots, layout) = (Roots::load(&args.roots)?, Layout::load(&args.layout)?);
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens)?;
    let c = ctx.contracts;
    let (orders_manager, perps_manager, account_registry) = import_addresses(&emitters)?;
    let import_ctx = ImportCtx {
        roots: &roots,
        layout: &layout,
        orders_manager,
        perps_manager,
        account_registry,
    };
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.rpc.clone());
    std::fs::create_dir_all(&args.out)
        .wrap_err_with(|| format!("creating {}", args.out.display()))?;
    let import = |block: u64| {
        let mut storage = RpcStorage::new(args.rpc.clone(), block);
        args.markets
            .iter()
            .map(|market| Ok((*market, import_book(&mut storage, &import_ctx, *market)?)))
            .collect::<eyre::Result<BTreeMap<u16, Book>>>()
    };
    let import_gaps_of = |storage: &mut RpcStorage| {
        args.markets
            .iter()
            .map(|market| Ok((*market, import_gaps(storage, &import_ctx, *market)?)))
            .collect::<eyre::Result<BTreeMap<u16, Vec<(u32, Gaps)>>>>()
    };

    // The start state: books and gaps of the listed markets, the oracle of every market.
    let start = args.from - 1;
    let mut storage = RpcStorage::new(args.rpc.clone(), start);
    let oracle_markets = oracle_market_count(&mut storage, &import_ctx, c.oracle)?;
    let mut carried = Carried {
        books: import(start)?,
        oracle: import_oracle(&mut storage, &import_ctx, c.oracle, c.stork, oracle_markets)?,
        gaps: GapBook::default(),
    };
    for (market, gaps) in import_gaps_of(&mut storage)? {
        for (user, gaps) in gaps {
            carried.gaps.seed(market, user, gaps);
        }
        carried.gaps.set_complete(market);
    }
    println!(
        "imported at block {start}: {} books, {} accounts with a resting gap, the oracle of {oracle_markets} markets",
        carried.books.len(),
        carried.gaps.entries().count()
    );
    // The projection is compared at both ends of the window: at the start on the imported books, which
    // tests the projection alone, at the end on the mirrored ones.
    let mut projections = Vec::new();
    for (market, book) in &carried.books {
        let rows = compare_projection(
            &provider,
            &args.rpc,
            &ctx,
            account_registry,
            *market,
            book,
            &carried.gaps,
            start,
        );
        projections.extend(rows.await?);
    }

    let mut source = FileSource::new(&args.dir);
    let (mut txs, mut end_timestamp) = (Vec::new(), 0);
    for number in args.from..=args.to {
        let block = source
            .block(number)
            .await
            .wrap_err("reading a recorded block")?;
        end_timestamp = block.timestamp;
        txs.extend(
            block
                .txs
                .into_iter()
                .map(|tx| (number, block.timestamp, tx)),
        );
    }

    let (mut verdicts, mut failures, mut mark_errors) = (Vec::new(), Vec::new(), Vec::new());
    // Events of each kind applied to a book that held, and events a dropped book never saw.
    let (mut applied, mut missed) = ([0u64; 6], [0u64; 6]);
    let (mut traced, mut sliced) = (0u32, Vec::new());
    let (mut compared, mut changed, mut mismatching, mut errors) = (0u64, 0u64, 0u32, 0u32);
    let (mut checkpoints, mut gap_writes, mut gap_writes_inexact) = (0u64, 0u64, 0u64);
    let (mut checkpoints_ignored, mut gap_writes_compared) = (0u64, 0u64);
    let (mut gap_writes_inexact_listed, mut credited_chunks, mut pinned) = (0u64, 0u64, 0u32);
    let mut inexact: BTreeMap<String, u32> = BTreeMap::new();
    // `buffered` keeps the transactions in block order: the carried state depends on it.
    let mut fetched = stream::iter(&txs)
        .map(|(number, timestamp, tx)| {
            let (provider, ctx, markets) = (&provider, &ctx, &args.markets);
            async move {
                // A transaction needs its pre-state, and the network, when it names settled state, or when
                // it rests an order in a listed market: the gap that placement writes is compared.
                let rests = || {
                    book_events(tx, ctx, markets)
                        .values()
                        .any(|kinds| kinds[2] > 0)
                };
                let states = if names_settled_state(&tx.logs, ctx) || rests() {
                    Some(retry(|| fetch_states(provider, tx.tx_hash)).await?)
                } else {
                    None
                };
                Ok::<_, eyre::Report>((*number, *timestamp, tx, states))
            }
        })
        .buffered(CONCURRENT_FETCHES);
    let mut done = 0usize;
    while let Some(result) = fetched.next().await {
        let (number, timestamp, tx, states) = result?;
        let seeded = states.is_some();
        let (pre, diff) = states.unwrap_or_default();
        let held: Vec<u16> = carried.books.keys().copied().collect();
        let class = class_of(tx, ctx.emitters);
        let verdict = verify_tx(
            tx.tx_hash,
            &class,
            &tx.logs,
            &pre,
            &diff,
            &[],
            &ctx,
            &mut carried,
            timestamp,
        );

        for (market, counts) in book_events(tx, &ctx, &args.markets) {
            let into = if carried.books.contains_key(&market) {
                &mut applied
            } else {
                &mut missed
            };
            for (total, count) in into.iter_mut().zip(counts) {
                *total += count;
            }
        }
        for market in held {
            if !carried.books.contains_key(&market) {
                failures.push(BookFailure {
                    tx: tx.tx_hash,
                    block: number,
                    market,
                    error: verdict.error.clone().unwrap_or_default(),
                });
            }
        }
        mark_errors.extend(
            verdict
                .mark_errors
                .iter()
                .map(|error| json!({ "tx": tx.tx_hash, "block": number, "error": error })),
        );
        traced += u32::from(seeded);
        compared += u64::from(verdict.compared);
        changed += u64::from(verdict.changed);
        mismatching += u32::from(!verdict.mismatches.is_empty());
        errors += u32::from(verdict.error.is_some());
        checkpoints += u64::from(verdict.oracle_checkpoints);
        checkpoints_ignored += u64::from(verdict.oracle_checkpoints_ignored);
        gap_writes_compared += u64::from(verdict.gap_writes_compared);
        gap_writes += u64::from(verdict.gap_writes);
        gap_writes_inexact += u64::from(verdict.gap_writes_inexact);
        credited_chunks += u64::from(verdict.credited_chunks);
        pinned += u32::from(reads_oracle_after_stork(tx, &c));
        // `RestingGap market 12 user 0x…`: the ones in a listed market had a book to compute from.
        gap_writes_inexact_listed += verdict
            .inexact
            .iter()
            .filter_map(|why| why.strip_prefix("RestingGap market "))
            .filter_map(|rest| rest.split(' ').next()?.parse::<u16>().ok())
            .filter(|market| args.markets.contains(market))
            .count() as u64;
        let reasons: BTreeSet<&str> = verdict
            .inexact
            .iter()
            .filter_map(|why| why.split(' ').next())
            .collect();
        for reason in reasons {
            *inexact.entry(reason.to_owned()).or_default() += 1;
        }
        sliced.extend(verdict.sliced.iter().map(|s| format!("{} {s}", tx.tx_hash)));
        if seeded || verdict.error.is_some() || !verdict.mark_errors.is_empty() {
            verdicts.push(verdict);
        }
        done += 1;
        if done.is_multiple_of(5000) {
            println!("applied {done}/{} transactions, traced {traced}", txs.len());
        }
    }
    write_jsonl(&args.out.join("verdicts.jsonl"), &verdicts)?;
    write_jsonl(&args.out.join("book-errors.jsonl"), &failures)?;
    write_jsonl(&args.out.join("mark-errors.jsonl"), &mark_errors)?;

    let imported = import(args.to)?;
    let mut diffs = Vec::new();
    for (market, storage_book) in &imported {
        let mirrored = carried.books.get(market);
        if let Some(mirrored) = mirrored {
            diffs.extend(diff_books(*market, mirrored, storage_book));
        }
        // A market whose mirror was dropped still has its projection checked, on the imported book.
        projections.extend(
            compare_projection(
                &provider,
                &args.rpc,
                &ctx,
                account_registry,
                *market,
                mirrored.unwrap_or(storage_book),
                &carried.gaps,
                args.to,
            )
            .await?,
        );
    }
    write_jsonl(&args.out.join("book-diff.jsonl"), &diffs)?;
    write_jsonl(&args.out.join("projection.jsonl"), &projections)?;

    // The end state of the gaps and the oracle, against a second import.
    let mut storage = RpcStorage::new(args.rpc.clone(), args.to);
    let stored_gaps = import_gaps_of(&mut storage)?;
    let gap_diffs: Vec<GapDiff> = stored_gaps
        .iter()
        .flat_map(|(market, stored)| diff_gaps(*market, &carried.gaps, stored))
        .collect();
    write_jsonl(&args.out.join("gaps-diff.jsonl"), &gap_diffs)?;
    let gaps_unknown = carried
        .gaps
        .unknown()
        .filter(|(market, _)| args.markets.contains(market))
        .count();
    let imported_oracle =
        import_oracle(&mut storage, &import_ctx, c.oracle, c.stork, oracle_markets)?;
    let oracle_diffs = diff_oracle(&carried.oracle, &imported_oracle, oracle_markets);
    write_jsonl(&args.out.join("oracle-diff.jsonl"), &oracle_diffs)?;

    // Every market's prices at the end of the last block, against the view; a reverting view is "no mark".
    let strings = |p: [U256; 4]| p.map(|x| x.to_string());
    let views: Vec<Option<PerpsPrices>> = stream::iter(1..=oracle_markets)
        .map(|market| {
            let call = getPerpsPricesCall { marketId: market };
            view_or_revert(&provider, c.oracle, call, args.to)
        })
        .buffered(CONCURRENT_FETCHES)
        .try_collect()
        .await?;
    let marks: Vec<MarkRow> = (1..=oracle_markets)
        .zip(views)
        .map(|(market, viewed)| {
            let mirrored = carried
                .oracle
                .prices(market, end_timestamp)
                .map(|p| strings([p.index, p.mark, p.bid, p.ask]));
            let view = viewed.map(|v| {
                strings([
                    v.indexPrice,
                    v.markPrice,
                    v.impactBidPrice,
                    v.impactAskPrice,
                ])
            });
            MarkRow {
                market,
                equal: mirrored == view,
                mirrored,
                view,
            }
        })
        .collect();
    write_jsonl(&args.out.join("marks.jsonl"), &marks)?;

    let margin = compare_margin(
        &provider,
        &args.rpc,
        &ctx,
        account_registry,
        &carried,
        args.to,
        end_timestamp,
    )
    .await?;
    write_jsonl(&args.out.join("margin.jsonl"), &margin)?;

    let with_chunks = |row: &&ProjectionRow| row.chunks > 0 || row.view_chunks > 0;
    println!(
        "transactions {} traced {traced} books held {}/{} book errors {}",
        txs.len(),
        carried.books.len(),
        args.markets.len(),
        failures.len()
    );
    println!(
        "book events applied: takes {} chunk checkpoints {} rests {} cancels {} reduce-only {} settlement calls {}; \
         missed by a dropped book: {missed:?}",
        applied[0], applied[1], applied[2], applied[3], applied[4], applied[5]
    );
    println!(
        "book fields differing at block {}: {} (levels {} orders {} in storage)",
        args.to,
        diffs.len(),
        imported.values().map(|b| b.levels().count()).sum::<usize>(),
        imported.values().map(|b| b.orders().count()).sum::<usize>()
    );
    println!(
        "projection: users {} chunk lists equal {}; with chunks {} positions equal {} of which not exact (Isolated, gaps unknown) {}",
        projections.len(),
        projections.iter().filter(|r| r.chunks_equal).count(),
        projections.iter().filter(with_chunks).count(),
        projections
            .iter()
            .filter(|r| r.position_equal == Some(true))
            .count(),
        projections
            .iter()
            .filter(with_chunks)
            .filter(|r| !r.exact)
            .count()
    );
    println!("placements settled in slices: {}", sliced.len());
    for placement in &sliced {
        println!("  {placement}");
    }
    println!(
        "settled state: compared {compared} changed {changed} mismatching {mismatching} errors {errors} inexact {inexact:?}"
    );
    println!(
        "mark: OracleData checkpoints compared {checkpoints} passed {} failed {} ignored (market not seeded) {checkpoints_ignored}; \
         transactions reading the oracle after a Stork update {pinned}",
        checkpoints.saturating_sub(mark_errors.len() as u64),
        mark_errors.len()
    );
    println!(
        "marks at block {}: markets {} equal to the view {} (no mark on both sides {}); oracle parts differing from storage {}",
        args.to,
        marks.len(),
        marks.iter().filter(|m| m.equal).count(),
        marks.iter().filter(|m| m.equal && m.view.is_none()).count(),
        oracle_diffs.len()
    );
    println!(
        "resting gaps: writes {gap_writes} computed {} of which compared with storage {gap_writes_compared}; inexact {gap_writes_inexact} (accounts in a listed market {gap_writes_inexact_listed}); \
         at block {}: accounts with a gap in storage {} differing {} unknown to the mirror {gaps_unknown}",
        gap_writes - gap_writes_inexact,
        args.to,
        stored_gaps.values().map(Vec::len).sum::<usize>(),
        gap_diffs.len()
    );
    println!(
        "Isolated maker chunks settled with a known gap {credited_chunks}; transactions left IsolatedMakerCredit {}",
        inexact.get("IsolatedMakerCredit").copied().unwrap_or(0)
    );
    let compared_margin = || margin.iter().filter(|row| row.skipped.is_none());
    println!(
        "margin at block {}: accounts {} compared {} skipped {} numbers {} differing {}",
        args.to,
        margin.len(),
        compared_margin().count(),
        margin.len() - compared_margin().count(),
        compared_margin()
            .map(|row| row.numbers.len())
            .sum::<usize>(),
        compared_margin().map(|row| row.differing).sum::<usize>()
    );
    let totals = ReplayTotals {
        mismatching: mismatching.into(),
        errors: errors.into(),
        book_errors: failures.len() as u64,
        mark_errors: mark_errors.len() as u64,
        book_diffs: diffs.len() as u64,
        gap_diffs: gap_diffs.len() as u64,
        oracle_diffs: oracle_diffs.len() as u64,
        margin_differing: compared_margin().map(|row| row.differing).sum::<usize>() as u64,
        projection_differing: projections
            .iter()
            .filter(|row| !row.chunks_equal || row.position_equal == Some(false))
            .count() as u64,
        markets: args.markets.len() as u64,
        books_held: carried.books.len() as u64,
    };
    Ok(!totals.failed())
}
