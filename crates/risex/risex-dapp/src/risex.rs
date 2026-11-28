//! The reducer as the live run drives it: a state that applies ordered transactions and keeps the rows of what
//! went wrong.

use std::collections::{BTreeMap, VecDeque};

use alloy::primitives::{Address, B256, Log};
use rise_order::Apply;
use rise_plugin::{Applied, Dapp};
use rise_source::TxLogs;
use risex_state::{
    gaps::Gaps,
    reduce::{Inexact, TxReport},
    state::State,
    touched::Touched,
};
use serde::{Deserialize, Serialize};

use crate::Exact;

/// One reducer error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorRow {
    /// Block of the transaction.
    pub block: u64,
    /// Position of the transaction in its block.
    pub tx_index: u32,
    /// The transaction.
    pub tx: B256,
    /// The error.
    pub error: String,
}

/// One position the reducer reported as not exact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InexactRow {
    /// Block of the transaction.
    pub block: u64,
    /// The transaction.
    pub tx: B256,
    /// Market of the position.
    pub market: u16,
    /// Owner of the position.
    pub user: u32,
    /// The `Inexact` variant, by name.
    pub reason: String,
}

/// One log of a tracked contract that did not decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndecodableRow {
    /// Block of the transaction.
    pub block: u64,
    /// Position of the transaction in its block.
    pub tx_index: u32,
    /// The transaction.
    pub tx: B256,
    /// The contract that emitted the log. The reducer does not know which emitters are tracked: whoever
    /// reads the rows does.
    pub address: Address,
    /// The decoder's complaint.
    pub error: String,
}

/// How many of the most recent error rows, of the undecodable rows and of the inexact rows, a [`Risex`] keeps. The counts go
/// on: a process that runs for weeks must not grow with what it reports.
pub const ROWS_KEPT: usize = 1_000;

/// Appends `row`, dropping the oldest once [`ROWS_KEPT`] are held.
fn push_capped<T>(rows: &mut VecDeque<T>, row: T) {
    if rows.len() == ROWS_KEPT {
        rows.pop_front();
    }
    rows.push_back(row);
}

/// The reducer state as a followed state. Errors and inexact reports are counted and the most recent
/// are kept with their block and transaction. They are copied with the state: a rollback also takes
/// back what pending reported.
#[derive(Debug)]
pub struct Risex {
    /// The reducer state.
    pub state: State,
    /// Reducer errors so far.
    pub errors: u64,
    /// The last block a transaction with logs was applied in, or that sealed. 0 before the first.
    pub last_block: u64,
    /// The most recent errors, at most [`ROWS_KEPT`].
    pub error_rows: VecDeque<ErrorRow>,
    /// The most recent positions reported as not exact, at most [`ROWS_KEPT`].
    pub inexact: VecDeque<InexactRow>,
    /// Positions reported as not exact so far, by reason.
    pub inexact_counts: BTreeMap<String, u64>,
    /// Logs that did not decode so far, whoever emitted them.
    pub undecodable: u64,
    /// The most recent of those, at most [`ROWS_KEPT`].
    pub undecodable_rows: VecDeque<UndecodableRow>,
    /// Markets an `OpenMarket` event created, as `(market, transaction index, transaction)`, in order.
    /// One per listing, so never trimmed.
    pub opened: Vec<(u16, u32, B256)>,
    /// The marks raised since the block began, not yet settled: what a patch from storage works on. `apply`
    /// counts a mark when it is raised and a patch settles it later, at the end of its shred or block, so
    /// the list outlives the transaction. Cleared when a block begins: a mark nobody settled stays marked.
    pub open: Vec<(u16, u32, Inexact)>,
    /// The gaps the state knew of an account before a mark made it forget them, as `(market, user, gaps)`,
    /// when the state keeps them (`State::report_forgotten`). Cleared with `open`.
    pub open_gaps: Vec<(u16, u32, Gaps)>,
    /// Settles the marks a shred's storage words settle, when the run has the layout files. Like the reporting
    /// switches of `state`, it belongs to the copy that was set up with it: `clone_from` and [`Self::restore`]
    /// leave it alone, and [`Dapp::copy_for`] takes the old copy's.
    pub exact: Option<Exact>,
    /// How many errors the most recent [`Dapp::apply`] added: `first_error` finds its rows by it.
    last_errors: u32,
}

impl Risex {
    /// A reducer that continues from `state`.
    pub const fn new(state: State) -> Self {
        Self {
            state,
            errors: 0,
            last_block: 0,
            error_rows: VecDeque::new(),
            inexact: VecDeque::new(),
            inexact_counts: BTreeMap::new(),
            undecodable: 0,
            undecodable_rows: VecDeque::new(),
            opened: Vec::new(),
            open: Vec::new(),
            open_gaps: Vec::new(),
            exact: None,
            last_errors: 0,
        }
    }

    /// This reducer settles the marks it raises from the words [`Dapp::apply`] is given, with `exact`.
    #[must_use]
    pub fn with_exact(mut self, exact: Exact) -> Self {
        self.exact = Some(exact);
        self
    }

    /// The sealed side's copy becomes this pending state after a rollback (see `State::restore`): what
    /// `clone_from` does, with the copy moved in.
    pub fn restore(&mut self, from: Self) {
        let Self {
            state,
            errors,
            last_block,
            error_rows,
            inexact,
            inexact_counts,
            undecodable,
            undecodable_rows,
            opened,
            open,
            open_gaps,
            exact: _,
            last_errors,
        } = from;
        self.state.restore(state);
        self.errors = errors;
        self.last_block = last_block;
        self.error_rows = error_rows;
        self.inexact = inexact;
        self.inexact_counts = inexact_counts;
        self.undecodable = undecodable;
        self.undecodable_rows = undecodable_rows;
        self.opened = opened;
        self.open = open;
        self.open_gaps = open_gaps;
        self.last_errors = last_errors;
    }
}

impl Clone for Risex {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
            errors: self.errors,
            last_block: self.last_block,
            error_rows: self.error_rows.clone(),
            inexact: self.inexact.clone(),
            inexact_counts: self.inexact_counts.clone(),
            undecodable: self.undecodable,
            undecodable_rows: self.undecodable_rows.clone(),
            opened: self.opened.clone(),
            open: self.open.clone(),
            open_gaps: self.open_gaps.clone(),
            exact: self.exact.clone(),
            last_errors: self.last_errors,
        }
    }

    /// The copy of the sealed state over the pending one after a rollback: pending keeps reporting what
    /// it touches if it did, which a plain copy would turn off.
    fn clone_from(&mut self, source: &Self) {
        self.state.restore_from(&source.state);
        self.errors = source.errors;
        self.last_block = source.last_block;
        self.error_rows.clone_from(&source.error_rows);
        self.inexact.clone_from(&source.inexact);
        self.inexact_counts.clone_from(&source.inexact_counts);
        self.undecodable = source.undecodable;
        self.undecodable_rows.clone_from(&source.undecodable_rows);
        self.opened.clone_from(&source.opened);
        self.open.clone_from(&source.open);
        self.open_gaps.clone_from(&source.open_gaps);
        self.last_errors = source.last_errors;
    }
}

/// What applying one transaction to the state left for the reducer to read: the errors and undecodable logs, and
/// the lists the state raised meanwhile.
pub(crate) struct Step {
    pub(crate) report: TxReport,
    pub(crate) opened: Vec<u16>,
    pub(crate) forgotten: Vec<(u16, u32, Gaps)>,
    pub(crate) inexact: Vec<(u16, u32, Inexact)>,
}

/// Applies the logs of one transaction and drains every list the state raised, once. The live reducer
/// ([`Risex::apply`]) and the history builder (`history::apply_block_observed`) both go through here, so a list
/// the state encodes and the live run drains is drained in both, and a stored history is of the state the live
/// run had.
pub(crate) fn step(state: &mut State, logs: &[Log]) -> Step {
    let report = state.apply_tx(logs);
    Step {
        report,
        opened: state.opened_markets(),
        forgotten: state.take_forgotten(),
        inexact: state.take_inexact(),
    }
}

impl Apply for Risex {
    fn begin_block(&mut self, block: u64, timestamp: u64) {
        // Pending may already be in a later block: its time is that block's.
        if block > self.last_block {
            self.state.begin_block(timestamp);
            self.last_block = block;
        }
        self.open.clear();
        self.open_gaps.clear();
    }

    fn apply(&mut self, block: u64, timestamp: u64, tx: &TxLogs) {
        // A transaction without logs changes nothing, and the sealed side may see one that pending never
        // did: shreds need not carry it.
        if tx.logs.is_empty() {
            return;
        }
        if block != self.last_block {
            self.state.begin_block(timestamp);
            self.last_block = block;
            self.open.clear();
            self.open_gaps.clear();
        }
        let drained = step(&mut self.state, &tx.logs);
        for (at, error) in drained.report.undecodable {
            self.undecodable += 1;
            push_capped(
                &mut self.undecodable_rows,
                UndecodableRow {
                    block,
                    tx_index: tx.tx_index,
                    tx: tx.tx_hash,
                    address: tx.logs[at].address,
                    error: error.to_string(),
                },
            );
        }
        for error in drained.report.errors {
            self.errors += 1;
            let row = ErrorRow {
                block,
                tx_index: tx.tx_index,
                tx: tx.tx_hash,
                error: error.to_string(),
            };
            push_capped(&mut self.error_rows, row);
        }
        self.opened.extend(
            drained
                .opened
                .into_iter()
                .map(|m| (m, tx.tx_index, tx.tx_hash)),
        );
        self.open_gaps.extend(drained.forgotten);
        for (market, user, why) in drained.inexact {
            // The key is built once per reason, not once per mark.
            let reason = why.name();
            match self.inexact_counts.get_mut(reason) {
                Some(count) => *count += 1,
                None => {
                    self.inexact_counts.insert(reason.to_owned(), 1);
                }
            }
            let row = InexactRow {
                block,
                tx: tx.tx_hash,
                market,
                user,
                reason: reason.to_owned(),
            };
            push_capped(&mut self.inexact, row);
            if !self.open.contains(&(market, user, why)) {
                self.open.push((market, user, why));
            }
        }
    }
}

impl Dapp for Risex {
    type State = State;
    type Touched = Touched;

    fn reducer_version() -> String {
        risex_state::reducer_version()
    }

    fn new(state: State) -> Self {
        Self::new(state)
    }

    fn state(&self) -> &State {
        &self.state
    }

    fn into_state(self) -> State {
        self.state
    }

    fn apply(&mut self, block: u64, ts: u64, tx: &TxLogs, words: Option<&str>) -> Applied {
        let (errors, undecodable) = (self.errors, self.undecodable);
        Apply::apply(self, block, ts, tx);
        // The settling is moved out for the call, which borrows the reducer too: a move of a few words.
        if let Some(words) = words
            && !self.open.is_empty()
            && let Some(mut exact) = self.exact.take()
        {
            exact.at_shred_end(self, words);
            self.exact = Some(exact);
        }
        // The counters go on past the rows' cap; a transaction cannot add more than `u32::MAX` of either.
        let since = |now: u64, before: u64| u32::try_from(now - before).unwrap_or(u32::MAX);
        self.last_errors = since(self.errors, errors);
        Applied {
            errors: self.last_errors,
            undecodable: since(self.undecodable, undecodable),
        }
    }

    fn first_error(&self) -> Option<&str> {
        // The rows are capped by dropping the oldest, so the call's rows are the newest `last_errors`; a call
        // that added more than the cap gets the oldest row kept.
        let kept = self.error_rows.len();
        let first = kept - kept.min(self.last_errors as usize);
        self.error_rows
            .get(first)
            .filter(|_| self.last_errors > 0)
            .map(|row| row.error.as_str())
    }

    fn begin_block(&mut self, block: u64, ts: u64) {
        Apply::begin_block(self, block, ts);
    }

    /// Keeps the settling: it is configuration, and what it counted is the run's.
    fn stand_in(&self) -> Self {
        let mut stand_in = Self::new(State::new(self.state.contracts()));
        stand_in.exact.clone_from(&self.exact);
        stand_in
    }

    /// A clone starts with both switches off, and the monitor and the settling of the gaps depend on them: the
    /// copy takes `old`'s, and its settling with the counts it made.
    fn copy_for(&self, old: &Self) -> Self {
        let mut copy = self.clone();
        copy.state.report_touched(old.state.reporting());
        copy.state.report_forgotten(old.state.forgetting());
        copy.exact.clone_from(&old.exact);
        copy
    }

    fn report_touched(&mut self, on: bool) {
        self.state.report_touched(on);
    }

    fn take_touched_into(&mut self, into: &mut Touched) {
        self.state.take_touched_into(into);
    }
}
