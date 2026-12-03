//! Starting from the chain's own storage when no state this build can use is on disk (`run --import`): none, or one
//! of another reducer's or imported under another config.
//!
//! The import itself is `risex-import`. This module holds what a service adds to it: when an import is
//! allowed at all, the refusal of a state that lacks an order book, and where the imported state is kept so
//! that a crash during catch-up restarts from it and never imports again.

use std::{path::Path, time::Instant};

use alloy::{
    eips::BlockId,
    primitives::B256,
    providers::{Provider, RootProvider},
};
use eyre::{WrapErr, bail, ensure, eyre};
use rise_history::HistoryError;
use rise_source::{BlockSource, RpcSource};
use risex_config::{Emitters, Versions};
use risex_dapp::Risex;
use risex_import::state::{ImportReport, Patient, check_and_import_state, read_relayers};
use risex_layout::{layout::Layout, roots::Roots};
use risex_state::state::State;
use tracing::{info, warn};
use url::Url;

use crate::start::{
    Located, Start, StartFrom, find_start, nothing_to_start_from, reach, refused_to_start_from,
};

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
    /// No state usable on disk (none, or one refused) and `--import` was given: import the chain's state.
    Import,
    /// No state usable on disk and no `--import`: the run ends with this error. When a state was refused it says which
    /// state, why and the way out, and holds the [`Unusable`](crate::start::Unusable) for `downcast_ref`.
    Fail(eyre::Report),
}

/// What to do with what [`locate`](crate::start::locate) found and whether `--import` was given. An import never
/// happens when a state was found, so it can never replace a newer state with an older one. `log` is the event log
/// the start read, for the refusal: it names the block to import after, the log's last state block.
pub fn start_or_import((found, refused): Located, import: bool, log: Option<&Path>) -> Next {
    match (found, refused, import) {
        (Some(start), ..) => Next::Start(Box::new(start)),
        (None, _, true) => Next::Import,
        (None, None, false) => Next::Fail(eyre!(nothing_to_start_from(""))),
        (None, Some(refused), false) => {
            let reached = log.and_then(|log| reach(log).ok().flatten());
            Next::Fail(refused_to_start_from(refused, reached))
        }
    }
}

/// Fails, naming each market and why, when a market was imported without its order book: a service must not
/// run on a state that lacks one (`risex-audit bootstrap` exits 1 and writes no snapshot).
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

/// Fails when the log in `log` has a state past `block`, the import's: the node the import reads is behind the log, and
/// a start from the import would run blocks the log holds. The log's last state block ([`reach`]: the block `locate`
/// would start from, with no replay and whatever its anchors say) is what it has, and is returned: the import is
/// inside a state range of the log exactly when it is that block.
fn refuse_behind_the_log(log: Option<&Path>, block: u64) -> eyre::Result<Option<u64>> {
    let Some(log) = log else { return Ok(None) };
    let reached =
        reach(log).wrap_err_with(|| format!("how far the log {} reaches", log.display()))?;
    if let Some(logged) = reached {
        ensure!(
            logged <= block,
            "the import is at block {block}, and the log's last state is block {logged}: the node is behind the log; \
             import again against a node that has caught up"
        );
    }
    Ok(reached)
}

/// Refuses an imported state that lacks a book, or one the log reaches past (`refuse_behind_the_log`), writes the
/// rest to `out_snapshot`, registers it as an anchor of `log` and starts from that file through [`find_start`].
/// Nothing is written for a refused state. `import_at_tip` asks the log before its reads, and this asks again as the
/// guard. `find_start` needs no config check: the state it reads back is the one just made under the config, and the
/// check that it is the start is the guard below.
///
/// An import is the chain's state, which an anchor is. `find_start` registers one that no state range holds, which is
/// every import past the log's end; one at exactly that end is inside the last range, whose anchor is the old config's,
/// so it is registered here: the old range would run on through the blocks of this run, and the live start that follows
/// (`locate`, which checks a snapshot inside a range against the range's anchor; `find_start` checks no config) would
/// refuse it. A block that already has an anchor of the log is not written over (an anchor is never rewritten): the
/// import fails saying so, with its snapshot kept in `out_snapshot`, and once the anchor is moved aside the next start
/// takes it (or, inside the old range, refuses it, and `serve` imports again, which registers).
pub fn save_and_start(
    state: State,
    report: ImportReport,
    at: ImportAt,
    out_snapshot: &Path,
    log: Option<&Path>,
) -> eyre::Result<(Start, ImportReport)> {
    refuse_failed_books(&report)?;
    let reached = refuse_behind_the_log(log, at.block)?;
    rise_store::write(
        out_snapshot,
        &risex_state::reducer_version(),
        at.chain_id,
        at.block,
        at.hash,
        at.timestamp,
        &state,
    )?;
    if let Some(log) = log
        && reached == Some(at.block)
    {
        rise_history::add_anchor::<Risex>(log, out_snapshot).map_err(|error| {
            let block = at.block;
            // Only a block that has a different anchor is cured by moving it aside; any other error is the disk's or
            // the snapshot's own, and says so.
            let advice = if matches!(error, HistoryError::Anchor { store: None, .. }) {
                "; an anchor is never rewritten, so move the file this error ends with aside, with the indexer \
                 stopped, and start again: the start takes the kept import, or refuses it if it lies in the range of \
                 an anchor of the old config, and then `serve` imports again and `run` needs `--import`"
            } else {
                ""
            };
            eyre::Report::new(error).wrap_err(format!(
                "the import at block {block} is not registered as an anchor of the log{advice}"
            ))
        })?;
    }
    let mut start = find_start(Some(out_snapshot), log)?.ok_or_else(|| {
        eyre!(
            "the imported snapshot {} cannot be read back",
            out_snapshot.display()
        )
    })?;
    ensure!(
        start.from == StartFrom::Own && start.header.block == at.block,
        "the imported snapshot {} is not the state to start from: the start is block {} from {}, the import is \
         block {}",
        out_snapshot.display(),
        start.header.block,
        start.from,
        at.block
    );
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
    /// The contract versions file: a proxy of ours running an implementation it does not list is refused.
    pub versions: &'a Path,
}

/// Imports the chain's state at the newest block of `rpc` and starts from it: see [`save_and_start`]. Runs on
/// the async runtime's own thread and not on a blocking one: the storage reads wait with `block_in_place`,
/// which needs a multi-thread runtime.
pub async fn import_at_tip(
    provider: &RootProvider,
    rpc: &Url,
    emitters: &Emitters,
    files: ImportFiles<'_>,
    (out_snapshot, log): (&Path, Option<&Path>),
) -> eyre::Result<Start> {
    let block = provider
        .get_block_number()
        .await
        .wrap_err("eth_blockNumber")?;
    // Before the minutes of reads, not only after them.
    refuse_behind_the_log(log, block)?;
    info!(block, "importing the chain's state");
    let header = RpcSource::new(rpc.clone())
        .block(block)
        .await
        .wrap_err_with(|| format!("header of block {block}"))?;
    let (roots, layout) = (Roots::load(files.roots)?, Layout::load(files.layout)?);
    let relayers = match files.relayers {
        Some(path) => read_relayers(path)?,
        None => {
            warn!("no --relayers: relayer fee tiers are not imported");
            Vec::new()
        }
    };
    let started = Instant::now();
    let mut storage = Patient::new(rpc.clone(), BlockId::hash_canonical(header.hash));
    let versions = Versions::load(files.versions, emitters)?;
    let (state, report) = check_and_import_state(
        &mut storage,
        emitters,
        &versions,
        (&roots, &layout),
        &relayers,
        block,
    )?;
    let at = ImportAt {
        chain_id: emitters.chain_id(),
        block,
        hash: header.hash,
        timestamp: header.timestamp,
    };
    let (start, report) = save_and_start(state, report, at, out_snapshot, log)?;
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
