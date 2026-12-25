use alloy::eips::BlockId;
use std::collections::{BTreeMap, BTreeSet};

use alloy::{
    primitives::{Address, U256},
    providers::RootProvider,
};
use eyre::eyre;
use futures_util::{StreamExt, TryStreamExt, stream};
use risex_state::{
    ids::Side,
    margin::{Facts, MarketInput, balances, health, market_facts},
    position::{MarginMode, Position},
    sol::{FixedPointMathLib::mulWad, LibMarginTotals, LibTick::toPriceUnchecked},
    state::Contracts,
};
use url::Url;

use crate::{
    chain::view,
    ctx::{FUNDING_RATE, PERPS_MARKET, VerifyCtx, key, signed},
    verify::Carried,
};
use risex_import::import::{ImportCtx, RpcStorage, Storage, import_maker_scales};
use risex_layout::decode::decode_position;
use risex_layout::locate::{Step, extract, locate};

use super::{
    CONCURRENT_FETCHES, MARGIN_SAMPLE, getActiveMarketsCall, getAddressCall,
    getCrossMarginBalanceCall, getPositionCall, getProjectedRealizedPnlAndFundingCall,
    getStoredTotalTokenBalanceInUSDCByUserIdCall, getTotalCrossInitialMarginCall,
    getTotalCrossMaintenanceMarginCall, getTotalCrossUnsettledUsdcCall,
    getTotalIsolatedMarginUsageCall, getTotalTokenBalanceInUSDCCall, rows::MarginRow,
};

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

/// The stored position of a user at the storage's block, and the market's max leverage: three words in one
/// request, the position read by the decoder `verify` and the import read it by.
pub(super) fn stored_position(
    storage: &mut impl Storage,
    ctx: &VerifyCtx<'_>,
    market: u16,
    user: u32,
) -> eyre::Result<(Position, u8)> {
    let slots = ctx.slots();
    let [size, funding] = slots
        .position(market, user)
        .ok_or_else(|| eyre!("the layout has no position words"))?;
    let max_leverage = [
        Step::Member("marketById"),
        key(market.into()),
        Step::Member("config"),
        Step::Member("maxLeverage"),
    ];
    let leverage = locate(ctx.roots, ctx.layout, PERPS_MARKET, &max_leverage)
        .ok_or_else(|| eyre!("the layout has no member at {max_leverage:?}"))?;
    let words = storage.words(slots.perps_manager, &[size, funding, leverage.slot])?;
    let [first, second, config] = words[..] else {
        eyre::bail!("{} storage words for three slots", words.len())
    };
    Ok((
        decode_position(first, second),
        extract(config, &leverage).to(),
    ))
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
/// market's accumulated funding and maintenance factor (`config`), the account's `margin_scale`. From views, as inputs: the projected
/// position of each market (compared on its own by the projection check), the stored collateral and the
/// pending realized profit.
#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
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
    margin_scale: u32,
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
            margin_scale,
            trading_halted: carried.oracle.trading_halted(market),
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
pub(super) async fn compare_margin(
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
    let sample: Vec<_> = active
        .into_iter()
        .filter(|(_, _, markets)| markets.iter().all(|m| carried.books.contains_key(m)))
        .take(MARGIN_SAMPLE)
        .collect();

    let mut storage = RpcStorage::new(rpc.clone(), BlockId::number(block));
    let import = ImportCtx::new(ctx.roots, ctx.layout, c);
    let scales = import_maker_scales(&mut storage, &import, sample.iter().map(|row| row.0))?;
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
    stream::iter(sample.into_iter().zip(scales))
        .map(|((user, account, markets), scale)| {
            margin_row(
                provider, c, carried, config, block, timestamp, user, account, markets, scale,
            )
        })
        .buffered(CONCURRENT_FETCHES)
        .try_collect()
        .await
}
