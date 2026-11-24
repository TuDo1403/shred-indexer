//! A toy dapp and plugin driven by hand, the way the engine will drive a real pair: the traits are enough to
//! write one end to end, and the frames a worker sees are the records the plugin extracted, in order.

use alloy::primitives::{Address, B256, Log};
use rise_plugin::{Applied, At, Dapp, Effects, Frame, Plugin, Route, Severity, TxView, Worker};
use rise_source::TxLogs;

/// The state is the number of logs seen; a transaction "touches" it when it emitted any.
#[derive(Clone)]
struct Counter {
    count: u64,
    report: bool,
    touched: bool,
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
        Self::new(self.count)
    }
    fn copy_for(&self, _old: &Self) -> Self {
        self.clone()
    }
    fn report_touched(&mut self, on: bool) {
        self.report = on;
    }
    fn take_touched_into(&mut self, into: &mut bool) {
        *into |= std::mem::take(&mut self.touched);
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
    fn full(&mut self, s: &u64, out: &mut Vec<u64>) {
        out.push(*s);
    }
    fn route(_: &u64) -> Route {
        Route::All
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
