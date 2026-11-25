//! The storage namespaces of the contracts' structs, and the two small helpers every storage reader uses:
//! a mapping key as a locate step and a signed member's decoding.

use alloy::primitives::{B256, U256};
use risex_layout::locate::Step;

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

/// A signed storage member of `bytes` bytes as `i128`.
pub fn signed(raw: U256, bytes: u32) -> i128 {
    let unused = 128 - 8 * bytes;
    ((raw.to::<u128>() << unused) as i128) >> unused
}

/// A mapping key `n` as a locate step: the key word is `n` as a 256-bit number.
pub fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}
