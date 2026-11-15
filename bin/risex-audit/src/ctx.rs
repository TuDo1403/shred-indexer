//! What `verify`, `replay`, `bootstrap` and `import` share: the fixed inputs of verification, the storage
//! namespaces of the contracts' structs, and the signed-member decoding.

use std::collections::HashMap;

use alloy::primitives::{Address, B256, U256};
use risex_config::Emitters;
use risex_state::state::Contracts;

use crate::{layout::Layout, locate::Step, resolve::Roots};

pub(crate) const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
pub(crate) const PERPS_MARKET: &str = "risex.storage.perps.market.PerpsMarket";
pub(crate) const FUNDING_RATE: &str = "risex.storage.perps.market.CompactFundingRate";
pub(crate) const TOKEN: &str = "risex.storage.shared.token.Token";
pub(crate) const ACCOUNT_REGISTRY: &str = "risex.storage.shared.account.AccountRegistry";
pub(crate) const FEE: &str = "risex.storage.shared.fee.Fee";
pub(crate) const PORTFOLIO: &str = "risex.storage.perps.portfolio.Portfolio";
pub(crate) const MARKET_BOOK: &str = "risex.storage.orderbook.MarketBook";
pub(crate) const PERPS_ORACLE: &str = "risex.storage.oracles.Perps";
pub(crate) const FEEDS: &str = "risex.storage.oracles.Feed";

/// The fixed inputs of verification.
#[derive(Debug, Clone, Copy)]
pub struct VerifyCtx<'a> {
    pub(crate) roots: &'a Roots,
    pub(crate) layout: &'a Layout,
    pub(crate) emitters: &'a Emitters,
    pub(crate) contracts: Contracts,
    pub(crate) tokens: &'a HashMap<Address, u8>,
}

impl<'a> VerifyCtx<'a> {
    /// Fails when the config does not name one of the six contracts the reducer listens to.
    pub fn new(
        roots: &'a Roots,
        layout: &'a Layout,
        emitters: &'a Emitters,
        tokens: &'a HashMap<Address, u8>,
    ) -> eyre::Result<Self> {
        Ok(Self {
            roots,
            layout,
            emitters,
            contracts: emitters.contracts()?,
            tokens,
        })
    }
}

/// A signed storage member of `bytes` bytes as `i128`.
pub(crate) fn signed(raw: U256, bytes: u32) -> i128 {
    let unused = 128 - 8 * bytes;
    ((raw.to::<u128>() << unused) as i128) >> unused
}

/// A mapping key `n` as a locate step: the key word is `n` as a 256-bit number.
pub(crate) fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}

/// The arguments the commands that read the contracts' storage share: what is tracked, where its fields
/// live, and the node to read them from.
#[derive(Debug, clap::Args)]
pub struct ChainArgs {
    /// Config file listing the tracked contracts and the collateral tokens' decimals.
    #[arg(long)]
    pub config: std::path::PathBuf,
    /// Storage roots file (`audit/roots.toml`).
    #[arg(long)]
    pub roots: std::path::PathBuf,
    /// Storage layout file (`audit/layout/layout.json`).
    #[arg(long)]
    pub layout: std::path::PathBuf,
    /// JSON-RPC endpoint: historical state, and `debug_traceTransaction` where the command traces.
    #[arg(long)]
    pub rpc: url::Url,
}

impl ChainArgs {
    /// The tracked emitters, the storage roots and the layout the files name.
    pub fn load(&self) -> eyre::Result<(Emitters, Roots, Layout)> {
        Ok((
            Emitters::load(&self.config)?,
            Roots::load(&self.roots)?,
            Layout::load(&self.layout)?,
        ))
    }
}
