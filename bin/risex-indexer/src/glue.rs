//! What the binary knows of RISEx that the engine asks its dapp for: [`RisexGlue`] and the settings of a run
//! that are RISEx's.

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use alloy::{
    primitives::{Address, B256, U256},
    sol_types::SolEvent,
};
use rise_engine::{
    glue::{Gauge, Glue, Plugins, Since, Sound},
    stopped::Stopped,
};
use rise_history::CheckVerdict;
use rise_plugin::Partition;
use rise_source::Block;
use risex_abi::{Event, RisexEvents::Upgraded, RisexEventsEvents};
use risex_config::{Emitters, Versions};
use risex_dapp::{Exact, Risex, write_jsonl};
use risex_state::state::State;
use serde::Serialize;
use std::collections::BTreeMap;
use tracing::{info, warn};

use crate::{grid::confirm_grid, monitor::MonitorOptions, plugins, storage::read_words};

/// How many blocks pass without a storage read after one failed: a minute of blocks at one a second.
const READ_PAUSE_BLOCKS: u64 = 60;

/// The name and help text of each of the four gauges `figures` and `audit` return.
const MARKETS: (&str, &str) = (
    "shred_indexer_markets",
    "Markets the pending state holds. Up to five seconds old.",
);
const WITHOUT_MARK: (&str, &str) = (
    "shred_indexer_markets_without_mark",
    "Of those, markets whose feeds are too old to give a mark: the oracle is down for them.",
);
const NEGATIVE_EQUITY: (&str, &str) = (
    "shred_indexer_accounts_negative_equity",
    "Accounts whose Cross balance or an Isolated position's balance is below zero in the last state the periodic snapshot copied: as old as that snapshot.",
);
const UNKNOWN: (&str, &str) = (
    "shred_indexer_accounts_unknown",
    "Accounts whose risk verdict is unknown in that same state.",
);

/// What a run reads from the node besides blocks, each at the block's hash: the order book's grid and storage words.
pub trait NodeReads {
    /// `(step size, step price)` the order book stores for the perps `market`, at the block with hash
    /// `block` (`getBookConfig`).
    fn book_config(
        &self,
        market: u16,
        block: B256,
    ) -> impl Future<Output = eyre::Result<(u64, u64)>> + Send;

    /// The word of `slot` in `contract` at the end of the block with hash `block` (`eth_getStorageAt`). An
    /// endpoint that cannot say reads none: the marks of the sealed state are then left as they are.
    fn storage_word(
        &self,
        contract: Address,
        slot: U256,
        block: B256,
    ) -> impl Future<Output = eyre::Result<U256>> + Send {
        let _ = (contract, slot, block);
        async { Err(eyre::eyre!("this endpoint reads no storage")) }
    }
}

/// The layout files a run places storage slots with.
#[derive(Debug, Clone)]
pub struct ExactFiles {
    /// The storage roots (`audit/roots.toml`).
    pub roots: PathBuf,
    /// The storage layout (`audit/layout/layout.json`).
    pub layout: PathBuf,
}

/// The markets `state` holds and those among them with no mark at the state's time: a feed older than its
/// maximum age, or never seeded. A loop over tens of markets, made at the tick.
pub fn marks(state: &State) -> (u32, u32) {
    let (mut markets, mut without) = (0, 0);
    for (id, _) in state.markets() {
        markets += 1;
        without += u32::from(state.prices(id).is_none());
    }
    (markets, without)
}

/// Whether the account owes more than it holds: its Cross balance, or an Isolated position's own balance, is
/// below zero. Settled collateral alone is not the test: it is below zero for a healthy account whose open
/// positions' unsettled value covers it. `None` when the balances are unknown.
pub fn below_zero(view: &risex_views::AccountView) -> Option<bool> {
    let balances = view.balances?;
    Some(
        balances.cross_balance.is_negative()
            || view
                .markets
                .iter()
                .any(|leg| leg.isolated.is_some_and(|own| own.balance.is_negative())),
    )
}

/// Accounts of `state` that are [`below_zero`], and accounts whose risk facts are unknown.
/// One pass over every account (`risex_views::sweep`): it runs where a copy of the state is already being
/// written, never on either loop.
pub fn check_accounts(state: &State) -> (u64, u64) {
    let (mut negative, mut unknown) = (0, 0);
    for view in risex_views::sweep(state) {
        match below_zero(&view) {
            Some(below) => negative += u64::from(below),
            None => unknown += 1,
        }
    }
    (negative, unknown)
}

/// What a run's report carries that is RISEx's: its settling of inexact marks and what its sealed side found
/// wrong with the contracts.
#[derive(Debug, Default, Serialize)]
pub struct RisexReport {
    /// Marks of the pending state set from the storage words of their shreds, and marks that stayed.
    pub exact_patched: u64,
    /// See `exact_patched`.
    pub exact_unpatched: u64,
    /// Of `exact_patched`, the gaps restored from what the state held before the mark: the shred did not list
    /// their word.
    pub exact_from_prior: u64,
    /// The same for the sealed state, whose marks are settled from the node's storage at their block.
    pub sealed_exact_patched: u64,
    /// See `sealed_exact_patched`.
    pub sealed_exact_unpatched: u64,
    /// Logs of tracked contracts, in sealed blocks, that did not decode.
    pub undecodable: u64,
    /// Markets opened during the run whose grid the order book did not confirm.
    pub unconfirmed_grids: u64,
    /// Positions the sealed side reported as not exact, by reason.
    pub inexact: BTreeMap<String, u64>,
}

/// What a RISEx run reports.
pub type Report = rise_engine::options::RunReport<RisexReport>;

impl Sound for RisexReport {
    fn sound(&self) -> bool {
        self.undecodable == 0 && self.unconfirmed_grids == 0
    }
}

/// What only the sealed side touches, behind one lock it never contends for: the pending thread never reads it.
#[derive(Debug, Default)]
struct SealedState {
    /// Settles the marks of a block from the node's storage, when the run has the layout files.
    exact: Option<Exact>,
    /// No storage is read for a block before this one: a read just failed after its retries, and asking again
    /// for every block with a mark would hold the sealed side for seconds each, until the node answers.
    reads_paused_until: u64,
    /// Markets of `Risex::opened` already confirmed.
    confirmed: usize,
    /// Logs of tracked contracts that did not decode, and grids the order book did not confirm.
    undecodable: u64,
    unconfirmed_grids: u64,
}

/// RISEx's side of a run: the tracked contracts, the versions file, the chain reads of the sealed side and the
/// settings of the monitor and the exact settling.
#[derive(Debug)]
pub struct RisexGlue<B> {
    books: B,
    /// The tracked contracts: a log of one of them that does not decode is an error.
    tracked: Emitters,
    /// The contract versions file: an `Upgraded` log of a tracked proxy to an implementation it does not list
    /// for that block stops the run, since the reducer may not know the events the new code emits.
    versions: Versions,
    /// Keeps the set of liquidatable accounts current on the pending state, when given: risk's settings, and
    /// risk is on.
    monitor: Option<MonitorOptions>,
    /// The plugins named with `--plugin`, as given: `risk` may be among them. `begin` adds risk when `monitor` is on
    /// and it is not named, so that `monitor` does not build risk twice.
    plugins: Vec<String>,
    /// The share of the route keys this process follows.
    partition: Partition,
    /// Where the plugins' intents and alerts are written: `intents.jsonl` and `alerts.jsonl`, each when its
    /// first line is.
    effects: Option<PathBuf>,
    /// The storage layout files: with them a mark the reducer raises is set from the storage words of its
    /// shred or block (see [`Exact`]). Without them marks stay as the reducer leaves them.
    exact: Option<ExactFiles>,
    sealed: Mutex<SealedState>,
}

impl<B> RisexGlue<B> {
    /// A glue that reads the chain through `books`, with no monitor and no exact settling.
    pub fn new(books: B, tracked: Emitters, versions: Versions) -> Self {
        Self {
            books,
            tracked,
            versions,
            monitor: None,
            plugins: Vec::new(),
            partition: Partition::default(),
            effects: None,
            exact: None,
            sealed: Mutex::default(),
        }
    }

    /// The same, with the liquidatable monitor on the pending state.
    #[must_use]
    pub fn with_monitor(mut self, monitor: Option<MonitorOptions>) -> Self {
        self.monitor = monitor;
        self
    }

    /// The same, with the plugins `names` (those of `plugins::TABLE`) on the pending state.
    #[must_use]
    pub fn with_plugins(mut self, names: Vec<String>) -> Self {
        self.plugins = names;
        self
    }

    /// The same, following `partition` of the route keys.
    #[must_use]
    pub const fn with_partition(mut self, partition: Partition) -> Self {
        self.partition = partition;
        self
    }

    /// The same, with the plugins' intents and alerts written under `dir`.
    #[must_use]
    pub fn with_effects(mut self, dir: Option<PathBuf>) -> Self {
        self.effects = dir;
        self
    }

    /// The same, settling inexact marks with the layout files.
    #[must_use]
    pub fn with_exact(mut self, exact: Option<ExactFiles>) -> Self {
        self.exact = exact;
        self
    }

    /// Whether marks are settled: the shred stream must then keep its storage words.
    pub const fn settles_marks(&self) -> bool {
        self.exact.is_some()
    }

    fn sealed(&self) -> MutexGuard<'_, SealedState> {
        self.sealed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The layout files, read, when the run has them.
    fn load_exact(&self, state: &State) -> eyre::Result<Option<Exact>> {
        self.exact
            .as_ref()
            .map(|files| Exact::load(&files.roots, &files.layout, state.contracts()))
            .transpose()
    }

    /// The `Upgraded` logs in `block` of tracked proxies to an implementation the versions file does not list
    /// for that block, as causes: the new code may emit what the reducer does not know. Checked on the sealed
    /// side only; the pending side never looks.
    fn unknown_upgrades(&self, block: &Block, causes: &mut Vec<Stopped>) {
        for tx in &block.txs {
            for log in &tx.logs {
                if log.topics().first() != Some(&Upgraded::SIGNATURE_HASH) {
                    continue;
                }
                let Some(name) = self.tracked.name(&log.address) else {
                    continue;
                };
                // One that does not decode is already a cause in `causes`.
                let Ok(Event::Risex(RisexEventsEvents::Upgraded(e))) = risex_abi::decode(log)
                else {
                    continue;
                };
                if !self
                    .versions
                    .known_implementation(block.number, name, e.implementation)
                {
                    causes.push(Stopped {
                        block: block.number,
                        tx_index: tx.tx_index,
                        tx_hash: tx.tx_hash,
                        cause: format!(
                            "contracts upgraded at block {}: {name} now runs {}, which config/versions.toml does \
                             not list",
                            block.number, e.implementation
                        ),
                    });
                }
            }
        }
    }
}

impl<B: NodeReads + Send + Sync + 'static> Glue<Risex> for RisexGlue<B> {
    type Report = RisexReport;

    fn begin(&self, pending: &mut Risex, sealed: &Risex) -> eyre::Result<Option<Plugins<Risex>>> {
        // What a shred's words cannot say, the state remembers: the gaps a mark made it forget.
        pending.state.report_forgotten(self.exact.is_some());
        // Only the pending side settles from a shred's words: the sealed side reads the node's storage.
        pending.exact = self.load_exact(&pending.state)?;
        self.sealed().exact = self.load_exact(&sealed.state)?;
        let mut given = self.plugins.clone();
        // `--plugin risk` turns the monitor on too: it is named once.
        if self.monitor.is_some() && !plugins::enabled(&given, &plugins::RISK) {
            given.push(plugins::RISK.name.to_owned());
        }
        let Some(mut plugins) = plugins::plugins(&given, self.monitor.as_ref())? else {
            return Ok(None);
        };
        plugins.options.effects.clone_from(&self.effects);
        plugins.options.partition = self.partition;
        Ok(Some(plugins))
    }

    /// Everything in `block`, just applied, that makes the sealed state untrustworthy: logs of tracked
    /// contracts that did not decode, upgrades of tracked proxies to an implementation the versions file does
    /// not list, new reducer errors, and grids of new markets the order book does not confirm.
    async fn causes(&self, sealed: &Risex, block: &Block, since: Since) -> Vec<Stopped> {
        let mut causes = Vec::new();
        // The logs of tracked contracts that did not decode: the reducer set them aside when it applied the
        // block, and the rows of this block's are the newest ones. It keeps only the most recent
        // `ROWS_KEPT` of every emitter's: when this block alone overflowed them, a tracked one may be gone,
        // and the block's own logs are read again.
        let rows = &sealed.undecodable_rows;
        let added = sealed.undecodable - since.undecodable;
        let mut undecodable = Vec::new();
        if added as usize <= rows.len() {
            for row in rows.iter().skip(rows.len() - added as usize) {
                undecodable.push((
                    row.block,
                    row.tx_index,
                    row.tx,
                    row.address,
                    row.error.clone(),
                ));
            }
        } else {
            for tx in &block.txs {
                for log in &tx.logs {
                    if let Err(error) = risex_abi::decode(log) {
                        undecodable.push((
                            block.number,
                            tx.tx_index,
                            tx.tx_hash,
                            log.address,
                            error.to_string(),
                        ));
                    }
                }
            }
        }
        let (mut tracked_undecodable, mut unconfirmed_grids) = (0, 0);
        for (block, tx_index, tx_hash, address, error) in undecodable {
            // A token emits events the reducer has no use for (a mint, a burn); only its transfers matter.
            if self.tracked.is_token(&address) {
                continue;
            }
            let Some(name) = self.tracked.name(&address) else {
                continue;
            };
            tracked_undecodable += 1;
            causes.push(Stopped {
                block,
                tx_index,
                tx_hash,
                cause: format!("a log of {name} ({address}) does not decode: {error}"),
            });
        }
        self.unknown_upgrades(block, &mut causes);
        // The rows of this block's errors are the newest ones.
        let new = ((sealed.errors - since.errors) as usize).min(sealed.error_rows.len());
        let new = sealed.error_rows.iter().skip(sealed.error_rows.len() - new);
        causes.extend(new.map(|row| Stopped {
            block: row.block,
            tx_index: row.tx_index,
            tx_hash: row.tx,
            cause: row.error.clone(),
        }));
        let confirmed = self.sealed().confirmed;
        for &(market, tx_index, tx_hash) in &sealed.opened[confirmed..] {
            let Some(grid) = sealed.state.market(market) else {
                continue;
            };
            let grid = (grid.step_size, grid.step_price);
            match confirm_grid(&self.books, market, grid, block.hash).await {
                CheckVerdict::Ok => info!(
                    market,
                    ?grid,
                    block = block.number,
                    "new market, grid confirmed"
                ),
                // The live run stops on either: a grid it could not read is not confirmed.
                CheckVerdict::Stop(cause) | CheckVerdict::Abort(cause) => {
                    unconfirmed_grids += 1;
                    causes.push(Stopped {
                        block: block.number,
                        tx_index,
                        tx_hash,
                        cause,
                    });
                }
            }
        }
        let mut state = self.sealed();
        state.confirmed = sealed.opened.len();
        state.undecodable += tracked_undecodable;
        state.unconfirmed_grids += unconfirmed_grids;
        causes
    }

    /// Settles the marks `block` raised from the contracts' storage at its end. A block that raised none
    /// makes no call. A read that fails after its retries leaves the marks, counted as unpatched and logged:
    /// an unsettled mark has never been a cause to stop, and a failed read is no more than that.
    async fn settle(&self, sealed: &mut Risex, block: &Block) {
        if sealed.open.is_empty() {
            return;
        }
        // Taken out for the reads, which wait: nothing else touches it meanwhile.
        let taken = {
            let mut state = self.sealed();
            state
                .exact
                .take()
                .map(|exact| (exact, state.reads_paused_until))
        };
        let Some((mut exact, mut paused_until)) = taken else {
            return;
        };
        if block.number < paused_until {
            exact.unpatched += sealed.open.len() as u64;
            sealed.open.clear();
        } else {
            let wanted = exact.wanted(&sealed.state, &sealed.open);
            match read_words(&self.books, &wanted, block.hash).await {
                Ok(words) => {
                    exact.patch(sealed, &words);
                }
                Err(error) => {
                    warn!(block = block.number, %error, "the storage a mark needs could not be read: marks stay");
                    exact.unpatched += sealed.open.len() as u64;
                    sealed.open.clear();
                    paused_until = block.number + READ_PAUSE_BLOCKS;
                }
            }
        }
        let mut state = self.sealed();
        state.exact = Some(exact);
        state.reads_paused_until = paused_until;
    }

    fn gauges(&self) -> Vec<Gauge> {
        [MARKETS, WITHOUT_MARK, NEGATIVE_EQUITY, UNKNOWN]
            .map(|(name, help)| (name, help, 0))
            .to_vec()
    }

    fn figures(&self, state: &State) -> Vec<Gauge> {
        let (markets, without) = marks(state);
        vec![
            (MARKETS.0, MARKETS.1, u64::from(markets)),
            (WITHOUT_MARK.0, WITHOUT_MARK.1, u64::from(without)),
        ]
    }

    fn audit(&self, state: &State) -> Vec<Gauge> {
        let (negative_equity, unknown) = check_accounts(state);
        vec![
            (NEGATIVE_EQUITY.0, NEGATIVE_EQUITY.1, negative_equity),
            (UNKNOWN.0, UNKNOWN.1, unknown),
        ]
    }

    fn rows(&self, sealed: &Risex, out: &Path) -> eyre::Result<()> {
        write_jsonl(&out.join("errors.jsonl"), &sealed.error_rows)?;
        write_jsonl(&out.join("inexact.jsonl"), &sealed.inexact)
    }

    fn report(&self, pending: &Risex, sealed: &Risex) -> RisexReport {
        let state = self.sealed();
        let mut report = RisexReport {
            undecodable: state.undecodable,
            unconfirmed_grids: state.unconfirmed_grids,
            inexact: sealed.inexact_counts.clone(),
            ..RisexReport::default()
        };
        if let Some(exact) = &pending.exact {
            report.exact_patched = exact.patched;
            report.exact_unpatched = exact.unpatched;
            report.exact_from_prior = exact.from_prior;
        }
        if let Some(exact) = &state.exact {
            report.sealed_exact_patched = exact.patched;
            report.sealed_exact_unpatched = exact.unpatched;
        }
        report
    }
}
