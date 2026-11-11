//! Proves the order-book mirror against mainnet over a window of recorded blocks.
//!
//! The books of the listed markets are imported from storage at the block before the window. Every recorded
//! transaction is then applied in order: the books are the only state carried from one transaction to the
//! next, and settled state is verified per transaction as the `verify` command does. At the end the mirrored
//! books are compared with a second import, and the projection with the contract's own views.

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
    ids::{RestingOrderId, WideOrderId, tick_price},
    math::fill_quote,
    position::{MarginMode, Position},
    projection::project,
};
use serde::Serialize;
use serde_json::json;
use url::Url;

use crate::{
    collect::class_of,
    import::{ImportCtx, RpcStorage, Storage, import_addresses, import_book},
    layout::Layout,
    locate::{Step, extract, locate},
    resolve::Roots,
    verify::{VerifyCtx, fetch_states, names_settled_state, signed, verify_tx},
};

const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
const PERPS_MARKET: &str = "risex.storage.perps.market.PerpsMarket";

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
    /// False for an Isolated position: its margin balance was left out of the comparison.
    exact: bool,
    differences: Vec<String>,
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

fn write_jsonl<T: Serialize>(path: &Path, rows: &[T]) -> eyre::Result<()> {
    let file =
        std::fs::File::create(path).wrap_err_with(|| format!("creating {}", path.display()))?;
    let mut out = std::io::BufWriter::new(file);
    for row in rows {
        serde_json::to_writer(&mut out, row)?;
        out.write_all(b"\n")?;
    }
    Ok(out.flush()?)
}

/// The order-book events of the listed markets in one transaction, by market: `[takes, chunks, rests,
/// cancels, reduce-only adjustments, settlement calls]`.
fn book_events(tx: &TxLogs, ctx: &VerifyCtx<'_>, markets: &[u16]) -> BTreeMap<u16, [u64; 6]> {
    let c = ctx.contracts;
    let mut counts: BTreeMap<u16, [u64; 6]> = BTreeMap::new();
    for log in &tx.logs {
        let Ok(Event::Risex(event)) = decode(log) else {
            continue;
        };
        let from_book = log.address == c.orders_manager;
        let (market, kind) = match &event {
            Ev::OnTakeLevel_1(e) if log.address == c.perps_manager => (e.marketId, 0),
            Ev::OnSettleMakerChunk_1(e) if log.address == c.perps_manager => (e.marketId, 1),
            Ev::PlaceOrder(e)
                if from_book
                    && e.protocol == c.perps_manager
                    && WideOrderId(e.orderId.to()).is_resting() =>
            {
                (e.marketId, 2)
            }
            Ev::CancelOrder(e)
                if from_book
                    && e.protocol == c.perps_manager
                    && WideOrderId(e.orderId.to()).is_resting() =>
            {
                (e.marketId, 3)
            }
            Ev::ReduceOnlyOrderAdjusted(e) if from_book && e.protocol == c.perps_manager => {
                (e.marketId, 4)
            }
            Ev::SettlementProgressed(e) if from_book && e.protocol == c.perps_manager => {
                (e.marketId, 5)
            }
            _ => continue,
        };
        if markets.contains(&market) {
            counts.entry(market).or_default()[kind] += 1;
        }
    }
    counts
}

/// `eth_call` of `call` on `to` at the end of `block`.
async fn view<C: SolCall>(
    provider: &RootProvider,
    to: Address,
    call: C,
    block: u64,
) -> eyre::Result<C::Return> {
    let data: Bytes = provider
        .raw_request(
            "eth_call".into(),
            (
                json!({ "to": to, "data": Bytes::from(call.abi_encode()) }),
                BlockNumberOrTag::Number(block),
            ),
        )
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
    let price = tick_price(chunk.tick, step_price);
    Ok((
        size,
        fill_quote(chunk.side, size, price)?,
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

/// The stored position of a user at the storage's block, and the market's max leverage.
fn stored_position(
    storage: &mut impl Storage,
    ctx: &VerifyCtx<'_>,
    market: u16,
    user: u32,
) -> eyre::Result<(Position, u8)> {
    let key = |n: u64| Step::Key(B256::from(U256::from(n)));
    let mut read = |namespace, path: &[Step<'_>]| {
        let at = locate(ctx.roots, ctx.layout, namespace, path)
            .ok_or_else(|| eyre!("the layout has no member at {path:?}"))?;
        let words = storage.words(ctx.contracts.perps_manager, &[at.slot])?;
        let word = words.first().ok_or_else(|| eyre!("no storage word"))?;
        Ok::<_, eyre::Report>(extract(*word, &at))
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
async fn compare_projection(
    provider: &RootProvider,
    rpc: &Url,
    ctx: &VerifyCtx<'_>,
    registry: Address,
    market: u16,
    book: &Book,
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
            )?;
            let account = view(provider, registry, getAddressCall { userId: user }, block).await?;
            let call = getPositionCall {
                marketId: market,
                account,
            };
            let got = view(provider, c.perps_manager, call, block).await?;
            row.exact = p.exact;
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
            // The resting-gap credit of an Isolated maker is not mirrored (R§5.2).
            if p.exact {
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

/// Runs the `replay` command.
pub async fn run(args: ReplayArgs) -> eyre::Result<()> {
    let emitters = Emitters::load(&args.config)?;
    let tokens = load_tokens(&args.config)?;
    let (roots, layout) = (Roots::load(&args.roots)?, Layout::load(&args.layout)?);
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens)?;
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

    let mut books = import(args.from - 1)?;
    println!("imported {} books at block {}", books.len(), args.from - 1);
    // The projection is compared at both ends of the window: at the start on the imported books, which
    // tests the projection alone, at the end on the mirrored ones.
    let mut projections = Vec::new();
    for (market, book) in &books {
        let rows = compare_projection(
            &provider,
            &args.rpc,
            &ctx,
            account_registry,
            *market,
            book,
            args.from - 1,
        );
        projections.extend(rows.await?);
    }

    let mut source = FileSource::new(&args.dir);
    let mut txs = Vec::new();
    for number in args.from..=args.to {
        let block = source
            .block(number)
            .await
            .wrap_err("reading a recorded block")?;
        txs.extend(block.txs.into_iter().map(|tx| (number, tx)));
    }

    let (mut verdicts, mut failures) = (Vec::new(), Vec::new());
    // Events of each kind applied to a book that held, and events a dropped book never saw.
    let (mut applied, mut missed) = ([0u64; 6], [0u64; 6]);
    let (mut traced, mut sliced) = (0u32, Vec::new());
    let (mut compared, mut changed, mut mismatching, mut errors) = (0u64, 0u64, 0u32, 0u32);
    let mut inexact: BTreeMap<String, u32> = BTreeMap::new();
    // `buffered` keeps the transactions in block order: the books depend on it.
    let mut fetched = stream::iter(&txs)
        .map(|(number, tx)| {
            let (provider, ctx) = (&provider, &ctx);
            async move {
                // Only a transaction that names settled state needs its pre-state, and the network.
                let states = if names_settled_state(&tx.logs, ctx) {
                    Some(fetch_states(provider, tx.tx_hash).await?)
                } else {
                    None
                };
                Ok::<_, eyre::Report>((*number, tx, states))
            }
        })
        .buffered(CONCURRENT_FETCHES);
    while let Some(result) = fetched.next().await {
        let (number, tx, states) = result?;
        let seeded = states.is_some();
        let (pre, diff) = states.unwrap_or_default();
        let held: Vec<u16> = books.keys().copied().collect();
        let class = class_of(tx, ctx.emitters);
        let verdict = verify_tx(
            tx.tx_hash,
            &class,
            &tx.logs,
            &pre,
            &diff,
            &[],
            &ctx,
            &mut books,
        );

        for (market, counts) in book_events(tx, &ctx, &args.markets) {
            let into = if books.contains_key(&market) {
                &mut applied
            } else {
                &mut missed
            };
            for (total, count) in into.iter_mut().zip(counts) {
                *total += count;
            }
        }
        for market in held {
            if !books.contains_key(&market) {
                failures.push(BookFailure {
                    tx: tx.tx_hash,
                    block: number,
                    market,
                    error: verdict.error.clone().unwrap_or_default(),
                });
            }
        }
        traced += u32::from(seeded);
        compared += u64::from(verdict.compared);
        changed += u64::from(verdict.changed);
        mismatching += u32::from(!verdict.mismatches.is_empty());
        errors += u32::from(verdict.error.is_some());
        let reasons: BTreeSet<&str> = verdict
            .inexact
            .iter()
            .filter_map(|why| why.split(' ').next())
            .collect();
        for reason in reasons {
            *inexact.entry(reason.to_owned()).or_default() += 1;
        }
        sliced.extend(verdict.sliced.iter().map(|s| format!("{} {s}", tx.tx_hash)));
        if seeded || verdict.error.is_some() {
            verdicts.push(verdict);
        }
    }
    write_jsonl(&args.out.join("verdicts.jsonl"), &verdicts)?;
    write_jsonl(&args.out.join("book-errors.jsonl"), &failures)?;

    let imported = import(args.to)?;
    let mut diffs = Vec::new();
    for (market, storage_book) in &imported {
        let mirrored = books.get(market);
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
                args.to,
            )
            .await?,
        );
    }
    write_jsonl(&args.out.join("book-diff.jsonl"), &diffs)?;
    write_jsonl(&args.out.join("projection.jsonl"), &projections)?;

    let with_chunks = |row: &&ProjectionRow| row.chunks > 0 || row.view_chunks > 0;
    println!(
        "transactions {} traced {traced} books held {}/{} book errors {}",
        txs.len(),
        books.len(),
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
        "projection: users {} chunk lists equal {}; with chunks {} positions equal {} of which not exact (Isolated) {}",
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
    Ok(())
}
