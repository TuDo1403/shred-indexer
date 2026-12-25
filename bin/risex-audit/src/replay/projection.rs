use alloy::eips::BlockId;
use std::collections::{BTreeMap, BTreeSet};

use alloy::{
    primitives::{Address, U256},
    providers::RootProvider,
};
use eyre::eyre;
use futures_util::{StreamExt, TryStreamExt, stream};
use rise_source::TxLogs;
use risex_abi::{Event, RisexEventsEvents as Ev, decode};
use risex_state::{
    book::{Book, ProjectedChunk},
    gaps::GapBook,
    projection::project,
    sol::{LibOrderBookQuote::quoteMakerFill, LibTick::toPriceUnchecked},
    state::Contracts,
};
use url::Url;

use crate::{
    chain::view,
    ctx::VerifyCtx,
    verify::{BookEvent, book_event},
};
use risex_import::import::RpcStorage;

use super::rows::ProjectionRow;
use super::{
    CONCURRENT_FETCHES, ProjectedFillChunkV2, getAddressCall, getPositionCall,
    getProjectedFillChunksV2Call, margin::stored_position,
};

/// The order-book events of the listed markets in one transaction, by market and kind (see
/// [`book_event`]).
pub(super) fn book_events(
    tx: &TxLogs,
    ctx: &VerifyCtx<'_>,
    markets: &[u16],
) -> BTreeMap<u16, [u64; BookEvent::COUNT]> {
    let mut counts: BTreeMap<u16, [u64; BookEvent::COUNT]> = BTreeMap::new();
    for log in &tx.logs {
        let Ok(event) = decode(log) else { continue };
        if let Some((market, kind)) = book_event(&ctx.contracts, &log.address, &event)
            && markets.contains(&market)
        {
            counts.entry(market).or_default()[kind as usize] += 1;
        }
    }
    counts
}

/// Whether the transaction logs a Stork update and, after it, an event of a path that reads the oracle:
/// the one case where the contract's transaction pin and the mirror can see different Stork values
/// (M§2.2).
pub(super) fn reads_oracle_after_stork(tx: &TxLogs, c: &Contracts) -> bool {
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

/// Compares the projection of every user holding an order in `book` with the contract's views at `block`,
/// whose contracts `release` the slice of a partial reduce ([`risex_state::releases_isolated`]) or not.
#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub(super) async fn compare_projection(
    provider: &RootProvider,
    rpc: &Url,
    ctx: &VerifyCtx<'_>,
    registry: Address,
    market: u16,
    book: &Book,
    gaps: &GapBook,
    block: u64,
    release: bool,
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

    let mut storage = RpcStorage::new(rpc.clone(), BlockId::number(block));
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
                release,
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
