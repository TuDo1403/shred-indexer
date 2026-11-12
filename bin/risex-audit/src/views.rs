//! `views`: compares the views computed from a snapshot (`risex-views`) with the contract's views at the
//! snapshot's block, for every account and every market, through Multicall3.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::Instant,
};

use alloy::{
    eips::BlockNumberOrTag,
    primitives::{Address, Bytes, I256, U256, address},
    providers::{Provider, RootProvider},
    sol,
    sol_types::SolCall,
};
use eyre::{WrapErr, ensure, eyre};
use futures_util::{StreamExt, TryStreamExt, stream};
use risex_indexer::config::Emitters;
use risex_state::{ids::Side, margin::Health, state::State};
use risex_views::{
    AccountView, MarketLeg, MarketView, Unknown, account_view, market_view, size_until_price,
    sweep, unhealthy,
};
use serde::Serialize;
use serde_json::json;
use url::Url;

use crate::{
    import::retry,
    replay::{
        active_markets, getActiveMarketsCall, getCrossMarginBalanceCall, getPerpsPricesCall,
        getTotalCrossInitialMarginCall, getTotalCrossMaintenanceMarginCall,
        getTotalCrossUnsettledUsdcCall, getTotalIsolatedMarginUsageCall,
        getTotalTokenBalanceInUSDCCall, view, write_jsonl,
    },
};

sol! {
    struct Call3 {
        address target;
        bool allowFailure;
        bytes callData;
    }
    struct Answer {
        bool success;
        bytes returnData;
    }
    function aggregate3(Call3[] calldata calls) external payable returns (Answer[] memory returnData);

    function getBestPrice(address protocol, uint16 marketId, uint8 side, uint64 stepPrice)
        external view returns (uint256);
    function getTotalSizeUntilPrice(
        address protocol, uint16 marketId, uint8 side, uint256 price, uint64 stepPrice
    ) external view returns (uint256);
    function getPerpsExternalMarkPrice(uint16 marketId) external view returns (uint256);
    function getFundingPayments(uint16 marketId)
        external view returns (int128 accumulated, int96 currentFundingRate, uint32 lastUpdatedAt);
}

const MULTICALL3: Address = address!("cA11bde05977b3631167028862bE2a173976CA11");
/// Calls per `aggregate3`: the risk bot's limit under a 50M `eth_call` gas cap.
const BATCH: usize = 250;
/// `aggregate3` requests in flight.
const IN_FLIGHT: usize = 16;
/// View calls per account in the first round; the Cross balance needs the collateral and is a second one.
const ACCOUNT_CALLS: usize = 6;
/// View calls per market.
const MARKET_CALLS: usize = 7;

/// One number that differs between a local view and the chain's.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ViewRow {
    /// `"account"` or `"market"`.
    pub kind: &'static str,
    /// The user id or the market id.
    pub key: u32,
    /// The number's name.
    pub field: &'static str,
    /// The local view's value; `"none"` when it has none.
    pub local: String,
    /// The chain's answer; `"revert"` when the view reverted.
    pub chain: String,
}

/// What the `views` command found.
#[derive(Debug, Default, Serialize)]
pub struct ViewsReport {
    /// The block the chain's views were read at: the snapshot's, unless a control named another.
    pub block: u64,
    /// Accounts compared: every swept account and every other registered account.
    pub accounts: u64,
    /// Accounts the sweep found: those with a position, an order or a collateral balance.
    pub accounts_swept: u64,
    /// Swept accounts the registry mirror has no address for: not compared, and the command fails.
    pub accounts_without_address: u64,
    /// Accounts with a number the state does not know, by the first reason.
    pub accounts_unknown: BTreeMap<&'static str, u64>,
    /// Account numbers compared.
    pub numbers_compared: u64,
    /// Of those, different.
    pub numbers_different: u64,
    /// Markets compared.
    pub markets: u16,
    /// Market numbers compared.
    pub market_numbers_compared: u64,
    /// Of those, different.
    pub market_numbers_different: u64,
    /// Accounts whose local Cross health is not healthy.
    pub unhealthy_local: u64,
    /// Accounts whose `getCrossMarginBalance` is below `getTotalCrossMaintenanceMargin`.
    pub unhealthy_chain: u64,
    /// Isolated positions whose local health is not healthy. The chain has no view of it.
    pub unhealthy_isolated_local: u64,
    /// Active markets over all accounts.
    pub legs: u64,
    /// Isolated positions with a size.
    pub isolated_positions: u64,
    /// Pending maker chunks in all books, and the accounts they belong to.
    pub pending_chunks: u64,
    /// Accounts with at least one pending chunk.
    pub accounts_with_pending_chunks: u64,
    /// Markets with no mark at the snapshot's block time.
    pub markets_without_mark: u16,
    /// Markets with no order-book mirror.
    pub markets_without_book: u16,
    /// Calls that failed inside a batch and were asked again alone.
    pub calls_asked_alone: u64,
    /// Wall time of `sweep` alone on the loaded state, milliseconds.
    pub sweep_ms: u64,
    /// The same in microseconds.
    pub sweep_us: u64,
}

impl ViewsReport {
    /// Whether the command exits non-zero: a number differs, a number was skipped as unknown (an
    /// account's, or a market's best prices and depth for want of a book), a swept account has no
    /// address, or nothing was compared at all.
    pub fn failed(&self) -> bool {
        self.numbers_different != 0
            || self.market_numbers_different != 0
            || !self.accounts_unknown.is_empty()
            || self.markets_without_book != 0
            || self.accounts_without_address != 0
            || self.numbers_compared + self.market_numbers_compared == 0
    }
}

/// The chain's answers for one account. `None` = the view reverted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChainAccount {
    /// `getTotalTokenBalanceInUSDC`.
    pub collateral: Option<I256>,
    /// The markets set in `getActiveMarkets`.
    pub active: Option<Vec<u16>>,
    /// `getTotalCrossInitialMargin`.
    pub im: Option<U256>,
    /// `getTotalCrossMaintenanceMargin`.
    pub mm: Option<U256>,
    /// `getTotalCrossUnsettledUsdc`.
    pub unsettled: Option<I256>,
    /// `getTotalIsolatedMarginUsage`.
    pub usage: Option<U256>,
    /// `getCrossMarginBalance` of [`ChainAccount::collateral`].
    pub cross_balance: Option<I256>,
}

/// The chain's answers for one market. `None` = the view reverted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChainMarket {
    /// `getPerpsPrices`: index, mark, impact bid, impact ask.
    pub prices: Option<[U256; 4]>,
    /// `getPerpsExternalMarkPrice`.
    pub external_mark: Option<U256>,
    /// `getBestPrice` of the bids and of the asks; 0 for an empty side.
    pub best: [Option<U256>; 2],
    /// `getFundingPayments`: accumulated, current rate, last update.
    pub funding: Option<(i128, i128, u32)>,
    /// `getTotalSizeUntilPrice` of the bids and of the asks, each to its bound.
    pub depth: [Option<U256>; 2],
}

/// The outcome of comparing one account or one market.
#[derive(Debug, Default)]
pub struct Compared {
    /// Numbers compared. An account's set of active markets counts as one.
    pub numbers: u64,
    /// The numbers that differ.
    pub rows: Vec<ViewRow>,
}

impl Compared {
    /// Compares one number. A `None` on the chain's side is a revert.
    fn number<T: PartialEq + ToString>(
        &mut self,
        kind: &'static str,
        key: u32,
        field: &'static str,
        local: Option<T>,
        chain: Option<T>,
    ) {
        self.numbers += 1;
        if local != chain {
            let text =
                |value: Option<T>, none: &str| value.map_or(none.to_owned(), |v| v.to_string());
            self.rows.push(ViewRow {
                kind,
                key,
                field,
                local: text(local, "none"),
                chain: text(chain, "revert"),
            });
        }
    }
}

/// Whether the chain's own numbers put the account below maintenance, as the risk bot derives it.
fn unhealthy_on_chain(chain: &ChainAccount) -> Option<bool> {
    let (balance, mm) = chain.cross_balance.zip(chain.mm)?;
    // A margin that does not fit a signed word is above every balance.
    Some(I256::try_from(mm).map_or(true, |mm| balance < mm))
}

/// Pure: one account's view against the decoded chain answers. A number the view does not know is not
/// compared; one it knows where the chain reverts is a difference.
pub fn compare_account(view: &AccountView, chain: &ChainAccount) -> Compared {
    let mut out = Compared::default();
    let key = view.user;
    if let Some(total) = &view.total {
        out.number("account", key, "im", Some(total.im), chain.im);
        out.number("account", key, "mm", Some(total.mm), chain.mm);
        out.number(
            "account",
            key,
            "unsettled",
            Some(total.unsettled),
            chain.unsettled,
        );
        out.number("account", key, "usage", Some(total.usage), chain.usage);
    }
    if let Some(balances) = &view.balances {
        out.number(
            "account",
            key,
            "collateral",
            Some(balances.collateral),
            chain.collateral,
        );
        out.number(
            "account",
            key,
            "crossBalance",
            Some(balances.cross_balance),
            chain.cross_balance,
        );
    }
    if let Some(health) = view.cross_health {
        let local = health != Health::Healthy;
        out.number(
            "account",
            key,
            "unhealthy",
            Some(local),
            unhealthy_on_chain(chain),
        );
    }

    // `getActiveMarkets` prunes its bitmap to the markets that are active after projected fills: a
    // position with a size or an order with open steps (`pruneInactive`, `isProjectedActiveMarket`). So
    // the two sets must be equal. A leg whose book or projection is unknown is left out of both.
    let unsure =
        |leg: &&MarketLeg| matches!(leg.unknown, Some(Unknown::NoBook | Unknown::Projection));
    let skipped: BTreeSet<u16> = view
        .markets
        .iter()
        .filter(unsure)
        .map(|l| l.market)
        .collect();
    let local: BTreeSet<u16> = view
        .markets
        .iter()
        .filter(|leg| leg.position.size != 0 || !leg.buy.is_zero() || !leg.sell.is_zero())
        .map(|leg| leg.market)
        .filter(|market| !skipped.contains(market))
        .collect();
    let on_chain: BTreeSet<u16> = chain.active.iter().flatten().copied().collect();
    let on_chain: BTreeSet<u16> = on_chain.difference(&skipped).copied().collect();
    if skipped.is_empty() {
        out.numbers += 1;
    }
    let state = |active: bool| if active { "active" } else { "not active" };
    for market in local.symmetric_difference(&on_chain) {
        out.rows.push(ViewRow {
            kind: "account",
            key,
            field: "activeMarket",
            local: format!("{market}: {}", state(local.contains(market))),
            chain: match chain.active {
                Some(_) => format!("{market}: {}", state(on_chain.contains(market))),
                None => "revert".to_owned(),
            },
        });
    }
    out
}

/// Pure: one market's view against the decoded chain answers. `depth` is the local open size of the bids
/// and of the asks to the bounds the chain was asked with, `None` when the market has no book: its best
/// prices and depth are then not compared. A view the chain reverts on must be `None` locally.
pub fn compare_market(
    view: &MarketView,
    depth: Option<[U256; 2]>,
    chain: &ChainMarket,
) -> Compared {
    let mut out = Compared::default();
    let key = u32::from(view.market);
    let local = view.prices.map(|p| [p.index, p.mark, p.bid, p.ask]);
    for (n, field) in ["index", "mark", "impactBid", "impactAsk"]
        .into_iter()
        .enumerate()
    {
        out.number(
            "market",
            key,
            field,
            local.map(|p| p[n]),
            chain.prices.map(|p| p[n]),
        );
    }
    out.number(
        "market",
        key,
        "externalMark",
        view.external_mark,
        chain.external_mark,
    );
    let funding = view.funding;
    let on_chain = chain.funding;
    out.number(
        "market",
        key,
        "accumulated",
        Some(funding.accumulated),
        on_chain.map(|f| f.0),
    );
    out.number(
        "market",
        key,
        "currentRate",
        Some(funding.current_rate),
        on_chain.map(|f| f.1),
    );
    out.number(
        "market",
        key,
        "lastUpdatedAt",
        Some(funding.last_updated_at),
        on_chain.map(|f| f.2),
    );
    if let Some(depth) = depth {
        // The contract answers 0 for a side with no open level.
        let best = |price: Option<U256>| Some(price.unwrap_or(U256::ZERO));
        out.number("market", key, "bestBid", best(view.best_bid), chain.best[0]);
        out.number("market", key, "bestAsk", best(view.best_ask), chain.best[1]);
        out.number("market", key, "bidDepth", Some(depth[0]), chain.depth[0]);
        out.number("market", key, "askDepth", Some(depth[1]), chain.depth[1]);
    }
    out
}

/// The first reason a number of the account is unknown.
fn unknown_reason(view: &AccountView) -> Option<&'static str> {
    let leg = view.markets.iter().find_map(|leg| leg.unknown);
    // No stored collateral is the sum's overflow: arithmetic where the contract's reverts.
    let reason = leg.or(view.stored.is_none().then_some(Unknown::Projection))?;
    Some(match reason {
        Unknown::NoMark => "NoMark",
        Unknown::NoBook => "NoBook",
        Unknown::NoGaps => "NoGaps",
        Unknown::Projection => "Projection",
        Unknown::Credit => "Credit",
    })
}

fn call<C: SolCall>(target: Address, call: &C) -> Call3 {
    Call3 {
        target,
        allowFailure: true,
        callData: call.abi_encode().into(),
    }
}

/// The decoded answer of a call; `None` when it reverted.
fn answer<C: SolCall>(data: Option<&Bytes>) -> eyre::Result<Option<C::Return>> {
    data.map(|data| {
        C::abi_decode_returns(data).wrap_err_with(|| format!("decoding {}", C::SIGNATURE))
    })
    .transpose()
}

/// One call on its own: `None` when the node answers that the execution reverted.
async fn alone(provider: &RootProvider, call: &Call3, block: u64) -> eyre::Result<Option<Bytes>> {
    let params = (
        json!({ "to": call.target, "data": call.callData }),
        BlockNumberOrTag::Number(block),
    );
    retry(|| async {
        match provider.raw_request("eth_call".into(), &params).await {
            Ok(data) => Ok(Some(data)),
            Err(e) => match e.as_error_resp() {
                Some(resp) if resp.code == 3 || resp.message.contains("revert") => Ok(None),
                _ => Err(e.into()),
            },
        }
    })
    .await
    .wrap_err_with(|| format!("call on {} at block {block}", call.target))
}

/// The return data of `calls` at `block`, in order; `None` = reverted. Sent as `aggregate3` batches of
/// [`BATCH`]. A call that fails inside a batch is asked again on its own, so that a batch that ran out
/// of gas is not read as a revert; `asked_alone` counts those.
async fn multicall(
    provider: &RootProvider,
    block: u64,
    calls: &[Call3],
) -> eyre::Result<(Vec<Option<Bytes>>, u64)> {
    let batches: Vec<(Vec<Option<Bytes>>, u64)> = stream::iter(calls.chunks(BATCH))
        .map(|batch| async move {
            let request = aggregate3Call {
                calls: batch.to_vec(),
            };
            let answers = view(provider, MULTICALL3, request, block).await?;
            ensure!(
                answers.len() == batch.len(),
                "aggregate3 answered {} of {} calls",
                answers.len(),
                batch.len()
            );
            let (mut out, mut asked_alone) = (Vec::with_capacity(batch.len()), 0);
            for (call, answer) in batch.iter().zip(answers) {
                out.push(if answer.success {
                    Some(answer.returnData)
                } else {
                    asked_alone += 1;
                    alone(provider, call, block).await?
                });
            }
            Ok((out, asked_alone))
        })
        .buffered(IN_FLIGHT)
        .try_collect()
        .await?;
    let asked_alone = batches.iter().map(|(_, n)| n).sum();
    Ok((
        batches.into_iter().flat_map(|(out, _)| out).collect(),
        asked_alone,
    ))
}

/// The views the audit compares: the sweep's, and the view of every registered account the sweep did not
/// find (the state holds nothing for it, so the chain must answer zeros), in ascending user id.
pub fn every_account(state: &State, swept: Vec<AccountView>) -> Vec<AccountView> {
    let found: BTreeSet<u32> = swept.iter().map(|view| view.user).collect();
    let mut views = swept;
    views.extend(
        state
            .accounts()
            .filter(|(user, _)| !found.contains(user))
            .map(|(user, _)| account_view(state, user)),
    );
    views.sort_unstable_by_key(|view| view.user);
    views
}

/// Arguments of the `views` command.
#[derive(Debug, clap::Args)]
pub struct ViewsArgs {
    /// Config file naming the contracts.
    #[arg(long)]
    pub config: PathBuf,
    /// The snapshot whose views are compared, at its own block.
    #[arg(long)]
    pub snapshot: PathBuf,
    /// Archive RPC endpoint.
    #[arg(long)]
    pub rpc: Url,
    /// Directory for `views.jsonl` (the differing numbers) and `report.json`.
    #[arg(long)]
    pub out: PathBuf,
    /// Control: read the chain's views at this block instead of the snapshot's own. Numbers must differ.
    #[arg(long)]
    pub block: Option<u64>,
}

/// The chain's answers for every account of `accounts`, in order.
async fn chain_accounts(
    provider: &RootProvider,
    block: u64,
    (perps, collateral): (Address, Address),
    accounts: &[Address],
    report: &mut ViewsReport,
) -> eyre::Result<Vec<ChainAccount>> {
    let calls: Vec<Call3> = accounts
        .iter()
        .flat_map(|&account| {
            [
                call(collateral, &getTotalTokenBalanceInUSDCCall { account }),
                call(perps, &getActiveMarketsCall { account }),
                call(perps, &getTotalCrossInitialMarginCall { account }),
                call(perps, &getTotalCrossMaintenanceMarginCall { account }),
                call(perps, &getTotalCrossUnsettledUsdcCall { account }),
                call(perps, &getTotalIsolatedMarginUsageCall { account }),
            ]
        })
        .collect();
    let (answers, asked_alone) = multicall(provider, block, &calls).await?;
    report.calls_asked_alone += asked_alone;
    let mut chain: Vec<ChainAccount> = answers
        .chunks(ACCOUNT_CALLS)
        .map(|a| {
            Ok(ChainAccount {
                collateral: answer::<getTotalTokenBalanceInUSDCCall>(a[0].as_ref())?,
                active: answer::<getActiveMarketsCall>(a[1].as_ref())?
                    .map(|bitmaps| active_markets(&bitmaps)),
                im: answer::<getTotalCrossInitialMarginCall>(a[2].as_ref())?,
                mm: answer::<getTotalCrossMaintenanceMarginCall>(a[3].as_ref())?,
                unsettled: answer::<getTotalCrossUnsettledUsdcCall>(a[4].as_ref())?,
                usage: answer::<getTotalIsolatedMarginUsageCall>(a[5].as_ref())?,
                cross_balance: None,
            })
        })
        .collect::<eyre::Result<_>>()?;

    // The Cross balance takes the collateral as an argument: the value just read, as the bot passes it.
    let with_collateral: Vec<(usize, Call3)> = chain
        .iter()
        .enumerate()
        .filter_map(|(n, c)| {
            let request = getCrossMarginBalanceCall {
                totalTokenBalanceInUSDC: c.collateral?,
                account: accounts[n],
            };
            Some((n, call(perps, &request)))
        })
        .collect();
    let calls: Vec<Call3> = with_collateral.iter().map(|(_, c)| c.clone()).collect();
    let (answers, asked_alone) = multicall(provider, block, &calls).await?;
    report.calls_asked_alone += asked_alone;
    for ((n, _), data) in with_collateral.iter().zip(&answers) {
        chain[*n].cross_balance = answer::<getCrossMarginBalanceCall>(data.as_ref())?;
    }
    Ok(chain)
}

/// The bounds `getTotalSizeUntilPrice` is asked with: one percent inside the mark on each side, so the
/// bound cuts through the book; the whole side when the market has no mark.
fn depth_bounds(view: &MarketView) -> [U256; 2] {
    view.prices.map_or([U256::ZERO, U256::MAX], |p| {
        [
            p.mark * U256::from(99) / U256::from(100),
            p.mark * U256::from(101) / U256::from(100),
        ]
    })
}

/// Compares every market's view with the chain's.
async fn compare_markets(
    provider: &RootProvider,
    block: u64,
    emitters: &Emitters,
    state: &State,
    report: &mut ViewsReport,
) -> eyre::Result<Vec<ViewRow>> {
    let address = |name: &str| {
        emitters
            .address(name)
            .ok_or_else(|| eyre!("config has no `{name}` emitter"))
    };
    let (perps, orders) = (address("perps_manager")?, address("orders_manager")?);
    let (oracle, funding) = (address("oracle")?, address("funding")?);
    let mut ids: Vec<u16> = state.markets().map(|(id, _)| id).collect();
    ids.sort_unstable();
    let views: Vec<MarketView> = ids
        .iter()
        .filter_map(|&id| market_view(state, id))
        .collect();

    let calls: Vec<Call3> = views
        .iter()
        .flat_map(|v| {
            let id = v.market;
            let step_price = state.market(id).map_or(0, |m| m.step_price);
            let bounds = depth_bounds(v);
            let best = |side: Side| getBestPriceCall {
                protocol: perps,
                marketId: id,
                side: side as u8,
                stepPrice: step_price,
            };
            let depth = |side: Side| getTotalSizeUntilPriceCall {
                protocol: perps,
                marketId: id,
                side: side as u8,
                price: bounds[side as usize],
                stepPrice: step_price,
            };
            [
                call(oracle, &getPerpsPricesCall { marketId: id }),
                call(oracle, &getPerpsExternalMarkPriceCall { marketId: id }),
                call(orders, &best(Side::Buy)),
                call(orders, &best(Side::Sell)),
                call(funding, &getFundingPaymentsCall { marketId: id }),
                call(orders, &depth(Side::Buy)),
                call(orders, &depth(Side::Sell)),
            ]
        })
        .collect();
    let (answers, asked_alone) = multicall(provider, block, &calls).await?;
    report.calls_asked_alone += asked_alone;

    let mut rows = Vec::new();
    for (v, a) in views.iter().zip(answers.chunks(MARKET_CALLS)) {
        let chain = ChainMarket {
            prices: answer::<getPerpsPricesCall>(a[0].as_ref())?.map(|p| {
                [
                    p.indexPrice,
                    p.markPrice,
                    p.impactBidPrice,
                    p.impactAskPrice,
                ]
            }),
            external_mark: answer::<getPerpsExternalMarkPriceCall>(a[1].as_ref())?,
            best: [
                answer::<getBestPriceCall>(a[2].as_ref())?,
                answer::<getBestPriceCall>(a[3].as_ref())?,
            ],
            funding: answer::<getFundingPaymentsCall>(a[4].as_ref())?
                .map(|f| {
                    // An int96 always fits.
                    let rate = i128::try_from(f.currentFundingRate)?;
                    Ok::<_, eyre::Report>((f.accumulated, rate, f.lastUpdatedAt))
                })
                .transpose()?,
            depth: [
                answer::<getTotalSizeUntilPriceCall>(a[5].as_ref())?,
                answer::<getTotalSizeUntilPriceCall>(a[6].as_ref())?,
            ],
        };
        let bounds = depth_bounds(v);
        let depth = size_until_price(state, v.market, Side::Buy, bounds[0])
            .zip(size_until_price(state, v.market, Side::Sell, bounds[1]))
            .map(|(bids, asks)| [bids, asks]);
        let compared = compare_market(v, depth, &chain);
        report.markets += 1;
        report.markets_without_mark += u16::from(v.prices.is_none());
        report.markets_without_book += u16::from(depth.is_none());
        report.market_numbers_compared += compared.numbers;
        report.market_numbers_different += compared.rows.len() as u64;
        rows.extend(compared.rows);
    }
    Ok(rows)
}

/// Runs the `views` command. `Ok(false)` when the report [`ViewsReport::failed`].
pub async fn run(args: ViewsArgs) -> eyre::Result<bool> {
    let emitters = Emitters::load(&args.config)?;
    let address = |name: &str| {
        emitters
            .address(name)
            .ok_or_else(|| eyre!("config has no `{name}` emitter"))
    };
    let contracts = (address("perps_manager")?, address("collateral_manager")?);
    let (header, mut state) = risex_store::read(&args.snapshot)
        .wrap_err_with(|| format!("reading {}", args.snapshot.display()))?;
    // The views are those of the snapshot's block: feed freshness is judged at its timestamp. An imported
    // snapshot does not carry it (the follower sets it with the next block).
    state.begin_block(header.timestamp);
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.rpc.clone());
    let block = args.block.unwrap_or(header.block);
    let mut report = ViewsReport {
        block,
        ..ViewsReport::default()
    };

    let started = Instant::now();
    let views = sweep(&state);
    let elapsed = started.elapsed();
    (report.sweep_ms, report.sweep_us) = (elapsed.as_millis() as u64, elapsed.as_micros() as u64);
    eprintln!("swept {} accounts in {elapsed:?}", views.len());
    report.accounts_swept = views.len() as u64;
    let views = every_account(&state, views);

    let known: Vec<(&AccountView, Address)> = views
        .iter()
        .filter_map(|view| Some((view, state.account(view.user)?)))
        .collect();
    report.accounts = known.len() as u64;
    report.accounts_without_address = (views.len() - known.len()) as u64;
    let unhealthy = unhealthy(&views);
    report.unhealthy_local = unhealthy
        .iter()
        .filter(|(_, market, _)| market.is_none())
        .count() as u64;
    report.unhealthy_isolated_local = unhealthy.len() as u64 - report.unhealthy_local;
    let mut makers = BTreeSet::new();
    for (_, book) in state.books() {
        for (maker, _) in book.projected_fills().unwrap_or_default() {
            report.pending_chunks += 1;
            makers.insert(maker.owner());
        }
    }
    report.accounts_with_pending_chunks = makers.len() as u64;

    let addresses: Vec<Address> = known.iter().map(|(_, account)| *account).collect();
    let chain = chain_accounts(&provider, block, contracts, &addresses, &mut report).await?;
    eprintln!("read the views of {} accounts", chain.len());
    let mut rows = Vec::new();
    for ((view, _), chain) in known.iter().zip(&chain) {
        if let Some(reason) = unknown_reason(view) {
            *report.accounts_unknown.entry(reason).or_default() += 1;
        }
        report.legs += view.markets.len() as u64;
        report.isolated_positions += view
            .markets
            .iter()
            .filter(|leg| leg.isolated.is_some())
            .count() as u64;
        report.unhealthy_chain += u64::from(unhealthy_on_chain(chain) == Some(true));
        let compared = compare_account(view, chain);
        report.numbers_compared += compared.numbers;
        report.numbers_different += compared.rows.len() as u64;
        rows.extend(compared.rows);
    }
    rows.extend(compare_markets(&provider, block, &emitters, &state, &mut report).await?);

    std::fs::create_dir_all(&args.out)
        .wrap_err_with(|| format!("creating {}", args.out.display()))?;
    write_jsonl(&args.out.join("views.jsonl"), &rows)?;
    let text = serde_json::to_string_pretty(&report)?;
    std::fs::write(args.out.join("report.json"), &text)?;
    println!("{text}");
    Ok(!report.failed())
}
