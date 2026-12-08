use std::collections::BTreeSet;

use alloy::primitives::{I256, U256};
use risex_state::margin::Health;
use risex_views::{AccountView, MarketLeg, MarketView, Unknown};

use super::ViewRow;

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
pub(super) fn unhealthy_on_chain(chain: &ChainAccount) -> Option<bool> {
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
pub(super) fn unknown_reason(view: &AccountView) -> Option<&'static str> {
    let leg = view.markets.iter().find_map(|leg| leg.unknown);
    // No stored collateral is the sum's overflow: arithmetic where the contract's reverts.
    let reason = leg.or(view.stored.is_none().then_some(Unknown::Projection));
    let Some(reason) = reason else {
        // Every leg known and the stored collateral summed, yet a total is missing: the fold overflowed, and
        // `compare_account` skips those numbers.
        return (view.total.is_none() || view.balances.is_none()).then_some("Overflow");
    };
    Some(match reason {
        Unknown::NoMark => "NoMark",
        Unknown::NoBook => "NoBook",
        Unknown::NoGaps => "NoGaps",
        Unknown::Projection => "Projection",
        Unknown::Credit => "Credit",
    })
}
