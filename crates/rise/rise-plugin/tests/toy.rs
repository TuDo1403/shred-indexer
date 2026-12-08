//! A toy dapp and plugin driven by hand, the way the engine will drive a real pair: the traits are enough to
//! write one end to end, and the frames a worker sees are the records the plugin extracted, in order.

use alloy::primitives::{Address, B256, Log};
use rise_plugin::{
    Applied, At, Dapp, Effects, Frame, Keys, Plugin, Route, Severity, TxView, Worker,
};
use rise_source::TxLogs;

/// The state is the number of logs seen; a transaction "touches" it when it emitted any.
struct Counter {
    count: u64,
    report: bool,
    touched: bool,
}

// Like a real reducer, a clone starts with the reporting switch off.
impl Clone for Counter {
    fn clone(&self) -> Self {
        Self::new(self.count)
    }
}

impl Dapp for Counter {
    type State = u64;
    type Touched = bool;

    fn reducer_version() -> String {
        "counter-1".into()
    }
    fn new(state: u64) -> Self {
        Self {
            count: state,
            report: false,
            touched: false,
        }
    }
    fn state(&self) -> &u64 {
        &self.count
    }
    fn into_state(self) -> u64 {
        self.count
    }
    fn apply(&mut self, _block: u64, _ts: u64, tx: &TxLogs, _words: Option<&str>) -> Applied {
        self.count += tx.logs.len() as u64;
        self.touched |= self.report && !tx.logs.is_empty();
        Applied::default()
    }
    fn begin_block(&mut self, _block: u64, _ts: u64) {}
    fn stand_in(&self) -> Self {
        Self::new(0)
    }
    fn copy_for(&self, old: &Self) -> Self {
        let mut copy = self.clone();
        copy.report = old.report;
        copy
    }
    fn report_touched(&mut self, on: bool) {
        self.report = on;
    }
    fn take_touched_into(&mut self, into: &mut bool) {
        *into = std::mem::take(&mut self.touched);
    }
}

/// Extracts the count when a transaction touched the state since the last flush.
#[derive(Default)]
struct CountPlugin {
    touched: bool,
}

#[derive(Default)]
struct CountWorker {
    seen: Vec<u64>,
}

impl Worker for CountWorker {
    type Record = u64;
    type Output = ();

    fn on(&mut self, f: Frame<u64>, fx: &mut Effects<()>) {
        if let Frame::Record(count) = f {
            self.seen.push(count);
            fx.alerts.push(rise_plugin::Alert {
                name: "even",
                subject: 0,
                active: count % 2 == 0,
                severity: Severity::Warn,
                value: i128::from(count),
            });
        }
    }
}

impl Plugin<Counter> for CountPlugin {
    type Record = u64;
    type Worker = CountWorker;
    const NAME: &'static str = "count";

    fn note(&mut self, tx: &TxView<'_, Counter>) {
        self.touched |= *tx.touched;
    }
    fn extract(&mut self, s: &u64, out: &mut Vec<u64>) {
        if std::mem::take(&mut self.touched) {
            out.push(*s);
        }
    }
    fn full(&mut self, s: &u64, keys: &Keys, out: &mut Vec<u64>) {
        if keys.owns(*s) {
            out.push(*s);
        }
    }
    fn route(r: &u64) -> Route {
        Route::To(*r)
    }
    fn worker(&self) -> CountWorker {
        CountWorker::default()
    }
}

#[test]
fn a_toy_dapp_and_plugin_run_by_hand() {
    let mut dapp = Counter::new(0);
    dapp.report_touched(true);
    let mut plugin = CountPlugin::default();
    let mut worker = plugin.worker();
    let mut fx = Effects::<()>::default();
    let (mut out, mut active) = (Vec::new(), Vec::new());

    for tx_index in 0..3u32 {
        let tx = TxLogs {
            tx_index,
            tx_hash: B256::ZERO,
            from: Address::ZERO,
            first_log_index: 0,
            logs: vec![Log::default()],
        };
        dapp.apply(1, 1_000, &tx, None);
        let mut touched = bool::default();
        dapp.take_touched_into(&mut touched);
        let at = At {
            block: 1,
            tx: tx_index,
        };
        plugin.note(&TxView {
            at,
            logs: &tx,
            touched: &touched,
            failed: false,
        });
        plugin.extract(dapp.state(), &mut out);
        for r in out.drain(..) {
            worker.on(Frame::Record(r), &mut fx);
        }
        active.extend(fx.alerts.drain(..).map(|a| a.active));
    }

    assert_eq!(worker.seen, [1, 2, 3]);
    assert_eq!(active, [false, true, false]);
    assert_eq!(dapp.into_state(), 3);
}

#[test]
fn copy_for_takes_the_old_switch_and_stand_in_has_applied_nothing() {
    let mut old = Counter::new(1);
    old.report_touched(true);
    let mut sealed = Counter::new(5);
    assert!(
        !sealed.clone().report && !old.clone().report,
        "a clone starts with the switch off"
    );

    assert!(
        sealed.copy_for(&old).report,
        "the copy reports because old did"
    );
    sealed.report_touched(true);
    assert!(
        !sealed.copy_for(&Counter::new(0)).report,
        "and does not because old did not"
    );
    assert_eq!(*sealed.copy_for(&old).state(), 5);

    let stand_in = sealed.stand_in();
    assert_eq!(*stand_in.state(), 0);
    assert!(!stand_in.report);
}

#[test]
fn take_touched_into_replaces_what_it_is_given() {
    let mut dapp = Counter::new(0);
    dapp.report_touched(true);
    let mut touched = true;
    dapp.take_touched_into(&mut touched);
    assert!(
        !touched,
        "nothing was touched since the last take, so the old value is gone"
    );
}

#[test]
fn full_builds_only_the_records_the_keys_own() {
    let mut plugin = CountPlugin::default();
    let mut out = Vec::new();
    // Key 3 is odd: partition 1 of 2, and worker (3 / 2) % 2 = 1 within it.
    for (keys, expect) in [
        (Keys::all(), vec![3]),
        (Keys::new(1, 2, 1, 2), vec![3]),
        (Keys::new(0, 2, 1, 2), vec![]),
        (Keys::new(1, 2, 0, 2), vec![]),
    ] {
        out.clear();
        plugin.full(&3, &keys, &mut out);
        assert_eq!(out, expect);
    }
    plugin.rolled_back(&3, &mut out);
    assert_eq!(out, [3], "a rollback rebuilds everything");
}
