//! The pending-thread half: the publisher (`publish.rs`) behind the plugin contract.

use std::cell::Cell;

use crate::{Publisher, RiskRecord};
use rise_plugin::{Dapp, Keys, Partition, Plugin, Route, TxView};
use risex_state::{state::State, touched::Touched};
use risex_views::MarketRow;
use serde::{Deserialize, Serialize};

use crate::consume::RiskWorker;

/// What `extract` produces: the record of an account or the row of a market, as the ring carries them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RiskItem {
    /// An account's inputs: for the worker that owns the account.
    Record(RiskRecord),
    /// A market's shared values: for every worker.
    Market(MarketRow),
}

impl RiskItem {
    /// The account of a record; `None` for a market's row.
    pub const fn user(&self) -> Option<u32> {
        match self {
            Self::Record(record) => Some(record.user),
            Self::Market(_) => None,
        }
    }
}

/// The monitor's plugin. It never reads the state but through the publisher, and pays per transaction only
/// for the accounts the transaction touched.
#[derive(Debug)]
pub struct Risk {
    publisher: Publisher,
    workers: usize,
    /// Whether the workers' shards check only the accounts a mark move can have changed (the wake filter) and
    /// not every holder of the market that moved (the exact recheck). The units are the same.
    wake: bool,
    /// How many workers were made: each one is told which it is.
    made: Cell<usize>,
    /// The markets' rows are in the publisher's table: the first full set puts them there.
    primed: bool,
    /// The block's time moved since the last extract: every market is looked at, not only the noted ones.
    time_moved: bool,
    max_touched: usize,
}

impl Risk {
    /// A plugin for `workers` workers.
    pub fn new(workers: usize, wake: bool) -> Self {
        Self {
            publisher: Publisher::new(),
            workers,
            wake,
            made: Cell::new(0),
            primed: false,
            time_moved: false,
            max_touched: 0,
        }
    }

    /// The row of `market` as last published.
    pub fn row(&self, market: u16) -> Option<&MarketRow> {
        self.publisher.row(market)
    }
}

impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for Risk {
    type Record = RiskItem;
    type Worker = RiskWorker;
    const NAME: &'static str = "risk";
    // Without its workers a run publishes no verdicts.
    const CRITICAL: bool = true;
    const WANTS_TIME: bool = true;
    // Its `rolled_back` republishes the differences from the restored state to the shards, which keep what they hold.
    const RESETS_ON_ROLLBACK: bool = false;

    fn partition(&mut self, partition: Partition) {
        self.publisher.follow(partition);
    }

    fn note(&mut self, tx: &TxView<'_, D>) {
        // The host owns the doubt: a failed transaction is told to the workers as a frame, not as a record.
        self.publisher.note_touched(tx.touched, tx.at.block);
        self.max_touched = self.max_touched.max(self.publisher.last_touched());
    }

    fn time(&mut self, _block: u64, _ts: u64) {
        self.time_moved = true;
    }

    fn extract(&mut self, s: &State, out: &mut Vec<RiskItem>) {
        if std::mem::take(&mut self.time_moved) {
            self.publisher.time_moved(s, out);
        } else {
            self.publisher.flush(s, out);
        }
    }

    fn full(&mut self, s: &State, keys: &Keys, out: &mut Vec<RiskItem>) {
        if !self.primed {
            self.primed = true;
            self.publisher.prime(s);
        }
        self.publisher
            .republish(s, |user| keys.owns(u64::from(user)), out);
    }

    fn rolled_back(&mut self, s: &State, out: &mut Vec<RiskItem>) {
        self.publisher.rolled_back(s, out);
    }

    fn sealed(&mut self, block: u64) {
        self.publisher.sealed(block);
    }

    fn route(r: &RiskItem) -> Route {
        match r {
            RiskItem::Record(record) => Route::To(u64::from(record.user)),
            RiskItem::Market(_) => Route::All,
        }
    }

    fn worker(&self) -> RiskWorker {
        let index = self.made.get();
        self.made.set(index + 1);
        debug_assert!(index < self.workers, "more workers made than asked for");
        RiskWorker::new(index, self.wake)
    }
}

/// What the run's report says of the monitor, beside the host's own.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct RiskReport {
    /// Risk records published to workers.
    pub records: u64,
    /// Market rows published (to every worker each).
    pub market_rows: u64,
    /// Units checked by the workers.
    pub rechecks: u64,
    /// Verdict changes found.
    pub changes: u64,
    /// Units that are not healthy now.
    pub units_now: u64,
    /// The most users one transaction touched, repeats included.
    pub max_touched_users: u64,
    /// Legs whose contribution the workers computed.
    pub leg_computes: u64,
    /// Market rows the publisher compared with the last published, at flushes.
    pub market_rows_compared: u64,
}

/// The monitor's figures of a run that ended: the plugin and its workers, as the report's JSON object.
pub fn figures(risk: &Risk, workers: &[RiskWorker]) -> serde_json::Value {
    let mut report = RiskReport {
        records: risk.publisher.records(),
        market_rows: risk.publisher.market_rows(),
        max_touched_users: risk.max_touched as u64,
        market_rows_compared: risk.publisher.rows_compared(),
        ..RiskReport::default()
    };
    for worker in workers {
        report.rechecks += worker.rechecks();
        report.leg_computes += worker.shard().leg_computes();
        report.units_now += worker.shard().units().len() as u64;
        report.changes += worker.changes();
    }
    serde_json::to_value(report).unwrap_or_default()
}
