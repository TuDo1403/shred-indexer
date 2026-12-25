//! The storage namespaces of the contracts' structs, and a mapping key as a locate step.

use alloy::primitives::{B256, U256};

use crate::locate::Step;

/// The trading account of a market and a user.
pub const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
/// A market's config and open interest.
pub const PERPS_MARKET: &str = "risex.storage.perps.market.PerpsMarket";
/// A market's accumulated funding.
pub const FUNDING_RATE: &str = "risex.storage.perps.market.CompactFundingRate";
/// A collateral token's balances.
pub const TOKEN: &str = "risex.storage.shared.token.Token";
/// The user id counter and the packed addresses.
pub const ACCOUNT_REGISTRY: &str = "risex.storage.shared.account.AccountRegistry";
/// The fee tiers.
pub const FEE: &str = "risex.storage.shared.fee.Fee";
/// A user's active-market bitmaps.
pub const PORTFOLIO: &str = "risex.storage.perps.portfolio.Portfolio";
/// A market's order book.
pub const MARKET_BOOK: &str = "risex.storage.orderbook.MarketBook";
/// The perps oracle's market count and feed ids.
pub const PERPS_ORACLE: &str = "risex.storage.oracles.Perps";
/// The collateral manager's rate-limit buckets.
pub const GUARD: &str = "risex.storage.collateral.Guard";
/// The limit keeper's manager and policy.
pub const LIMIT_KEEPER: &str = "risex.storage.collateral.LimitKeeper";
/// An oracle feed.
pub const FEEDS: &str = "risex.storage.oracles.Feed";
/// The trusted makers and their margin scales (contracts v0.1.32).
pub const TRUSTED_MAKER: &str = "risex.storage.perps.market.TrustedMaker";
/// The spot accounts: what each account's resting orders lock, by market and in total.
pub const SPOT_ACCOUNT: &str = "risex.storage.spot.Account";
/// The spot markets: how many, and the config of each.
pub const SPOT_MARKET: &str = "risex.storage.spot.Market";

/// A mapping key `n` as a locate step: the key word is `n` as a 256-bit number.
pub fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}
