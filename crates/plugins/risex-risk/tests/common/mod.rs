//! The fixtures of `risex-views`' tests, and the monitor of these: a [`Risk`] and its workers called in the order a
//! host calls them, so that what the host does between them (the routing, the doubt, the commit) is written
//! here once, plainly.
#![allow(clippy::unwrap_used, missing_docs, dead_code, unreachable_pub)]

// The fixtures are the views' own: one copy, which `risex-views`' tests use too.
#[path = "../../../../risex/risex-views/tests/common/mod.rs"]
mod views;

use rise_plugin::{At, Effects, Frame, Keys, Plugin, Route, TxView, Worker};
use risex_dapp::Risex;
use risex_risk::{Change, Risk, RiskItem, RiskOut, RiskWorker, Verdict};
use risex_state::{state::State, touched::Touched};
pub use views::*;

/// A monitor in a test: one plugin and some workers called directly, in the order the host would.
pub struct Monitor {
    pub risk: Risk,
    pub workers: Vec<RiskWorker>,
    fx: Effects<RiskOut>,
    touched: Touched,
    seq: u32,
    noted: usize,
    /// The first transaction noted since the last flush that had a reducer error.
    failed: Option<At>,
    /// How many records [`Monitor::flush`] published.
    pub folds: usize,
}

fn plugin<'a>(risk: &'a mut Risk) -> &'a mut dyn PluginOf {
    risk
}

/// `Plugin<Risex>`'s calls, by name, so that the tests need not say which dapp.
trait PluginOf {
    fn note(&mut self, tx: &TxView<'_, Risex>);
    fn time(&mut self, block: u64, ts: u64);
    fn extract(&mut self, s: &State, out: &mut Vec<RiskItem>);
    fn full(&mut self, s: &State, keys: &Keys, out: &mut Vec<RiskItem>);
    fn rolled_back(&mut self, s: &State, out: &mut Vec<RiskItem>);
    fn sealed(&mut self, block: u64);
}

impl PluginOf for Risk {
    fn note(&mut self, tx: &TxView<'_, Risex>) {
        Plugin::<Risex>::note(self, tx);
    }
    fn time(&mut self, block: u64, ts: u64) {
        Plugin::<Risex>::time(self, block, ts);
    }
    fn extract(&mut self, s: &State, out: &mut Vec<RiskItem>) {
        Plugin::<Risex>::extract(self, s, out);
    }
    fn full(&mut self, s: &State, keys: &Keys, out: &mut Vec<RiskItem>) {
        Plugin::<Risex>::full(self, s, keys, out);
    }
    fn rolled_back(&mut self, s: &State, out: &mut Vec<RiskItem>) {
        Plugin::<Risex>::rolled_back(self, s, out);
    }
    fn sealed(&mut self, block: u64) {
        Plugin::<Risex>::sealed(self, block);
    }
}

fn route(frame: &Frame<RiskItem>) -> Route {
    match frame {
        Frame::Record(item) => <Risk as Plugin<Risex>>::route(item),
        _ => Route::All,
    }
}

impl Monitor {
    /// Turns reporting on in `state` and publishes everything, with the exact recheck.
    pub fn start(state: &mut State, shards: usize) -> Self {
        Self::start_wake(state, shards, false)
    }

    /// [`Monitor::start`], with the thresholds of the wake filter when `wake`.
    pub fn start_wake(state: &mut State, shards: usize, wake: bool) -> Self {
        state.report_touched(true);
        state.take_touched();
        let mut risk = Risk::new(shards, wake);
        let workers = (0..shards)
            .map(|_| Plugin::<Risex>::worker(&risk))
            .collect();
        // The start: a reset, everything, a commit; what it reports is the state's own, not a change.
        let mut records = Vec::new();
        plugin(&mut risk).full(state, &Keys::all(), &mut records);
        let mut monitor = Self {
            risk,
            workers,
            fx: Effects::default(),
            touched: Touched::default(),
            seq: 0,
            noted: 0,
            failed: None,
            folds: 0,
        };
        monitor.send(Frame::Reset);
        for record in records {
            monitor.send(Frame::Record(record));
        }
        monitor.send(Frame::Commit(At { block: 0, tx: 0 }));
        monitor.fx.out.clear();
        monitor
    }

    /// One frame for the worker that owns its key, or for every worker.
    fn send(&mut self, frame: Frame<RiskItem>) {
        let n = self.workers.len();
        match route(&frame) {
            Route::To(key) => {
                let at = Keys::worker_of(key, n as u64, 1) as usize;
                self.workers[at].on(frame, &mut self.fx);
            }
            Route::All => {
                for worker in &mut self.workers {
                    worker.on(frame.clone(), &mut self.fx);
                }
            }
        }
    }

    /// The changes the workers raised since the last call.
    fn changes(&mut self) -> Vec<Change> {
        self.fx
            .out
            .drain(..)
            .filter_map(|row| match row {
                RiskOut::Change { change, .. } => Some(change),
                RiskOut::Unit { .. } => None,
            })
            .collect()
    }

    /// Publishes what the transaction just applied to `state` touched; the changes that came of it.
    pub fn after_tx(&mut self, state: &mut State, errors: bool) -> Vec<Change> {
        self.after_tx_at(state, errors, 1)
    }

    /// [`Monitor::after_tx`] for a transaction of `block`.
    pub fn after_tx_at(&mut self, state: &mut State, errors: bool, block: u64) -> Vec<Change> {
        self.note_tx(state, errors, block);
        self.flush(state)
    }

    pub fn time_moved(&mut self, state: &State) -> Vec<Change> {
        let at = At {
            block: 1,
            tx: self.seq,
        };
        plugin(&mut self.risk).time(1, 0);
        self.publish(state, at, |risk, out| plugin(risk).extract(state, out));
        self.changes()
    }

    pub fn rolled_back(&mut self, state: &State) -> Vec<Change> {
        let at = At {
            block: 1,
            tx: self.seq,
        };
        let mut records = Vec::new();
        plugin(&mut self.risk).rolled_back(state, &mut records);
        for record in records {
            self.send(Frame::Record(record));
        }
        self.send(Frame::Settled);
        self.send(Frame::Commit(at));
        // What was noted and not published is in the republish.
        self.noted = 0;
        self.failed = None;
        self.changes()
    }

    /// Notes what the transaction just applied to `state` touched, publishing nothing.
    pub fn note_tx(&mut self, state: &mut State, errors: bool, block: u64) {
        self.seq += 1;
        let at = At {
            block,
            tx: self.seq,
        };
        state.take_touched_into(&mut self.touched);
        let logs = no_logs(self.seq);
        plugin(&mut self.risk).note(&TxView {
            at,
            logs: &logs,
            touched: &self.touched,
            failed: errors,
        });
        if errors {
            self.failed.get_or_insert(at);
        }
        self.noted += 1;
    }

    /// Publishes what was noted since the last flush; the changes that came of it. `folds` counts the records
    /// it published.
    pub fn flush(&mut self, state: &State) -> Vec<Change> {
        if self.noted == 0 {
            return Vec::new();
        }
        let at = At {
            block: 1,
            tx: self.seq,
        };
        self.noted = 0;
        if let Some(failed) = self.failed.take() {
            self.send(Frame::Suspect(failed));
        }
        self.publish(state, at, |risk, out| plugin(risk).extract(state, out));
        self.changes()
    }

    /// Extracts, hands the records over and commits.
    fn publish(
        &mut self,
        _state: &State,
        at: At,
        extract: impl FnOnce(&mut Risk, &mut Vec<RiskItem>),
    ) {
        let mut records = Vec::new();
        extract(&mut self.risk, &mut records);
        for record in records {
            self.folds += usize::from(matches!(&record, item if is_record(item)));
            self.send(Frame::Record(record));
        }
        self.send(Frame::Commit(at));
    }

    /// The doubt is over: the pending state was put right.
    pub fn settled(&mut self) -> Vec<Change> {
        let at = At {
            block: 1,
            tx: self.seq,
        };
        self.send(Frame::Settled);
        self.send(Frame::Commit(at));
        self.changes()
    }

    /// A block sealed.
    pub fn sealed(&mut self, block: u64) {
        plugin(&mut self.risk).sealed(block);
    }

    /// Worker `index` is reset and sent its keys again from `state`, the doubt if there is one: what the host
    /// does for a worker that fell behind.
    pub fn rebuild(&mut self, state: &State, index: usize, suspect: Option<At>) {
        let n = self.workers.len() as u64;
        let mut records = Vec::new();
        plugin(&mut self.risk).full(state, &Keys::new(index as u64, n, 0, 1), &mut records);
        let worker = &mut self.workers[index];
        worker.on(Frame::Reset, &mut self.fx);
        let at = At {
            block: 1,
            tx: self.seq,
        };
        for record in records {
            worker.on(Frame::Record(record), &mut self.fx);
        }
        for frame in suspect
            .map(Frame::Suspect)
            .into_iter()
            .chain([Frame::Commit(at)])
        {
            worker.on(frame, &mut self.fx);
        }
        self.fx.out.clear();
    }

    /// The units that are not healthy, over all shards, by `(user, market)`.
    pub fn units(&self) -> Vec<(u32, Option<u16>, Verdict)> {
        let mut units: Vec<_> = self
            .workers
            .iter()
            .flat_map(|worker| worker.shard().units())
            .collect();
        units.sort_unstable_by_key(|&(user, market, _)| (user, market));
        units
    }

    pub fn rechecks(&self) -> u64 {
        self.workers.iter().map(RiskWorker::rechecks).sum()
    }
}

fn is_record(item: &RiskItem) -> bool {
    matches!(<Risk as Plugin<Risex>>::route(item), Route::To(_))
}

/// A transaction that emitted nothing.
fn no_logs(tx_index: u32) -> rise_source::TxLogs {
    rise_source::TxLogs {
        tx_index,
        tx_hash: Default::default(),
        from: Default::default(),
        first_log_index: 0,
        logs: Vec::new(),
    }
}

/// Every market's published row equals the row of the state.
pub fn assert_rows(monitor: &Monitor, state: &State, at: &str) {
    for (market, _) in state.markets() {
        assert_eq!(
            monitor.risk.row(market),
            risex_views::market_row(state, market).as_ref(),
            "market {market} {at}"
        );
    }
}

pub fn assert_equals_sweep(monitor: &Monitor, state: &State) {
    assert_units(&monitor.units(), &sweep_unhealthy(state), "");
}
