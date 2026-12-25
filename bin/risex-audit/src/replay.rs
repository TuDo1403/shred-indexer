//! Proves the order-book mirror, the mark price, the resting gaps and margin against mainnet over a window
//! of recorded blocks.
//!
//! The books and resting gaps of the listed markets and the oracle's inputs of every market are imported
//! from storage at the block before the window. Every recorded transaction is then applied in order, with
//! its block's timestamp: books, oracle and gaps are carried from one transaction to the next, and settled
//! state is verified per transaction as the `verify` command does. At the end the mirrored books, gaps and
//! oracle are compared with a second import, and the projection, the marks and a sample of accounts'
//! margin numbers with the contract's own views.

use alloy::eips::BlockId;
use std::{collections::BTreeMap, path::PathBuf};

use alloy::{primitives::U256, providers::RootProvider, sol};
use eyre::{WrapErr, bail};
use futures_util::{StreamExt, TryStreamExt, stream};
use rise_source::{BlockSource, FileSource};
use risex_config::Versions;
use risex_dapp::write_jsonl;
use risex_state::{
    book::Book,
    gaps::{GapBook, Gaps},
    reduce::Inexact,
    releases_isolated,
};
use serde_json::json;

use crate::{
    chain::{retry, view_or_revert},
    collect::class_of,
    ctx::{ChainArgs, VerifyCtx},
    diff::{GapDiff, diff_books, diff_gaps, diff_oracle},
    verify::{
        BookEvent, Carried, ReasonCounts, count_reasons, fetch_states, names_settled_state,
        verify_tx,
    },
};
use risex_import::{
    book::{book_headers, import_books},
    import::{ImportCtx, RpcStorage, import_gaps, import_oracle, oracle_market_count, user_count},
};
use risex_layout::fields::Slots;

mod margin;
mod projection;
mod rows;

pub(crate) use margin::active_markets;
use margin::compare_margin;
use projection::{book_events, compare_projection, reads_oracle_after_stork};
pub use rows::ReplayTotals;
use rows::{BookFailure, MarkRow, ProjectionRow};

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

/// Arguments of the `replay` command.
#[derive(Debug, clap::Args)]
pub struct ReplayArgs {
    /// The tracked contracts, the storage files and the node to read from.
    #[command(flatten)]
    pub chain: ChainArgs,
    /// The contract versions file: which release's rules the projection follows at a block.
    #[arg(long, default_value = "config/versions.toml")]
    pub versions: PathBuf,
    /// Directory of recorded blocks, `<number>.json`.
    #[arg(long)]
    pub dir: PathBuf,
    /// First block of the window: at least 1 (the start state is read at the block before it) and at most `--to`.
    #[arg(long)]
    pub from: u64,
    /// Last block of the window; at least `--from`.
    #[arg(long)]
    pub to: u64,
    /// Markets whose books are mirrored. The others are reduced without a book.
    #[arg(long = "market", required = true)]
    pub markets: Vec<u16>,
    /// Output directory.
    #[arg(long)]
    pub out: PathBuf,
}

/// Runs the `replay` command. `Ok(false)` when its totals [`ReplayTotals::failed`].
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub async fn run(args: ReplayArgs) -> eyre::Result<bool> {
    // The start state is read at the block before the window.
    if args.from == 0 {
        bail!("--from must be at least 1: the window starts from the state at the block before it");
    }
    if args.from > args.to {
        bail!("--from {} is after --to {}", args.from, args.to);
    }
    let (emitters, roots, layout) = args.chain.load()?;
    let versions = Versions::load(&args.versions, &emitters)?;
    let release = |block| {
        versions
            .at(block)
            .is_some_and(|version| releases_isolated(&version.contracts))
    };
    let tokens = emitters.token_decimals();
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens)?;
    let c = ctx.contracts;
    let account_registry = c.account_registry;
    let import_ctx = ImportCtx::new(&roots, &layout, &c);
    let slots = Slots {
        roots: &roots,
        layout: &layout,
        perps_manager: c.perps_manager,
        collateral_manager: c.collateral_manager,
    };
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.chain.rpc.clone());
    crate::ctx::make_dir(&args.out)?;
    // The recorded window is read before the imports, which take minutes: a block missing from `--dir` costs
    // nothing then.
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
    let import = |block: u64| {
        let mut storage = RpcStorage::new(args.chain.rpc.clone(), BlockId::number(block));
        let users = user_count(&mut storage, &import_ctx)?;
        let headers = book_headers(&mut storage, &import_ctx, &args.markets)?;
        import_books(&mut storage, &import_ctx, users, &headers)?
            .into_iter()
            .map(|(market, book)| Ok((market, book?)))
            .collect::<eyre::Result<BTreeMap<u16, Book>>>()
    };
    let import_gaps_of = |storage: &mut RpcStorage| {
        let users = user_count(storage, &import_ctx)?;
        args.markets
            .iter()
            .map(|market| Ok((*market, import_gaps(storage, &slots, *market, users)?)))
            .collect::<eyre::Result<BTreeMap<u16, Vec<(u32, Gaps)>>>>()
    };

    // The start state: books and gaps of the listed markets, the oracle of every market.
    let start = args.from - 1;
    let mut storage = RpcStorage::new(args.chain.rpc.clone(), BlockId::number(start));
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
            &args.chain.rpc,
            &ctx,
            account_registry,
            *market,
            book,
            &carried.gaps,
            start,
            release(start),
        );
        projections.extend(rows.await?);
    }

    let (mut verdicts, mut failures, mut mark_errors) = (Vec::new(), Vec::new(), Vec::new());
    // Events of each kind applied to a book that held, and events a dropped book never saw.
    let (mut applied, mut missed) = ([0u64; BookEvent::COUNT], [0u64; BookEvent::COUNT]);
    let (mut traced, mut sliced) = (0u32, Vec::new());
    let (mut compared, mut changed, mut mismatching, mut errors) = (0u64, 0u64, 0u32, 0u32);
    let (mut checkpoints, mut gap_writes, mut gap_writes_inexact) = (0u64, 0u64, 0u64);
    let (mut checkpoints_ignored, mut gap_writes_compared) = (0u64, 0u64);
    let (mut gap_writes_inexact_listed, mut credited_chunks, mut pinned) = (0u64, 0u64, 0u32);
    let mut inexact = ReasonCounts::new();
    let mut left_isolated_maker_credit = 0u64;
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
                        .any(|kinds| kinds[BookEvent::Rest as usize] > 0)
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
        // The resting gaps in a listed market had a book to compute from.
        gap_writes_inexact_listed += verdict
            .inexact
            .iter()
            .filter(|at| at.why == Inexact::RestingGap && args.markets.contains(&at.market))
            .count() as u64;
        // `count_reasons` counts this reason too; this counter is its own, so that the summary line reads no key.
        left_isolated_maker_credit += u64::from(
            verdict
                .inexact
                .iter()
                .any(|at| at.why == Inexact::IsolatedMakerCredit),
        );
        count_reasons(&mut inexact, &verdict);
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
                &args.chain.rpc,
                &ctx,
                account_registry,
                *market,
                mirrored.unwrap_or(storage_book),
                &carried.gaps,
                args.to,
                release(args.to),
            )
            .await?,
        );
    }
    write_jsonl(&args.out.join("book-diff.jsonl"), &diffs)?;
    write_jsonl(&args.out.join("projection.jsonl"), &projections)?;

    // The end state of the gaps and the oracle, against a second import.
    let mut storage = RpcStorage::new(args.chain.rpc.clone(), BlockId::number(args.to));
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
        &args.chain.rpc,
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
    let count = |kind: BookEvent| applied[kind as usize];
    println!(
        "book events applied: takes {} chunk checkpoints {} rests {} cancels {} reduce-only {} settlement calls {}; \
         missed by a dropped book: {missed:?}",
        count(BookEvent::TakeLevel),
        count(BookEvent::MakerChunk),
        count(BookEvent::Rest),
        count(BookEvent::Cancel),
        count(BookEvent::ReduceOnly),
        count(BookEvent::Settlement)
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
        "Isolated maker chunks settled with a known gap {credited_chunks}; transactions left {} {left_isolated_maker_credit}",
        Inexact::IsolatedMakerCredit.name()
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
        mark_differing: rows::marks_differing(&marks),
        margin_compared: compared_margin().count() as u64,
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
