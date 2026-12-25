//! What the binary knows of RISEx that the engine asks its dapp for: [`RisexGlue`] and the settings of a run
//! that are RISEx's.

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use alloy::primitives::{Address, B256, U256};
use rise_engine::{
    glue::{Gauge, Glue, Plugins, Since, Sound},
    stopped::Stopped,
};
use rise_history::CheckVerdict;
use rise_plugin::Partition;
use rise_source::Block;
use risex_config::{Emitters, Versions};
use risex_dapp::{Exact, Risex, write_jsonl};
use risex_rules::{Kind, RULES, Rule, check_all_with};
use risex_state::state::State;
use serde::Serialize;
use std::collections::BTreeMap;
use tracing::{error, info, warn};

use crate::{
    block_causes::of_block, grid::confirm_grid, monitor::MonitorOptions, plugins,
    storage::read_words,
};

/// How many blocks pass without a storage read after one failed: a minute of blocks at one a second.
const READ_PAUSE_BLOCKS: u64 = 60;

/// The name and help text of each of the six gauges `figures` and `audit` return, public for the tests, which take
/// each by its name and not by its place in [`GAUGES`]. This one counts the markets the pending state holds
/// (`figures`).
pub const MARKETS: (&str, &str) = (
    "shred_indexer_markets",
    "Markets the pending state holds. Up to five seconds old.",
);
/// The markets the pending state holds that have no mark: their feeds are too old (`figures`).
pub const WITHOUT_MARK: (&str, &str) = (
    "shred_indexer_markets_without_mark",
    "Of those, markets whose feeds are too old to give a mark: the oracle is down for them.",
);
/// The accounts whose balance is below zero in the last state the periodic snapshot copied (`audit`).
pub const NEGATIVE_EQUITY: (&str, &str) = (
    "shred_indexer_accounts_negative_equity",
    "Accounts whose Cross balance or an Isolated position's balance is below zero in the last state the periodic snapshot copied: as old as that snapshot.",
);
/// The accounts whose risk verdict is unknown in the same last copied state (`audit`).
pub const UNKNOWN: (&str, &str) = (
    "shred_indexer_accounts_unknown",
    "Accounts whose risk verdict is unknown in that same state.",
);

/// How many owners break a protocol rule that is an alarm, in the same last copied state (`audit`).
pub const RULES_BROKEN: (&str, &str) = (
    "shred_indexer_rules_broken",
    "Owners that break a protocol rule that pages, one for each rule broken, in that same state: the log names them.",
);
/// The verdicts of protocol rules the same last copied state could not give (`audit`).
pub const RULES_UNKNOWN: (&str, &str) = (
    "shred_indexer_rules_unknown",
    "Verdicts of protocol rules that same state could not give.",
);

/// The six gauges as `(name, help)`. `gauges` lists them, and `tests/metrics.rs` builds its snapshots from them, so
/// the table of what the service exposes is checked against these names and not against a copy.
pub const GAUGES: [(&str, &str); 6] = [
    MARKETS,
    WITHOUT_MARK,
    NEGATIVE_EQUITY,
    UNKNOWN,
    RULES_BROKEN,
    RULES_UNKNOWN,
];

/// The rule behind [`NEGATIVE_EQUITY`] and [`UNKNOWN`].
const EQUITY_RULE: &str = "account.equity_not_negative";

/// How many of the owners that break a rule its log line names.
const OWNERS_NAMED: usize = 5;

/// How many characters of a broken mirror rule's cause are kept: its text can hold every resting order of a user, and
/// the cause is in `coverage.json`, in each answer of `/healthz` and in the log.
const CAUSE_CHARS: usize = 300;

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
    /// Logs of contracts of ours ([`Emitters::ours`]), in sealed blocks, that did not decode.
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
    /// Logs of contracts of ours that did not decode, and grids the order book did not confirm.
    undecodable: u64,
    unconfirmed_grids: u64,
}

/// RISEx's side of a run: the tracked contracts, the versions file, the chain reads of the sealed side and the
/// settings of the monitor and the exact settling.
#[derive(Debug)]
pub struct RisexGlue<B> {
    node: B,
    /// The tracked emitters: a log of one of ours ([`Emitters::ours`]) that does not decode is an error.
    tracked: Emitters,
    /// The contract versions file: an `Upgraded` log of a proxy of ours to an implementation it does not list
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
    /// The table `drift` and `audit` ask.
    rules: &'static [Rule],
    sealed: Mutex<SealedState>,
}

impl<B> RisexGlue<B> {
    /// A glue that reads the chain through `node`, with no monitor and no exact settling.
    pub fn new(node: B, tracked: Emitters, versions: Versions) -> Self {
        Self {
            node,
            tracked,
            versions,
            monitor: None,
            plugins: Vec::new(),
            partition: Partition::default(),
            effects: None,
            exact: None,
            rules: RULES,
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

    /// The same, asking `rules` in place of the table, for a test.
    #[must_use]
    pub const fn with_rules(mut self, rules: &'static [Rule]) -> Self {
        self.rules = rules;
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

    /// Everything in `block`, just applied, that makes the sealed state untrustworthy: logs of contracts of ours
    /// that did not decode, upgrades of our proxies to an implementation the versions file does not list, new
    /// reducer errors, and grids of new markets the order book does not confirm.
    async fn causes(&self, sealed: &Risex, block: &Block, since: Since) -> Vec<Stopped> {
        // What the block shows alone: the logs of contracts of ours that did not decode (the reducer set them aside
        // when it applied the block) and the upgrades the versions file does not list.
        let (mut causes, tracked_undecodable) = of_block(
            &self.tracked,
            &self.versions,
            block,
            &sealed.undecodable_rows,
        );
        // The rows of this block's errors are the newest ones.
        let new = ((sealed.errors - since.errors) as usize).min(sealed.error_rows.len());
        let new = sealed.error_rows.iter().skip(sealed.error_rows.len() - new);
        causes.extend(new.map(|row| Stopped {
            block: row.block,
            tx_index: row.tx_index,
            tx_hash: row.tx,
            cause: row.error.clone(),
        }));
        let mut unconfirmed_grids = 0;
        let confirmed = self.sealed().confirmed;
        for &(market, tx_index, tx_hash) in &sealed.opened[confirmed..] {
            let Some(grid) = sealed.state.market(market) else {
                continue;
            };
            let grid = (grid.step_size, grid.step_price);
            match confirm_grid(&self.node, market, grid, block.hash).await {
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

    /// The first broken mirror rule. One the state cannot answer is no cause; it is logged, since no gauge counts it.
    fn drift(&self, state: &State) -> Option<String> {
        let checked = check_all_with(self.rules, |rule| rule.kind == Kind::Mirror, state);
        if !checked.unknown.is_empty() {
            warn!(unknown = ?checked.unknown, "mirror rules could not be checked");
        }
        let broken = checked.broken.first()?;
        let (id, owner, detail) = (broken.rule.id, broken.owner, &broken.detail);
        let mut cause = format!("mirror rule {id} is broken for {owner:?}: {detail}");
        if let Some((end, _)) = cause.char_indices().nth(CAUSE_CHARS) {
            cause.truncate(end);
            cause.push_str("...");
        }
        Some(cause)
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
            exact.give_up(sealed);
        } else {
            let wanted = exact.wanted(&sealed.state, &sealed.open);
            match read_words(&self.node, &wanted, block.hash).await {
                Ok(words) => {
                    exact.patch(sealed, &words);
                }
                Err(error) => {
                    warn!(block = block.number, %error, "the storage a mark needs could not be read: marks stay");
                    exact.give_up(sealed);
                    paused_until = block.number + READ_PAUSE_BLOCKS;
                }
            }
        }
        let mut state = self.sealed();
        state.exact = Some(exact);
        state.reads_paused_until = paused_until;
    }

    fn gauges(&self) -> Vec<Gauge> {
        GAUGES.map(|(name, help)| (name, help, 0)).to_vec()
    }

    fn figures(&self, state: &State) -> Vec<Gauge> {
        let (markets, without) = marks(state);
        vec![
            (MARKETS.0, MARKETS.1, u64::from(markets)),
            (WITHOUT_MARK.0, WITHOUT_MARK.1, u64::from(without)),
        ]
    }

    fn audit(&self, state: &State) -> Vec<Gauge> {
        let checked = check_all_with(self.rules, |rule| rule.kind == Kind::Protocol, state);
        let (mut negative_equity, mut rules_broken) = (0, 0);
        // The pass goes rule by rule, so the breaks of one rule are together.
        for breaks in checked.broken.chunk_by(|a, b| a.rule.id == b.rule.id) {
            let (rule, count) = (breaks[0].rule, breaks.len() as u64);
            let owners: Vec<_> = breaks.iter().take(OWNERS_NAMED).map(|b| b.owner).collect();
            // The first owner's.
            let detail = breaks[0].detail.as_str();
            if rule.id == EQUITY_RULE {
                negative_equity = count;
            }
            if rule.alarm {
                rules_broken += count;
                error!(
                    rule = rule.id,
                    count,
                    ?owners,
                    detail,
                    "a protocol rule is broken"
                );
            } else {
                warn!(
                    rule = rule.id,
                    count,
                    ?owners,
                    detail,
                    "a rule that does not page is broken"
                );
            }
        }
        let equity = checked.unknown.iter().find(|(id, _)| *id == EQUITY_RULE);
        let rules_unknown = checked.unknown.iter().map(|(_, count)| count).sum();
        vec![
            (NEGATIVE_EQUITY.0, NEGATIVE_EQUITY.1, negative_equity),
            (UNKNOWN.0, UNKNOWN.1, equity.map_or(0, |(_, count)| *count)),
            (RULES_BROKEN.0, RULES_BROKEN.1, rules_broken),
            (RULES_UNKNOWN.0, RULES_UNKNOWN.1, rules_unknown),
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
