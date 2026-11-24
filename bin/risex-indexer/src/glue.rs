//! What the binary knows of RISEx that the engine asks its dapp for: [`RisexGlue`], the settings of a run that
//! are RISEx's, and the observer that is the liquidatable monitor.

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

use alloy::{
    primitives::{Address, B256, U256},
    sol_types::SolEvent,
};
use rise_engine::{
    glue::{Audit, Figures, Glue, Observer, Since, Sound},
    live::Live,
    stopped::Stopped,
};
use rise_plugin::At;
use rise_source::Block;
use risex_abi::{Event, RisexEvents::Upgraded, RisexEventsEvents};
use risex_config::{Emitters, Versions};
use risex_dapp::{Exact, Risex, write_jsonl};
use risex_monitor::monitor::{Monitor, MonitorOptions, MonitorReport};
use risex_state::state::State;
use serde::Serialize;
use std::collections::BTreeMap;
use tracing::{info, warn};

use crate::{grid::confirm_grid, storage::read_words};

/// How many blocks pass without a storage read after one failed: a minute of blocks at one a second.
const READ_PAUSE_BLOCKS: u64 = 60;

/// The one chain read a run makes besides blocks.
pub trait BookConfigs {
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
pub type Report = rise_engine::options::RunReport<RisexReport, MonitorReport>;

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
    /// Keeps the set of liquidatable accounts current on the pending state, when given.
    monitor: Option<MonitorOptions>,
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

impl<B: BookConfigs + Send + Sync + 'static> Glue<Risex> for RisexGlue<B> {
    type Report = RisexReport;
    type Observer = Watch;

    fn begin(&self, pending: &mut Risex, sealed: &Risex) -> eyre::Result<Option<Watch>> {
        // What a shred's words cannot say, the state remembers: the gaps a mark made it forget.
        pending.state.report_forgotten(self.exact.is_some());
        // Only the pending side settles from a shred's words: the sealed side reads the node's storage.
        pending.exact = self.load_exact(&pending.state)?;
        self.sealed().exact = self.load_exact(&sealed.state)?;
        self.monitor
            .as_ref()
            .map(|options| Watch::start(options, &mut pending.state))
            .transpose()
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
                Ok(()) => info!(
                    market,
                    ?grid,
                    block = block.number,
                    "new market, grid confirmed"
                ),
                Err(cause) => {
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

    fn figures(&self, state: &State) -> Figures {
        let (markets, markets_without_mark) = marks(state);
        Figures {
            markets,
            markets_without_mark,
        }
    }

    fn audit(&self, state: &State) -> Audit {
        let (negative_equity, unknown) = check_accounts(state);
        Audit {
            negative_equity,
            unknown,
        }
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

    fn contracts_label(&self) -> &str {
        risex_state::CONTRACTS_TAG
    }

    fn write_full(&self, ring: &Path, run: u64, block: u64, state: &State) -> std::io::Result<()> {
        risex_feed::full::write_full(&risex_feed::full::full_path(ring), run, block, state)
            .map(|_| ())
    }
}

/// The liquidatable monitor as the pending side's observer.
#[derive(Debug)]
pub struct Watch {
    monitor: Monitor,
    /// The ring's file, when the monitor has a feed.
    ring: Option<PathBuf>,
}

impl Watch {
    /// Starts the monitor on `state`, the pending one.
    pub fn start(options: &MonitorOptions, state: &mut State) -> eyre::Result<Self> {
        Ok(Self {
            monitor: Monitor::start(options, state)?,
            ring: options.feed.as_ref().map(|(path, _)| path.clone()),
        })
    }

    /// The monitor.
    pub const fn monitor(&self) -> &Monitor {
        &self.monitor
    }
}

impl Observer<Risex> for Watch {
    type Report = MonitorReport;

    fn before_tx(&mut self, pending: &Risex, block: u64) {
        self.monitor.before_tx(&pending.state, block);
    }

    fn note_tx(&mut self, pending: &mut Risex, failed: bool, at: At, received: Option<Instant>) {
        self.monitor
            .note_tx(&mut pending.state, failed, at, received);
    }

    fn flush(&mut self, pending: &Risex) {
        self.monitor.flush(&pending.state);
    }

    fn time_moved(&mut self, pending: &Risex, at: At) {
        self.monitor.time_moved(&pending.state, at);
    }

    fn sealed_through(&mut self, block: u64, cleared: u64) {
        self.monitor.sealed_through(block, cleared);
    }

    fn condemned(&mut self, at: At) {
        self.monitor.condemned(at);
    }

    fn stopped(&mut self, at: At) {
        self.monitor.stopped(at);
    }

    fn rolled_back(&mut self, pending: &Risex, at: At) {
        self.monitor.rolled_back(&pending.state, at);
    }

    fn rollback_lost(&mut self) {
        self.monitor.rollback_lost();
    }

    fn may_publish(&self) -> bool {
        self.monitor.may_publish()
    }

    fn dead(&self) -> Option<usize> {
        self.monitor.dead()
    }

    fn live(&self) -> Arc<Live> {
        self.monitor.live()
    }

    fn feed(&self) -> Option<(PathBuf, u64)> {
        Some((self.ring.clone()?, self.monitor.feed_run()?))
    }

    fn finish(self) -> MonitorReport {
        self.monitor.finish()
    }
}
