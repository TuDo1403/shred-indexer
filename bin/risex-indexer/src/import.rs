//! Starting from the chain's own storage when nothing is on disk to start from (`run --import`).
//!
//! The import itself is `risex-import`. This module holds what a service adds to it: when an import is
//! allowed at all, the refusal of a state that lacks an order book, and where the imported state is kept so
//! that a crash during catch-up restarts from it and never imports again.

use std::{path::Path, time::Instant};

use alloy::{
    primitives::{Address, B256, U256, uint},
    providers::{Provider, RootProvider},
};
use eyre::{WrapErr, bail, eyre};
use rise_source::{BlockSource, RpcSource};
use risex_config::{Emitters, Versions, load_tokens};
use risex_import::{
    import::{ImportCtx, Storage},
    state::{BootstrapCtx, ImportReport, Patient, import_state, read_relayers},
};
use risex_layout::{layout::Layout, roots::Roots};
use risex_state::state::State;
use tracing::{info, warn};
use url::Url;

use crate::start::{Start, StartFrom, find_start, nothing_to_start_from};

/// The block an import is at, with the node's own chain id, hash and timestamp of it.
#[derive(Debug, Clone, Copy)]
pub struct ImportAt {
    /// Chain id of the state.
    pub chain_id: u64,
    /// The block whose end state is imported.
    pub block: u64,
    /// That block's hash.
    pub hash: B256,
    /// That block's timestamp.
    pub timestamp: u64,
}

/// What a run does about its starting state.
#[derive(Debug)]
pub enum Next {
    /// Start from this state, found on disk (boxed: a state is large, the other variants are not).
    Start(Box<Start>),
    /// Nothing on disk and `--import` was given: import the chain's state.
    Import,
    /// Nothing on disk and no `--import`: the run ends with this message.
    Fail(String),
}

/// What to do with what [`find_start`] found and whether `--import` was given. An import never happens when
/// a state was found, so it can never replace a newer state with an older one.
pub fn start_or_import(found: Option<Start>, import: bool) -> Next {
    match (found, import) {
        (Some(start), _) => Next::Start(Box::new(start)),
        (None, true) => Next::Import,
        (None, false) => Next::Fail(nothing_to_start_from("")),
    }
}

/// Fails, naming each market and why, when a market was imported without its order book: a service must not
/// run on a state that lacks one (`risex-audit bootstrap` writes it and exits 1, for inspection).
pub fn refuse_failed_books(report: &ImportReport) -> eyre::Result<()> {
    if report.books_failed.is_empty() {
        return Ok(());
    }
    let books: Vec<String> = report
        .books_failed
        .iter()
        .map(|(market, why)| format!("market {market}: {why}"))
        .collect();
    bail!("the import has no order book for {}", books.join("; "))
}

/// Imports the state at `at` through `storage` and starts from it: see [`save_and_start`].
pub fn import_start(
    storage: &mut impl Storage,
    ctx: &BootstrapCtx<'_>,
    at: ImportAt,
    out_snapshot: &Path,
    log: Option<&Path>,
) -> eyre::Result<(Start, ImportReport)> {
    let (state, report) = import_state(storage, ctx)?;
    save_and_start(state, report, at, out_snapshot, log)
}

/// The EIP-1967 slot a proxy keeps its implementation's address in.
const IMPLEMENTATION_SLOT: U256 =
    uint!(0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc_U256);

/// Refuses an import of a chain whose tracked proxies run an implementation `versions` does not list at
/// `block`. A run stops on the `Upgraded` log of an upgrade it follows; this is the check for one that happened
/// while nothing was following, read once at the start.
pub fn check_implementations(
    storage: &mut impl Storage,
    emitters: &Emitters,
    versions: &Versions,
    block: u64,
) -> eyre::Result<()> {
    for proxy in emitters.addresses() {
        // A collateral token is not a contract of ours, and Circle's proxy keeps its implementation elsewhere.
        if emitters.is_token(&proxy) {
            continue;
        }
        let name = emitters.name(&proxy).unwrap_or("an unnamed emitter");
        let word = storage.words(proxy, &[IMPLEMENTATION_SLOT])?;
        let word = word
            .first()
            .ok_or_else(|| eyre!("no implementation word for {name}"))?;
        let implementation = Address::from_word(B256::from(*word));
        if !versions.known_implementation(block, name, implementation) {
            bail!(
                "at block {block} {name} runs {implementation}, which config/versions.toml does not list"
            );
        }
    }
    Ok(())
}

/// Refuses an imported state that lacks a book, writes the rest to `out_snapshot`, and starts from that file
/// through [`find_start`], which with `log` also registers it there as an anchor. Nothing is written for a
/// refused state.
pub fn save_and_start(
    state: State,
    report: ImportReport,
    at: ImportAt,
    out_snapshot: &Path,
    log: Option<&Path>,
) -> eyre::Result<(Start, ImportReport)> {
    refuse_failed_books(&report)?;
    rise_store::write(
        out_snapshot,
        &risex_state::reducer_version(),
        at.chain_id,
        at.block,
        at.hash,
        at.timestamp,
        &state,
    )?;
    let mut start = find_start(Some(out_snapshot), log)?.ok_or_else(|| {
        eyre!(
            "the imported snapshot {} cannot be read back",
            out_snapshot.display()
        )
    })?;
    start.from = StartFrom::Import;
    Ok((start, report))
}

/// The files an import reads besides the config: where each field lives in storage, and the relayers.
#[derive(Debug, Clone, Copy)]
pub struct ImportFiles<'a> {
    /// The storage roots (`audit/roots.toml`).
    pub roots: &'a Path,
    /// The storage layout (`audit/layout/layout.json`).
    pub layout: &'a Path,
    /// Addresses, one per line, that may hold a relayer fee tier.
    pub relayers: Option<&'a Path>,
    /// The contract versions file: a tracked proxy running an implementation it does not list is refused.
    pub versions: &'a Path,
}

/// Imports the chain's state at the newest block of `rpc` and starts from it: see [`import_start`]. Runs on
/// the async runtime's own thread and not on a blocking one: the storage reads wait with `block_in_place`,
/// which needs a multi-thread runtime.
pub async fn import_at_tip(
    provider: &RootProvider,
    rpc: &Url,
    emitters: &Emitters,
    config: &Path,
    files: ImportFiles<'_>,
    (out_snapshot, log): (&Path, Option<&Path>),
) -> eyre::Result<Start> {
    let block = provider
        .get_block_number()
        .await
        .wrap_err("eth_blockNumber")?;
    info!(block, "nothing to start from: importing the chain's state");
    let header = RpcSource::new(rpc.clone())
        .block(block)
        .await
        .wrap_err_with(|| format!("header of block {block}"))?;
    let (roots, layout) = (Roots::load(files.roots)?, Layout::load(files.layout)?);
    let contracts = emitters.contracts()?;
    let tokens: Vec<(Address, u8)> = load_tokens(config)?.into_iter().collect();
    let balance_slots: Vec<(Address, u64)> = tokens
        .iter()
        .filter_map(|(token, _)| Some((*token, emitters.token_balance_slot(token)?)))
        .collect();
    let relayers = match files.relayers {
        Some(path) => read_relayers(path)?,
        None => {
            warn!("no --relayers: relayer fee tiers are not imported");
            Vec::new()
        }
    };
    let ctx = BootstrapCtx {
        import: ImportCtx {
            roots: &roots,
            layout: &layout,
            orders_manager: contracts.orders_manager,
            perps_manager: contracts.perps_manager,
            account_registry: contracts.account_registry,
        },
        contracts,
        tokens: &tokens,
        balance_slots: &balance_slots,
        relayers: &relayers,
    };
    let started = Instant::now();
    let mut storage = Patient::new(rpc.clone(), block);
    check_implementations(
        &mut storage,
        emitters,
        &Versions::load(files.versions, emitters)?,
        block,
    )?;
    let at = ImportAt {
        chain_id: emitters.chain_id(),
        block,
        hash: header.hash,
        timestamp: header.timestamp,
    };
    let (start, report) = import_start(&mut storage, &ctx, at, out_snapshot, log)?;
    info!(
        block,
        users = report.users,
        markets = report.markets,
        positions = report.positions,
        books = report.books,
        requests = storage.requests(),
        seconds = started.elapsed().as_secs(),
        "imported"
    );
    Ok(start)
}
