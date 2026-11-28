//! The host over a toy dapp and plugin: what it does is the same for any plugin, which `bin/risex-indexer`'s
//! monitor tests show for the real one. Here the frames a worker sees are the plugin's records and the host's
//! own, in order; a batch is extracted once and never spans a block; a dead worker ends the run only when the
//! plugin is critical.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    path::Path,
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

use alloy::primitives::B256;
use rise_engine::{
    glue::Plugins,
    host::{Host, HostOptions, Slot, SlotOptions, Tap, Written},
    replay::{replay_block, run_from},
    status::{Health, HealthLimits, Status},
};
use rise_plugin::{
    Alert, Applied, At, Dapp, Effects, Frame, Intent, Keys, Partition, Plugin, Route, Severity,
    TxView, Worker,
};
use rise_source::{Block, TxLogs};

/// The state is the number of transactions applied; every one touches it. The reducer fails on a transaction whose
/// hash is `FAILS`.
#[derive(Clone)]
struct Counter {
    count: u64,
    touched: bool,
    failed: bool,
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
            touched: false,
            failed: false,
        }
    }
    fn state(&self) -> &u64 {
        &self.count
    }
    fn into_state(self) -> u64 {
        self.count
    }
    fn apply(&mut self, _block: u64, _ts: u64, tx: &TxLogs, _words: Option<&str>) -> Applied {
        self.count += 1;
        self.touched = true;
        self.failed = tx.tx_hash == FAILS;
        Applied {
            errors: u32::from(self.failed),
            undecodable: 0,
        }
    }
    fn first_error(&self) -> Option<&str> {
        self.failed.then_some("the toy's refusal")
    }
    fn begin_block(&mut self, _block: u64, _ts: u64) {}
    fn stand_in(&self) -> Self {
        Self::new(0)
    }
    fn copy_for(&self, _old: &Self) -> Self {
        self.clone()
    }
    fn report_touched(&mut self, _on: bool) {}
    fn take_touched_into(&mut self, into: &mut bool) {
        *into = std::mem::take(&mut self.touched);
    }
}

/// The hash of the transaction the toy reducer fails on.
const FAILS: B256 = B256::repeat_byte(0xEE);

/// What a worker saw, as text, shared with the test.
type Seen = Arc<Mutex<Vec<String>>>;

/// `RESETS` is the plugin's `RESETS_ON_ROLLBACK`: the toy says only what differs, as risk does, unless a test asks
/// for the default.
struct Toy<const CRITICAL: bool, const RESETS: bool = false> {
    touched: bool,
    seen: Seen,
}

struct Watcher {
    seen: Seen,
    /// A frame that makes the worker panic: its thread ends.
    die_at: Option<u64>,
    /// The records this worker was handed, in order: the log above is every worker's.
    mine: Vec<u64>,
}

impl Worker for Watcher {
    type Record = u64;
    type Output = ();

    fn on(&mut self, frame: Frame<u64>, _fx: &mut Effects<()>) {
        if let Frame::Record(count) = &frame
            && self.die_at == Some(*count)
        {
            panic!("the worker was asked to die");
        }
        if let Frame::Record(count) = &frame {
            self.mine.push(*count);
        }
        self.seen.lock().unwrap().push(match frame {
            Frame::Record(count) => format!("record {count}"),
            Frame::Commit(at) => format!("commit {}.{}", at.block, at.tx),
            Frame::Suspect(at) => format!("suspect {}.{}", at.block, at.tx),
            Frame::Settled => "settled".into(),
            Frame::Reset => "reset".into(),
            Frame::Time { .. } => "time".into(),
        });
    }

    /// What the worker saw, written where it is told to.
    fn finish(&mut self, out: &Path) -> std::io::Result<()> {
        std::fs::write(out.join("end"), seen_text(&self.seen))
    }
}

fn seen_text(seen: &Seen) -> String {
    seen.lock().unwrap().join("\n")
}

impl<const CRITICAL: bool, const RESETS: bool> Plugin<Counter> for Toy<CRITICAL, RESETS> {
    type Record = u64;
    type Worker = Watcher;
    const NAME: &'static str = "toy";
    const CRITICAL: bool = CRITICAL;
    const WANTS_TIME: bool = true;
    const RESETS_ON_ROLLBACK: bool = RESETS;

    /// Refuses a state when the test put a line "refuse" in the log it shares with the worker.
    fn accept(&mut self, _s: &u64) -> Result<(), String> {
        if seen(&self.seen).iter().any(|line| line == "refuse") {
            return Err("refused".into());
        }
        Ok(())
    }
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
    fn worker(&self) -> Watcher {
        Watcher {
            seen: Arc::clone(&self.seen),
            die_at: None,
            mine: Vec::new(),
        }
    }
}

const fn options(workers: usize) -> SlotOptions {
    SlotOptions {
        workers,
        queue: 8,
        worker_queue: 64,
        out: None,
        hold: None,
        worker_hold: None,
    }
}

fn started<const C: bool>(batch: usize) -> (Host<Counter>, Counter, Seen) {
    started_with::<C, false>(batch)
}

fn started_with<const C: bool, const R: bool>(batch: usize) -> (Host<Counter>, Counter, Seen) {
    let seen = Seen::default();
    let plugin = Toy::<C, R> {
        touched: false,
        seen: Arc::clone(&seen),
    };
    let mut dapp = Counter::new(0);
    let slot = Slot::<Counter, _>::new(plugin, options(1));
    let host = Host::start(
        vec![Box::new(slot)],
        &HostOptions {
            batch,
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
        &mut dapp,
    )
    .unwrap();
    (host, dapp, seen)
}

fn tx(dapp: &mut Counter, host: &mut Host<Counter>, block: u64, index: u32) {
    tx_received(dapp, host, block, index, None);
}

/// A transaction of a shred that arrived at `received`.
fn tx_received(
    dapp: &mut Counter,
    host: &mut Host<Counter>,
    block: u64,
    index: u32,
    received: Option<Instant>,
) {
    let logs = TxLogs {
        tx_index: index,
        tx_hash: B256::ZERO,
        from: Default::default(),
        first_log_index: 0,
        logs: Vec::new(),
    };
    host.before_tx(dapp, block);
    dapp.apply(block, 0, &logs, None);
    host.note_tx(dapp, &logs, false, At { block, tx: index }, received);
}

fn seen(seen: &Seen) -> Vec<String> {
    seen.lock().unwrap().clone()
}

/// A block of `txs` empty transactions.
fn block(number: u64, txs: u32) -> Block {
    Block {
        number,
        hash: B256::ZERO,
        parent_hash: None,
        timestamp: 1_000 + number,
        txs: (0..txs)
            .map(|tx_index| TxLogs {
                tx_index,
                tx_hash: B256::ZERO,
                from: Default::default(),
                first_log_index: 0,
                logs: Vec::new(),
            })
            .collect(),
    }
}

#[test]
fn a_batch_is_extracted_once_and_never_spans_a_block() {
    let (mut host, mut dapp, log) = started::<true>(3);
    for index in 0..4 {
        tx(&mut dapp, &mut host, 1, index);
    }
    // Three transactions made a batch; the fourth waits.
    assert_eq!(host.pending_notes(), 1);
    // The first transaction of the next block publishes it first, from the state as it is.
    tx(&mut dapp, &mut host, 2, 0);
    assert_eq!(host.pending_notes(), 1);
    host.flush(&dapp);
    let report = host.finish();
    // The start's set, the batch of three, the one that waited, the next block's.
    assert_eq!(
        seen(&log),
        [
            "reset",
            "record 0",
            "commit 0.0",
            "record 3",
            "commit 1.2",
            "record 4",
            "commit 1.3",
            "record 5",
            "commit 2.0"
        ]
    );
    assert_eq!((report.flushes, report.max_batch, report.batch), (3, 3, 3));
}

#[test]
fn a_time_move_extracts_and_a_doubt_is_told_before_the_records() {
    let (mut host, mut dapp, log) = started::<true>(1);
    host.time_moved(&dapp, At { block: 5, tx: 0 }, 77);
    // A failed transaction: the doubt comes before what the flush extracts, and the commit carries it.
    let logs = TxLogs {
        tx_index: 1,
        tx_hash: B256::ZERO,
        from: Default::default(),
        first_log_index: 0,
        logs: Vec::new(),
    };
    dapp.apply(6, 0, &logs, None);
    host.note_tx(&mut dapp, &logs, true, At { block: 6, tx: 1 }, None);
    // Settled by the seal of a block the sealed side's checks passed.
    host.sealed_through(&dapp, 6, 6);
    host.finish();
    assert_eq!(
        seen(&log),
        [
            "reset",
            "record 0",
            "commit 0.0",
            // The time move extracts nothing here; the worker is told the time, and the step commits.
            "time",
            "commit 5.0",
            "suspect 6.1",
            "record 1",
            "commit 6.1",
            "settled",
            "commit 6.0"
        ]
    );
}

/// A plugin that refuses the state it starts on ends the start with an error that names it, before it runs a thread.
#[test]
fn a_plugin_that_refuses_the_state_ends_the_start() {
    let log = Seen::default();
    log.lock().unwrap().push("refuse".into());
    let plugin = Toy::<false> {
        touched: false,
        seen: Arc::clone(&log),
    };
    let mut dapp = Counter::new(0);
    let slot = Slot::<Counter, _>::new(plugin, options(1));
    let started = Host::start(
        vec![Box::new(slot)],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
        &mut dapp,
    );
    assert_eq!(started.err().unwrap().to_string(), "toy: refused");
    assert_eq!(seen(&log), ["refuse"], "no worker was told anything");
}

/// A thread worker is woken only for a flush that gives it something: a commit after no frame is not sent to it.
/// The worker of a critical plugin is called directly, where a commit costs no wake, and still gets every one.
#[test]
fn a_commit_after_no_frame_is_not_sent_to_a_thread() {
    for (critical, expected) in [(false, 2), (true, 3)] {
        let (mut host, mut dapp, log) = if critical {
            started::<true>(1)
        } else {
            started::<false>(1)
        };
        tx(&mut dapp, &mut host, 1, 0);
        // Noted without being applied: nothing is touched, so the extract has no record.
        let logs = TxLogs {
            tx_index: 1,
            tx_hash: B256::ZERO,
            from: Default::default(),
            first_log_index: 0,
            logs: Vec::new(),
        };
        host.note_tx(&mut dapp, &logs, false, At { block: 1, tx: 1 }, None);
        host.finish();
        let commits = seen(&log)
            .iter()
            .filter(|line| line.starts_with("commit"))
            .count();
        assert_eq!(commits, expected, "{:?}", seen(&log));
    }
}

/// The commit that follows no frame is still sent once the plugin's consumer overflowed: the worker is behind, and the
/// commit is what sends its full set. The consumer is held with room for one message, so that at most two messages are
/// ever taken, one by the consumer and one that waits; doubts (a failed transaction, its settling) go on until one
/// finds the queue full, and the flush after it carries nothing for the worker.
#[test]
fn a_commit_after_no_frame_is_sent_once_the_consumer_overflowed() {
    let hold = Arc::new(Mutex::new(()));
    let held = hold.lock().unwrap();
    let seen_by_worker = Seen::default();
    let plugin = Toy::<false> {
        touched: false,
        seen: Arc::clone(&seen_by_worker),
    };
    let mut dapp = Counter::new(0);
    let slot = Slot::<Counter, _>::new(
        plugin,
        SlotOptions {
            queue: 1,
            hold: Some(Arc::clone(&hold)),
            ..options(1)
        },
    );
    let mut host = Host::start(
        vec![Box::new(slot)],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
        &mut dapp,
    )
    .unwrap();
    let logs = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Default::default(),
        first_log_index: 0,
        logs: Vec::new(),
    };
    // Each step is waited for, so that the worker has told its consumer when the next begins.
    let overflows = |host: &Host<Counter>| -> u64 {
        let drops = host.live().drops.lock().unwrap().clone();
        drops
            .values()
            .map(|d| d.queue_overflows.load(Ordering::Relaxed))
            .sum()
    };
    let mut block = 0;
    loop {
        block += 1;
        let before = overflows(&host);
        dapp.apply(block, 0, &logs, None);
        host.note_tx(&mut dapp, &logs, true, At { block, tx: 0 }, None);
        host.probe::<Toy<false>, _>(|_| ());
        if overflows(&host) > before {
            break;
        }
        host.sealed_through(&dapp, block, block);
        host.probe::<Toy<false>, _>(|_| ());
        if overflows(&host) > before {
            break;
        }
    }
    // Nothing touched: only the overflow says the worker is owed a commit.
    host.note_tx(&mut dapp, &logs, false, At { block, tx: 1 }, None);
    drop(held);
    host.finish();
    assert!(
        seen(&seen_by_worker).contains(&format!("commit {block}.1")),
        "{:?}",
        seen(&seen_by_worker)
    );
}

/// A doubt is one period of the run, however many plugins and workers are told of it.
#[test]
fn a_doubt_is_one_period_for_any_number_of_plugins() {
    let mut dapp = Counter::new(0);
    let slots = (0..2)
        .map(|_| {
            let plugin = Toy::<false> {
                touched: false,
                seen: Seen::default(),
            };
            Box::new(Slot::<Counter, _>::new(plugin, options(2)))
                as Box<dyn rise_engine::host::Hosted<Counter>>
        })
        .collect();
    let mut host = Host::start(
        slots,
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: true,
            partition: Partition::default(),
        },
        &mut dapp,
    )
    .unwrap();
    let live = host.live();
    let logs = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Default::default(),
        first_log_index: 0,
        logs: Vec::new(),
    };
    dapp.apply(1, 0, &logs, None);
    host.note_tx(&mut dapp, &logs, true, At { block: 1, tx: 0 }, None);
    assert_eq!(
        live.suspect_periods
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(host.finish().suspect_periods, 1);
}

/// The threads of a plugin that wants the time are told it too, in the commit's message: one message per worker
/// for a time move, as before.
#[test]
fn a_worker_thread_is_told_the_time_before_its_commit() {
    let seen = Seen::default();
    let plugin = Toy::<true> {
        touched: false,
        seen: Arc::clone(&seen),
    };
    let mut dapp = Counter::new(0);
    let slot = Slot::<Counter, _>::new(plugin, options(2));
    let mut host = Host::start(
        vec![Box::new(slot)],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
        &mut dapp,
    )
    .unwrap();
    host.time_moved(&dapp, At { block: 5, tx: 0 }, 77);
    host.finish();
    let log = self::seen(&seen);
    let times: Vec<_> = log.iter().filter(|line| *line == "time").collect();
    assert_eq!(times.len(), 2, "{log:?}");
    // A worker's commit comes after its time, and the two interleave in no order.
    let commits = log.iter().filter(|line| *line == "commit 5.0").count();
    assert_eq!(commits, 2, "{log:?}");
    let first_commit = log.iter().position(|line| line == "commit 5.0").unwrap();
    assert!(log[..first_commit].contains(&"time".to_string()), "{log:?}");
}

#[test]
fn a_dead_worker_is_reported_and_ends_the_run_only_for_a_critical_plugin() {
    for critical in [true, false] {
        let (mut host, mut dapp, ..) = if critical {
            dying::<true>(2)
        } else {
            dying::<false>(2)
        };
        for index in 0..20 {
            tx(&mut dapp, &mut host, 1, index);
            if host.dead().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(host.dead(), critical.then_some(1), "critical: {critical}");
        let report = host.finish();
        assert_eq!(report.shards_dead, 1);
        assert_eq!(report.panicked, 1);
        assert!(!report.healthy());
    }
}

/// A worker far behind a fast one still gives its flushes their verdict: the ring that keeps them is as deep as the
/// deepest worker queue, so a flush is not taken before the slowest worker could end it. Worker 1 is held while the
/// loop numbers three times 1,024 flushes, half of them for it alone; none is measured short or missed.
#[test]
fn a_worker_far_behind_does_not_shorten_or_lose_a_verdict() {
    const FLUSHES: u32 = 3 * 1024;
    let hold = Arc::new(Mutex::new(()));
    let held = hold.lock().unwrap();
    let plugin = Toy::<false> {
        touched: false,
        seen: Seen::default(),
    };
    let mut dapp = Counter::new(0);
    let slot = Slot::<Counter, _>::new(
        plugin,
        SlotOptions {
            worker_queue: 4 * FLUSHES as usize,
            worker_hold: Some((Arc::clone(&hold), Some(1))),
            ..options(2)
        },
    );
    let mut host = Host::start(
        vec![Box::new(slot)],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
        &mut dapp,
    )
    .unwrap();
    for index in 0..FLUSHES {
        tx_received(&mut dapp, &mut host, 1, index, Some(Instant::now()));
    }
    std::thread::sleep(Duration::from_millis(300));
    drop(held);
    let report = host.finish();
    assert_eq!(report.shard_overflows, 0, "the queue held every frame");
    assert_eq!(report.shred_to_verdict.count, u64::from(FLUSHES));
    assert_eq!(report.late_verdicts, 0);
    // Half the flushes were for the held worker alone: they ended after the wait.
    assert!(
        report.shred_to_verdict.p99_us >= 200_000,
        "{:?}",
        report.shred_to_verdict
    );
}

/// Every plugin has its counters of drops filed from the start, the critical one too, at 0: the metrics have a series
/// for each before anything is dropped.
#[test]
fn every_plugin_has_its_drops_from_the_start() {
    let (host, ..) = dying::<false>(1);
    let live = host.live();
    let drops = live.drops.lock().unwrap();
    assert_eq!(drops.keys().copied().collect::<Vec<_>>(), ["dying", "toy"]);
    assert!(
        drops
            .values()
            .all(|d| d.queue_overflows.load(Ordering::Relaxed) == 0)
    );
}

/// A plugin with `workers` workers, of which the one that owns the odd counts dies on the first record it is sent
/// after the start, beside a critical one that does not: its log is the last of the three.
fn dying<const C: bool>(workers: usize) -> (Host<Counter>, Counter, Seen, Seen) {
    dying_named::<C, 0>(workers)
}

/// `NAMED` 1 gives the plugin a name of its own, so that a test that reads the process's log can tell its lines.
fn dying_named<const C: bool, const NAMED: u8>(
    workers: usize,
) -> (Host<Counter>, Counter, Seen, Seen) {
    struct Dying<const C: bool, const NAMED: u8>(Toy<C>);
    impl<const C: bool, const NAMED: u8> Plugin<Counter> for Dying<C, NAMED> {
        type Record = u64;
        type Worker = Watcher;
        const NAME: &'static str = if NAMED == 1 { "dying-logged" } else { "dying" };
        const CRITICAL: bool = C;

        fn note(&mut self, tx: &TxView<'_, Counter>) {
            Plugin::<Counter>::note(&mut self.0, tx);
        }
        fn extract(&mut self, s: &u64, out: &mut Vec<u64>) {
            Plugin::<Counter>::extract(&mut self.0, s, out);
        }
        fn full(&mut self, s: &u64, keys: &Keys, out: &mut Vec<u64>) {
            Plugin::<Counter>::full(&mut self.0, s, keys, out);
        }
        fn route(r: &u64) -> Route {
            Route::To(*r)
        }
        fn worker(&self) -> Watcher {
            Watcher {
                seen: Arc::clone(&self.0.seen),
                // Worker 1 owns the odd counts: the first transaction's.
                die_at: Some(1),
                mine: Vec::new(),
            }
        }
    }
    let seen = Seen::default();
    let plugin = Dying::<C, NAMED>(Toy {
        touched: false,
        seen: Arc::clone(&seen),
    });
    let mut dapp = Counter::new(0);
    let slot = Slot::<Counter, _>::new(plugin, options(workers));
    let risk = Seen::default();
    let beside = Slot::<Counter, _>::new(
        Toy::<true> {
            touched: false,
            seen: Arc::clone(&risk),
        },
        options(1),
    );
    let host = Host::start(
        vec![Box::new(slot), Box::new(beside)],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
        &mut dapp,
    )
    .unwrap();
    (host, dapp, seen, risk)
}

/// Records the frames it is handed, as the workers' log does.
struct Log(Seen);

impl Tap<u64> for Log {
    fn frame(&mut self, frame: &Frame<u64>) {
        self.0.lock().unwrap().push(match frame {
            Frame::Record(count) => format!("record {count}"),
            Frame::Commit(at) => format!("commit {}.{}", at.block, at.tx),
            Frame::Suspect(at) => format!("suspect {}.{}", at.block, at.tx),
            Frame::Settled => "settled".into(),
            Frame::Reset => "reset".into(),
            Frame::Time { .. } => "time".into(),
        });
    }
    fn block_starts(&mut self, _block: u64, _doubt: Option<At>) {}
    fn written(&self) -> Written {
        Written::default()
    }
    fn file(&self) -> Option<(&std::path::Path, u64)> {
        None
    }
}

/// Records the blocks it is told start, and nothing else.
struct Starts(Seen);

impl Tap<u64> for Starts {
    fn frame(&mut self, _frame: &Frame<u64>) {}
    fn block_starts(&mut self, block: u64, _doubt: Option<At>) {
        self.0.lock().unwrap().push(format!("block {block}"));
    }
    fn written(&self) -> Written {
        Written::default()
    }
    fn file(&self) -> Option<(&std::path::Path, u64)> {
        None
    }
}

/// A tap with a file, as the feed's ring is.
struct Filed;

impl Tap<u64> for Filed {
    fn frame(&mut self, _frame: &Frame<u64>) {}
    fn block_starts(&mut self, _block: u64, _doubt: Option<At>) {}
    fn written(&self) -> Written {
        Written::default()
    }
    fn file(&self) -> Option<(&std::path::Path, u64)> {
        Some((Path::new("ring"), 1))
    }
}

/// A tap of one kind or the other.
type MakeTap = fn() -> Box<dyn Tap<u64>>;

/// The feed's counters are one set for the run, which every slot with a tap overwrites, with a file or without: a
/// second plugin with a tap is refused, and the host starts.
#[test]
fn a_second_slot_with_a_tap_is_refused() {
    let toy = || Toy::<true> {
        touched: false,
        seen: Seen::default(),
    };
    let tapped = |tap: Box<dyn Tap<u64>>| {
        Box::new(Slot::<Counter, _>::new(toy(), options(1)).with_tap(tap))
            as Box<dyn rise_engine::host::Hosted<Counter>>
    };
    let options = HostOptions {
        batch: 1,
        effects: None,
        block: 0,
        lossless: false,
        partition: Partition::default(),
    };
    let mut dapp = Counter::new(0);
    Host::start(vec![tapped(Box::new(Filed))], &options, &mut dapp)
        .unwrap()
        .finish();
    let taps: [MakeTap; 2] = [|| Box::new(Filed), || Box::new(Starts(Seen::default()))];
    for (first, second) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        let error = Host::start(
            vec![tapped(taps[first]()), tapped(taps[second]())],
            &options,
            &mut dapp,
        )
        .err()
        .unwrap();
        assert!(
            error.to_string().contains("more than one plugin"),
            "{first} {second}: {error}"
        );
    }
}

/// A tap is told of a block once, when it is above every one so far: not for each transaction, and not for a
/// block pending sees again after a rollback.
#[test]
fn a_tap_is_told_of_a_block_only_when_it_is_above_the_last() {
    let starts = Seen::default();
    let plugin = Toy::<true> {
        touched: false,
        seen: Seen::default(),
    };
    let mut dapp = Counter::new(0);
    let slot =
        Slot::<Counter, _>::new(plugin, options(1)).with_tap(Box::new(Starts(Arc::clone(&starts))));
    let mut host = Host::start(
        vec![Box::new(slot)],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
        &mut dapp,
    )
    .unwrap();
    for (block, index) in [(1, 0), (1, 1), (2, 0), (2, 1), (1, 0), (3, 0)] {
        tx(&mut dapp, &mut host, block, index);
    }
    host.finish();
    assert_eq!(seen(&starts), ["block 1", "block 2", "block 3"]);
}

/// What a worker and a tap see of a rollback, with and without a cause the run went on past.
fn rolled_back<const RESETS: bool>(condemned: bool) -> (Vec<String>, Vec<String>) {
    rolled_back_after::<RESETS>(condemned, false)
}

/// The same, after the time moved at block 4 (`moved`).
fn rolled_back_after<const RESETS: bool>(
    condemned: bool,
    moved: bool,
) -> (Vec<String>, Vec<String>) {
    let (workers, tap) = (Seen::default(), Seen::default());
    let plugin = Toy::<true, RESETS> {
        touched: false,
        seen: Arc::clone(&workers),
    };
    let mut dapp = Counter::new(0);
    let slot =
        Slot::<Counter, _>::new(plugin, options(1)).with_tap(Box::new(Log(Arc::clone(&tap))));
    let mut host = Host::start(
        vec![Box::new(slot)],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
        &mut dapp,
    )
    .unwrap();
    if moved {
        host.time_moved(&dapp, At { block: 4, tx: 0 }, 99);
    }
    if condemned {
        host.condemned(&dapp, At { block: 5, tx: 0 });
    }
    host.rolled_back(&dapp, At { block: 6, tx: 0 });
    host.finish();
    (seen(&workers), seen(&tap))
}

#[test]
fn a_rollback_settles_the_doubt_and_a_condemned_run_begins_it_again_at_its_cause_for_every_reader()
{
    let (workers, tap) = rolled_back::<false>(false);
    assert_eq!(
        workers,
        [
            "reset",
            "record 0",
            "commit 0.0",
            "record 0",
            "settled",
            "commit 6.0"
        ]
    );
    assert_eq!(tap, workers);
    // The cause is still in force after the rollback: the doubt is settled and begins again at the cause, so that a
    // reader that held another doubt holds this one.
    let (workers, tap) = rolled_back::<false>(true);
    assert_eq!(
        workers,
        [
            "reset",
            "record 0",
            "commit 0.0",
            "suspect 5.0",
            "commit 5.0",
            "record 0",
            "settled",
            "suspect 5.0",
            "commit 6.0"
        ]
    );
    assert_eq!(tap, workers);
}

/// The same for a plugin that keeps the default `rolled_back`: the rebuild's frames carry the settling and the doubt in
/// the same places, with the reset first.
#[test]
fn a_rollback_that_resets_settles_the_doubt_and_begins_it_again_at_the_cause_in_the_same_places() {
    let (workers, tap) = rolled_back::<true>(false);
    assert_eq!(
        workers,
        [
            "reset",
            "record 0",
            "commit 0.0",
            "reset",
            "record 0",
            "settled",
            "commit 6.0"
        ]
    );
    assert_eq!(tap, workers);
    let (workers, tap) = rolled_back::<true>(true);
    assert_eq!(
        workers,
        [
            "reset",
            "record 0",
            "commit 0.0",
            "suspect 5.0",
            "commit 5.0",
            "reset",
            "record 0",
            "settled",
            "suspect 5.0",
            "commit 6.0"
        ]
    );
    assert_eq!(tap, workers);
}

/// A rebuild ends its records with the last time the host sent, so that a worker that evaluates at the time holds
/// what it did before; before any time was sent it carries none.
#[test]
fn a_rebuild_ends_with_the_last_time() {
    let (workers, tap) = rolled_back_after::<true>(false, true);
    assert_eq!(
        workers,
        [
            "reset",
            "record 0",
            "commit 0.0",
            "time",
            "commit 4.0",
            "reset",
            "record 0",
            "time",
            "settled",
            "commit 6.0"
        ]
    );
    assert_eq!(tap[tap.len() - 5..], workers[workers.len() - 5..]);
}

/// A plugin that is not critical loses a worker and the run goes on: nothing ends it, the plugin's report says
/// how many of its workers ended, and the run is no longer sound.
#[test]
fn a_dead_worker_of_a_plugin_that_is_not_critical_does_not_end_the_run() {
    let (mut host, mut dapp, log, _) = dying::<false>(2);
    for index in 0..20 {
        tx(&mut dapp, &mut host, 1, index);
        assert_eq!(host.dead(), None, "the run is not ended by it");
        std::thread::sleep(Duration::from_millis(10));
    }
    let report = host.finish();
    // The worker that lived took the frames that came after the other one ended: count 20 is even.
    assert!(
        seen(&log).contains(&"record 20".to_string()),
        "{:?}",
        seen(&log)
    );
    let dying = report.plugins.iter().find(|p| p.name == "dying").unwrap();
    assert_eq!(dying.dead, 1);
    assert!(!report.healthy());
}

/// The death of a worker of a plugin that is not critical is reported while the run goes on: one error line naming the
/// plugin and the worker, the plugin's counter, and a health verdict that says so.
#[test]
fn a_dead_worker_of_a_plugin_that_is_not_critical_is_reported_once() {
    log();
    let (mut host, mut dapp, ..) = dying_named::<false, 1>(2);
    let status = Status::new(Arc::default(), "test");
    status.attach_live(host.live());
    assert_eq!(status.read().plugins_dead, [("dying-logged", 0)]);
    for index in 0..20 {
        tx(&mut dapp, &mut host, 1, index);
        std::thread::sleep(Duration::from_millis(10));
    }
    let snapshot = status.read();
    assert_eq!(snapshot.plugins_dead, [("dying-logged", 1)]);
    let Health::Unhealthy(why) = snapshot.health(&HealthLimits::default()) else {
        panic!("a dead worker is not healthy");
    };
    assert!(
        why.iter()
            .any(|why| why.contains("plugin's worker is dead"))
    );
    host.finish();
    let log = log().text();
    let lines: Vec<_> = log
        .lines()
        .filter(|line| line.contains("plugin=\"dying-logged\""))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("ERROR"), "{log}");
    assert!(lines[0].contains("worker=1"), "{log}");
}

/// The process's log, from the first call on: a scoped subscriber of one test would miss the lines of a call site
/// that another test's thread reached first.
fn log() -> &'static Captured {
    static LOG: std::sync::OnceLock<Captured> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        let captured = Captured::default();
        let writer = captured.clone();
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        )
        .unwrap();
        captured
    })
}

/// What a test's subscriber wrote.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The same with one worker, whose worker has a thread of its own: a panic in it ends that thread, not
/// the pending thread, and the plugin beside it goes on publishing.
#[test]
fn a_one_worker_plugin_that_is_not_critical_dies_on_its_own_thread_and_the_run_goes_on() {
    let (mut host, mut dapp, _, risk) = dying::<false>(1);
    for index in 0..20 {
        tx(&mut dapp, &mut host, 1, index);
        assert_eq!(host.dead(), None, "the run is not ended by it");
        std::thread::sleep(Duration::from_millis(10));
    }
    let report = host.finish();
    assert!(
        seen(&risk).contains(&"record 20".to_string()),
        "{:?}",
        seen(&risk)
    );
    let dying = report.plugins.iter().find(|p| p.name == "dying").unwrap();
    assert_eq!(dying.dead, 1);
    assert_eq!(report.shards_dead, 1);
    assert_eq!(report.panicked, 1);
    assert!(!report.healthy());
}

/// Which thread a plugin's workers take their frames on: a critical plugin's only worker is called on the pending
/// thread, every other worker has a thread of its own.
#[test]
fn only_a_critical_plugins_only_worker_runs_on_the_pending_thread() {
    struct Where<const C: bool>(Arc<Mutex<Vec<std::thread::ThreadId>>>);
    struct Here(Arc<Mutex<Vec<std::thread::ThreadId>>>);
    impl Worker for Here {
        type Record = u64;
        type Output = ();
        fn on(&mut self, _frame: Frame<u64>, _fx: &mut Effects<()>) {
            self.0.lock().unwrap().push(std::thread::current().id());
        }
    }
    impl<const C: bool> Plugin<Counter> for Where<C> {
        type Record = u64;
        type Worker = Here;
        const NAME: &'static str = "where";
        const CRITICAL: bool = C;

        fn note(&mut self, _tx: &TxView<'_, Counter>) {}
        fn extract(&mut self, s: &u64, out: &mut Vec<u64>) {
            out.push(*s);
        }
        fn full(&mut self, _s: &u64, _keys: &Keys, _out: &mut Vec<u64>) {}
        fn route(r: &u64) -> Route {
            Route::To(*r)
        }
        fn worker(&self) -> Here {
            Here(Arc::clone(&self.0))
        }
    }
    fn threads<const C: bool>(workers: usize) -> Vec<std::thread::ThreadId> {
        let on = Arc::default();
        let mut dapp = Counter::new(0);
        let slot = Slot::<Counter, _>::new(Where::<C>(Arc::clone(&on)), options(workers));
        let mut host = Host::start(
            vec![Box::new(slot)],
            &HostOptions {
                batch: 1,
                effects: None,
                block: 0,
                lossless: false,
                partition: Partition::default(),
            },
            &mut dapp,
        )
        .unwrap();
        for index in 0..4 {
            tx(&mut dapp, &mut host, 1, index);
        }
        host.finish();
        let on = on.lock().unwrap().clone();
        assert!(!on.is_empty());
        on
    }
    let pending = std::thread::current().id();
    assert!(threads::<true>(1).iter().all(|on| *on == pending));
    assert!(threads::<true>(2).iter().all(|on| *on != pending));
    assert!(threads::<false>(1).iter().all(|on| *on != pending));
    assert!(threads::<false>(2).iter().all(|on| *on != pending));
}

/// Raises, for the count it was last told: `odd` for the count when it is odd, `seen` once there is a count,
/// and an intent to send the odd count. What a fresh worker raises for what it holds (`full_output`) is the
/// same, so that the effects depend on the last record only.
struct Raiser {
    last: Option<u64>,
}

impl Raiser {
    fn raise(&self, fx: &mut Effects<()>) {
        let Some(count) = self.last else {
            return;
        };
        let alert = |name, subject, active| Alert {
            name,
            subject,
            active,
            severity: Severity::Warn,
            value: i128::from(count),
        };
        fx.alerts.push(alert("seen", 0, count > 0));
        fx.alerts.push(alert("odd", count, count % 2 == 1));
        if count % 2 == 1 {
            fx.intents.push(Intent {
                key: B256::with_last_byte(count as u8),
                to: Default::default(),
                data: Default::default(),
                deadline_block: 100,
                priority: 1,
            });
        }
    }
}

impl Worker for Raiser {
    type Record = u64;
    type Output = ();

    fn on(&mut self, frame: Frame<u64>, fx: &mut Effects<()>) {
        match frame {
            Frame::Record(count) => {
                // The odd count it held is over: say so, as a worker that keeps what it raised does.
                if let Some(before) = self.last.replace(count)
                    && before % 2 == 1
                    && before != count
                {
                    fx.alerts.push(Alert {
                        name: "odd",
                        subject: before,
                        active: false,
                        severity: Severity::Warn,
                        value: i128::from(count),
                    });
                }
                self.raise(fx);
            }
            Frame::Reset => self.last = None,
            _ => {}
        }
    }

    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        self.raise(fx);
    }
}

struct Raising;

impl Plugin<Counter> for Raising {
    type Record = u64;
    type Worker = Raiser;
    const NAME: &'static str = "raising";

    fn note(&mut self, _tx: &TxView<'_, Counter>) {}
    fn extract(&mut self, s: &u64, out: &mut Vec<u64>) {
        out.push(*s);
    }
    fn full(&mut self, s: &u64, keys: &Keys, out: &mut Vec<u64>) {
        if keys.owns(*s) {
            out.push(*s);
        }
    }
    fn route(r: &u64) -> Route {
        Route::To(*r)
    }
    fn worker(&self) -> Raiser {
        Raiser { last: None }
    }
}

/// A host over `Raising`, started on the state `count` of block `block`, that writes its effects under `dir`.
fn raising(dir: &std::path::Path, count: u64, block: u64) -> (Host<Counter>, Counter) {
    let mut dapp = Counter::new(count);
    let slot = Slot::<Counter, _>::new(Raising, options(1));
    let options = HostOptions {
        batch: 1,
        effects: Some(dir.to_path_buf()),
        block,
        lossless: false,
        partition: Partition::default(),
    };
    let host = Host::start(vec![Box::new(slot)], &options, &mut dapp).unwrap();
    (host, dapp)
}

/// The lines of a file of the effects, none when the run made none.
fn written(dir: &std::path::Path, name: &str) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join(name)).map_or_else(
        |_| Vec::new(),
        |text| {
            text.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        },
    )
}

/// The alerts that are on after these lines, by name and subject.
fn on(lines: &[serde_json::Value]) -> std::collections::BTreeSet<(String, u64)> {
    let mut on = std::collections::BTreeSet::new();
    for line in lines {
        let key = (
            line["name"].as_str().unwrap().to_owned(),
            line["subject"].as_u64().unwrap(),
        );
        if line["active"].as_bool().unwrap() {
            on.insert(key);
        } else {
            on.remove(&key);
        }
    }
    on
}

fn keys(lines: &[serde_json::Value]) -> Vec<&str> {
    lines.iter().map(|l| l["key"].as_str().unwrap()).collect()
}

/// After a rollback the plugin's alerts and intents are what a fresh start from the restored state has: the
/// alerts that are on are the same, an alert that was on and the restored state lacks is cleared, and an intent
/// that was sent is not sent again, since the restored state wants what the rolled-back one had sent.
#[test]
fn a_rollback_leaves_every_plugin_as_a_fresh_start() {
    for restored in [2, 1] {
        let (rolled, fresh) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (mut host, mut dapp) = raising(rolled.path(), 0, 0);
        for index in 0..3 {
            tx(&mut dapp, &mut host, 1, index);
        }
        host.rolled_back(&Counter::new(restored), At { block: 2, tx: 0 });
        host.finish();
        let (host, _) = raising(fresh.path(), restored, 0);
        host.finish();

        let (rolled_alerts, fresh_alerts) = (
            written(rolled.path(), "alerts.jsonl"),
            written(fresh.path(), "alerts.jsonl"),
        );
        // Count 3 was odd, so its alert was on before the rollback; neither restored count has it.
        assert!(
            on(&rolled_alerts[..rolled_alerts.len()])
                .iter()
                .all(|(name, subject)| (name.as_str(), *subject) != ("odd", 3)),
            "odd 3 is still on: {rolled_alerts:?}"
        );
        assert!(
            rolled_alerts
                .iter()
                .any(|l| l["name"] == "odd" && l["subject"] == 3 && l["active"] == true),
            "odd 3 was never on: {rolled_alerts:?}"
        );
        assert_eq!(
            on(&rolled_alerts),
            on(&fresh_alerts),
            "restored to {restored}"
        );
        // Counts 1 and 3 were each sent once. A restored 1 wants what was sent, so it is not sent again, where a
        // fresh start sends it (it has sent nothing).
        let (rolled_intents, fresh_intents) = (
            written(rolled.path(), "intents.jsonl"),
            written(fresh.path(), "intents.jsonl"),
        );
        assert_eq!(keys(&rolled_intents).len(), 2, "{rolled_intents:?}");
        let wanted: Vec<String> = (restored % 2 == 1)
            .then(|| B256::with_last_byte(restored as u8).to_string())
            .into_iter()
            .collect();
        assert_eq!(keys(&fresh_intents), wanted);
    }
}

/// A worker that holds every count it was told and alerts on each, as a keeper holds what it wants done. It writes
/// what it holds at each commit to `seen`.
struct Holder {
    held: std::collections::BTreeSet<u64>,
    seen: Seen,
}

impl Worker for Holder {
    type Record = u64;
    type Output = ();

    fn on(&mut self, frame: Frame<u64>, fx: &mut Effects<()>) {
        match frame {
            Frame::Record(count) => {
                self.held.insert(count);
                self.alert(count, fx);
            }
            Frame::Reset => self.held.clear(),
            Frame::Commit(_) => self.seen.lock().unwrap().push(format!("{:?}", self.held)),
            _ => {}
        }
    }

    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        for &count in &self.held {
            self.alert(count, fx);
        }
    }
}

impl Holder {
    fn alert(&self, count: u64, fx: &mut Effects<()>) {
        fx.alerts.push(Alert {
            name: "held",
            subject: count,
            active: true,
            severity: Severity::Warn,
            value: 0,
        });
    }
}

/// A plugin that keeps the default `rolled_back`, which is `full`: the restored state's records and nothing of the
/// rolled-back blocks'.
struct Holding<const RESETS: bool>(Seen);

impl<const RESETS: bool> Plugin<Counter> for Holding<RESETS> {
    type Record = u64;
    type Worker = Holder;
    const NAME: &'static str = "holding";
    const RESETS_ON_ROLLBACK: bool = RESETS;

    fn note(&mut self, _tx: &TxView<'_, Counter>) {}
    fn extract(&mut self, s: &u64, out: &mut Vec<u64>) {
        out.push(*s);
    }
    fn full(&mut self, s: &u64, keys: &Keys, out: &mut Vec<u64>) {
        if keys.owns(*s) {
            out.push(*s);
        }
    }
    fn route(r: &u64) -> Route {
        Route::To(*r)
    }
    fn worker(&self) -> Holder {
        Holder {
            held: Default::default(),
            seen: Arc::clone(&self.0),
        }
    }
}

/// A host over `Holding`, started on the state `count`, that writes its alerts under `dir`.
fn holding<const RESETS: bool>(
    dir: &std::path::Path,
    count: u64,
) -> (Host<Counter>, Counter, Seen) {
    let seen = Seen::default();
    let mut dapp = Counter::new(count);
    let slot = Slot::<Counter, _>::new(Holding::<RESETS>(Arc::clone(&seen)), options(1));
    let options = HostOptions {
        batch: 1,
        effects: Some(dir.to_path_buf()),
        block: 0,
        lossless: false,
        partition: Partition::default(),
    };
    (
        Host::start(vec![Box::new(slot)], &options, &mut dapp).unwrap(),
        dapp,
        seen,
    )
}

/// A worker that holds a key which only the rolled-back blocks knew forgets it at the rollback, and what it then
/// raises is what a fresh start from the restored state raises: the host sends it a reset, the restored state's
/// records and its full set, since the records alone cannot name what to drop.
#[test]
fn a_rollback_makes_a_worker_forget_the_keys_only_the_rolled_back_blocks_knew() {
    for restored in [2, 1] {
        let (rolled, fresh) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (mut host, mut dapp, held) = holding::<true>(rolled.path(), 0);
        for index in 0..3 {
            tx(&mut dapp, &mut host, 1, index);
        }
        host.rolled_back(&Counter::new(restored), At { block: 2, tx: 0 });
        host.finish();
        // The worker is a thread: what it saw is read once it has taken everything.
        let after = seen(&held);
        assert!(
            after.iter().any(|held| held == "{0, 1, 2, 3}"),
            "the worker held the rolled-back counts: {after:?}"
        );
        assert_eq!(
            after.last().unwrap(),
            &format!("{{{restored}}}"),
            "restored to {restored}: {after:?}"
        );

        let (host, _, _) = holding::<true>(fresh.path(), restored);
        host.finish();
        assert_eq!(
            on(&written(rolled.path(), "alerts.jsonl")),
            on(&written(fresh.path(), "alerts.jsonl")),
            "restored to {restored}"
        );
    }
}

/// A plugin that sets `RESETS_ON_ROLLBACK` to false, as one that overrides `rolled_back` does (risk), is sent the
/// records of its `rolled_back` and no reset: the frames it had before the reset existed.
#[test]
fn a_plugin_that_does_not_reset_on_a_rollback_keeps_what_it_held() {
    let dir = tempfile::tempdir().unwrap();
    let (mut host, mut dapp, held) = holding::<false>(dir.path(), 0);
    for index in 0..3 {
        tx(&mut dapp, &mut host, 1, index);
    }
    host.rolled_back(&Counter::new(2), At { block: 2, tx: 0 });
    host.finish();
    let after = seen(&held);
    assert!(
        after.last().unwrap().contains('3'),
        "without a reset the worker keeps what it held: {after:?}"
    );
}

/// The frames the default plugin's worker sees at a rollback, in order: a reset, the restored state's record, the
/// settling and a commit; the frames of a plugin that does not reset are the record, the settling and the commit.
#[test]
fn a_rollback_is_a_reset_the_records_the_settling_and_a_commit() {
    let (mut host, mut dapp, log) = started_with::<false, true>(1);
    for index in 0..2 {
        tx(&mut dapp, &mut host, 1, index);
    }
    // The worker is a thread: what it saw is read once it has taken everything, before the rollback and after it.
    host.probe::<Toy<false, true>, _>(|_| ());
    let before = seen(&log).len();
    host.rolled_back(&Counter::new(1), At { block: 2, tx: 0 });
    host.probe::<Toy<false, true>, _>(|_| ());
    assert_eq!(
        seen(&log)[before..],
        ["reset", "record 1", "settled", "commit 2.0"]
    );
    host.finish();
}

/// A restart has no sink and no in-flight table: every alert the state has on is written once, none is cleared
/// (there was nothing to clear), and the intent the state wants is sent.
#[test]
fn a_restart_raises_each_active_alert_once() {
    let dir = tempfile::tempdir().unwrap();
    let (host, _) = raising(dir.path(), 3, 0);
    host.finish();
    let alerts = written(dir.path(), "alerts.jsonl");
    let lines: Vec<_> = alerts
        .iter()
        .map(|l| {
            (
                l["name"].as_str().unwrap(),
                l["subject"].as_u64().unwrap(),
                l["active"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(lines.len(), 2, "{alerts:?}");
    assert!(
        lines.contains(&("seen", 0, true)) && lines.contains(&("odd", 3, true)),
        "{lines:?}"
    );
    assert_eq!(written(dir.path(), "intents.jsonl").len(), 1);
    // A run that has nothing on writes neither file.
    let quiet = tempfile::tempdir().unwrap();
    let (host, _) = raising(quiet.path(), 0, 0);
    host.finish();
    assert!(
        !quiet.path().join("alerts.jsonl").exists() && !quiet.path().join("intents.jsonl").exists()
    );
}

/// A plugin whose worker raises nothing, and whose start comes late: its full set arrives after the other
/// plugin's alerts are on.
struct Late;

struct Silent;

impl Worker for Silent {
    type Record = u64;
    type Output = ();

    fn on(&mut self, _frame: Frame<u64>, _fx: &mut Effects<()>) {}
}

impl Plugin<Counter> for Late {
    type Record = u64;
    type Worker = Silent;
    const NAME: &'static str = "late";

    fn note(&mut self, _tx: &TxView<'_, Counter>) {}
    fn extract(&mut self, _s: &u64, _out: &mut Vec<u64>) {}
    fn full(&mut self, _s: &u64, _keys: &Keys, _out: &mut Vec<u64>) {
        std::thread::sleep(Duration::from_millis(200));
    }
    fn route(r: &u64) -> Route {
        Route::To(*r)
    }
    fn worker(&self) -> Silent {
        Silent
    }
}

/// One plugin's full set is about its own workers: another plugin's worker with the same index keeps its alerts.
#[test]
fn one_plugins_full_set_leaves_another_plugins_alerts_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut dapp = Counter::new(3);
    let options = HostOptions {
        batch: 1,
        effects: Some(dir.path().to_path_buf()),
        block: 0,
        lossless: false,
        partition: Partition::default(),
    };
    let plugins: Vec<Box<dyn rise_engine::host::Hosted<Counter>>> = vec![
        Box::new(Slot::<Counter, _>::new(Raising, self::options(1))),
        Box::new(Slot::<Counter, _>::new(Late, self::options(1))),
    ];
    Host::start(plugins, &options, &mut dapp).unwrap().finish();
    let alerts = written(dir.path(), "alerts.jsonl");
    assert!(
        alerts.iter().all(|line| line["active"] == true),
        "{alerts:?}"
    );
    assert_eq!(on(&alerts).len(), 2, "{alerts:?}");
}

/// A start's intents are judged at the block it starts on: one whose deadline (100) is already past is
/// expired and not sent, and the lines of a start say the block they are of.
#[test]
fn a_start_judges_its_intents_at_the_block_it_starts_on() {
    let (late, early) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    raising(late.path(), 3, 150).0.finish();
    raising(early.path(), 3, 50).0.finish();
    assert!(written(late.path(), "intents.jsonl").is_empty());
    assert_eq!(written(early.path(), "intents.jsonl").len(), 1);
    let alerts = written(late.path(), "alerts.jsonl");
    assert_eq!(alerts.len(), 2);
    assert!(
        alerts.iter().all(|line| line["at"]["block"] == 150),
        "{alerts:?}"
    );
}

#[test]
fn finish_into_has_each_worker_write_what_it_holds_once_it_has_taken_everything() {
    let (mut host, mut dapp, _) = started::<true>(1);
    tx(&mut dapp, &mut host, 1, 0);
    let out = tempfile::tempdir().unwrap();
    host.finish_into(out.path()).unwrap();
    let written = std::fs::read_to_string(out.path().join("end")).unwrap();
    // The record and its commit were taken before the worker was told to finish.
    assert!(written.ends_with("record 1\ncommit 1.0"), "{written}");
}

#[test]
fn a_worker_that_cannot_write_its_end_output_is_named_and_the_run_still_ends() {
    let (mut host, mut dapp, _) = started::<true>(1);
    tx(&mut dapp, &mut host, 1, 0);
    let out = tempfile::tempdir().unwrap();
    let error = host
        .finish_into(&out.path().join("missing"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("toy worker 0"), "{error}");
}

/// A host over `Toy` (which does not override `Plugin::partition`) for partition `of`, with `workers` workers.
fn started_in(partition: &str, workers: usize) -> (Host<Counter>, Counter, Seen) {
    let seen = Seen::default();
    let plugin = Toy::<true> {
        touched: false,
        seen: Arc::clone(&seen),
    };
    let mut dapp = Counter::new(0);
    let slot = Slot::<Counter, _>::new(plugin, options(workers));
    let host = Host::start(
        vec![Box::new(slot)],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: true,
            partition: partition.parse().unwrap(),
        },
        &mut dapp,
    )
    .unwrap();
    (host, dapp, seen)
}

/// A keyed plugin that never heard of partitions extracts a record for every key; the host hands a worker only
/// the records of the keys its partition owns, whatever the plugin did. The host's own frames go to everyone.
#[test]
fn a_keyed_record_of_another_partition_reaches_no_worker_whatever_the_plugin_does() {
    let (mut host, mut dapp, log) = started_in("1/2", 1);
    for index in 0..4 {
        tx(&mut dapp, &mut host, 1, index);
    }
    host.finish();
    // The start's full set (key 0 is partition 0's), then records 1 and 3 of the four transactions; every
    // commit comes, since a commit is for every worker.
    assert_eq!(
        seen(&log),
        [
            "reset",
            "commit 0.0",
            "record 1",
            "commit 1.0",
            "commit 1.1",
            "record 3",
            "commit 1.2",
            "commit 1.3"
        ]
    );
}

/// With workers on threads the partition's keys are spread by `(key / N) % workers`, and the other
/// partition's reach none of them.
#[test]
fn the_workers_of_a_partition_see_only_its_keys() {
    let (mut host, mut dapp, log) = started_in("0/2", 2);
    for index in 0..8 {
        tx(&mut dapp, &mut host, 1, index);
    }
    // What each worker was handed, which waits for the threads to take what the loop sent.
    let split = host.probe::<Toy<true>, _>(|worker| worker.mine.clone());
    host.finish();
    let records: Vec<u64> = seen(&log)
        .iter()
        .filter_map(|line| line.strip_prefix("record ")?.parse().ok())
        .collect();
    // Counts 1..=8 are what the transactions leave; the even ones are partition 0's, and the start's key 0.
    let mut sorted = records.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, [0, 2, 4, 6, 8], "{records:?}");
    // The keys 0, 2, 4, 6, 8 of the partition are its keys 0 to 4: worker `(key / 2) % 2` has the even ones of them.
    assert_eq!(split, [vec![0, 4, 8], vec![2, 6]]);
}

/// A plugin that wants to know its partition is told it once, before the start's full set and the first note.
#[test]
fn a_plugin_is_told_its_partition_before_its_first_note() {
    struct Telling(Toy<true>, Seen);
    impl Plugin<Counter> for Telling {
        type Record = u64;
        type Worker = Watcher;
        const NAME: &'static str = "telling";
        fn partition(&mut self, partition: Partition) {
            self.1
                .lock()
                .unwrap()
                .push(format!("partition {partition}"));
        }
        fn note(&mut self, tx: &TxView<'_, Counter>) {
            self.1.lock().unwrap().push("note".into());
            self.0.note(tx);
        }
        fn extract(&mut self, s: &u64, out: &mut Vec<u64>) {
            self.0.extract(s, out);
        }
        fn full(&mut self, s: &u64, keys: &Keys, out: &mut Vec<u64>) {
            self.1.lock().unwrap().push("full".into());
            self.0.full(s, keys, out);
        }
        fn route(r: &u64) -> Route {
            Route::To(*r)
        }
        fn worker(&self) -> Watcher {
            self.0.worker()
        }
    }
    let told = Seen::default();
    let plugin = Telling(
        Toy::<true> {
            touched: false,
            seen: Seen::default(),
        },
        Arc::clone(&told),
    );
    let mut dapp = Counter::new(0);
    let mut host = Host::start(
        vec![Box::new(Slot::<Counter, _>::new(plugin, options(1)))],
        &HostOptions {
            batch: 1,
            effects: None,
            block: 0,
            lossless: false,
            partition: "1/3".parse().unwrap(),
        },
        &mut dapp,
    )
    .unwrap();
    tx(&mut dapp, &mut host, 1, 0);
    host.finish();
    assert_eq!(seen(&told), ["partition 1/3", "full", "note"]);
}

/// A block of `block`'s transactions where the one at `index` is the one the reducer fails on.
fn failing_at(mut block: Block, index: usize) -> Block {
    block.txs[index].tx_hash = FAILS;
    block
}

/// A block the reducer fails on ends the replay's step with the reducer's error, naming the block and the first
/// failed transaction, once the whole block has been applied: no flush and no time move follow it, so no plugin is
/// told anything of a state the reducer knows is inexact (a seal that settles nothing writes no frame, so the log
/// cannot show that one is missing).
#[test]
fn replay_block_ends_with_the_reducers_error_before_the_flush_and_the_time() {
    let (mut host, mut dapp, log) = started::<true>(100);
    replay_block(&mut dapp, &mut host, &block(1, 2)).unwrap();
    // The second transaction of block 2 fails.
    let error = replay_block(&mut dapp, &mut host, &failing_at(block(2, 3), 1)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the reducer failed at block 2, transaction 1: the toy's refusal"
    );
    assert_eq!(*dapp.state(), 5, "the rest of the block is applied");
    host.finish();
    // The start's set and block 1's flush and time; of block 2 the worker was told nothing, not even a commit.
    assert_eq!(
        seen(&log),
        [
            "reset",
            "record 0",
            "commit 0.0",
            "record 2",
            "commit 1.1",
            "time",
            "commit 1.0"
        ]
    );
}

/// A replay stops at that block: the blocks after it are never taken from its source.
#[test]
fn a_replay_stops_at_a_block_the_reducer_fails_on() {
    let plugins = Plugins::<Counter> {
        hosted: vec![Box::new(Slot::<Counter, _>::new(
            Toy::<true> {
                touched: false,
                seen: Seen::default(),
            },
            options(1),
        ))],
        options: HostOptions {
            batch: 100,
            effects: None,
            block: 0,
            lossless: true,
            partition: Partition::default(),
        },
    };
    let taken = std::cell::Cell::new(0);
    let blocks = (1..=3).map(|number| {
        taken.set(number);
        Ok(if number == 2 {
            failing_at(block(number, 2), 0)
        } else {
            block(number, 2)
        })
    });
    let out = tempfile::tempdir().unwrap();
    let error = run_from(0, 0, blocks, plugins, out.path()).err().unwrap();
    assert_eq!(
        error.to_string(),
        "the reducer failed at block 2, transaction 0: the toy's refusal"
    );
    assert_eq!(taken.get(), 2, "block 3 was never taken");
}
