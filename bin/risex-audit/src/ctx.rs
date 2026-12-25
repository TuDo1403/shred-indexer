//! What more than one command shares: the fixed inputs of verification, the storage namespaces of the
//! contracts' structs, the signed-member decoding and the test for a finding.

use std::{collections::HashMap, path::Path};

use alloy::primitives::Address;
use eyre::WrapErr;
use risex_config::Emitters;
use risex_state::state::{Contracts, State};

use risex_layout::fields::Slots;
use risex_layout::layout::Layout;
use risex_layout::roots::Roots;

pub(crate) use risex_layout::{
    decode::signed,
    ns::{
        ACCOUNT_REGISTRY, FEE, FUNDING_RATE, GUARD, LIMIT_KEEPER, PERPS_MARKET, TOKEN,
        TRADING_ACCOUNT, key,
    },
};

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
    /// Fails when the config does not name one of the eleven contracts the reducer listens to.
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

    /// Where the fields of one account or one market sit, by the layout files every reader of storage shares.
    pub(crate) const fn slots(&self) -> Slots<'a> {
        Slots {
            roots: self.roots,
            layout: self.layout,
            perps_manager: self.contracts.perps_manager,
            collateral_manager: self.contracts.collateral_manager,
        }
    }
}

/// Reads a RISEx snapshot, naming `path` in the error.
pub(crate) fn read_snapshot(path: &Path) -> eyre::Result<(rise_store::Header, State)> {
    rise_store::read(path, &risex_state::reducer_version())
        .wrap_err_with(|| format!("reading {}", path.display()))
}

/// Makes an output directory, naming `path` in the error.
pub(crate) fn make_dir(path: &Path) -> eyre::Result<()> {
    std::fs::create_dir_all(path).wrap_err_with(|| format!("creating {}", path.display()))
}

/// Makes an output file, naming `path` in the error.
pub(crate) fn make_file(path: &Path) -> eyre::Result<std::fs::File> {
    std::fs::File::create(path).wrap_err_with(|| format!("creating {}", path.display()))
}

/// The eleven contracts the reducer acts on.
pub(crate) const fn listened(c: &Contracts) -> [Address; 11] {
    [
        c.perps_manager,
        c.orders_manager,
        c.collateral_manager,
        c.collateral_limit_keeper,
        c.fee_manager,
        c.funding,
        c.account_registry,
        c.oracle,
        c.stork,
        c.spot_manager,
        c.token_manager,
    ]
}

/// Whether a log of `address` that does not decode is a finding: one of the eleven contracts the reducer acts
/// on, or, when the config is at hand, any contract of ours it names ([`Emitters::ours`]). With the live config
/// that is the live run's rule; without it, the eleven alone miss only the emitters whose events the reducer does
/// not apply (a router). The union means a config that does not match the snapshot can widen the rule but never
/// empty it.
pub(crate) fn is_finding(
    contracts: &Contracts,
    emitters: Option<&Emitters>,
    address: &Address,
) -> bool {
    listened(contracts).contains(address) || emitters.is_some_and(|e| e.ours(address).is_some())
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
