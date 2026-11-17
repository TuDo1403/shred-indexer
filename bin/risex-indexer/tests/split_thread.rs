//! The pending side on a thread of its own: the run ends where a joined one does, the operator's signals
//! reach the thread, a failure there is the run's, and the sealed fetch stays off it. In real time on a
//! runtime of two workers: the thread has a clock of its own, which a paused test clock does not reach.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use alloy::primitives::{Address, B256};
use common::{
    ALICE, PanicsPast, START, VecSource, blocks, deposit, log_config, options, run_from_logged,
    shreds, with_snapshot_block,
};
use risex_indexer::{
    ahead::Ahead,
    monitor::MonitorOptions,
    run::{BookConfigs, OnError, RunOptions, RunReport, run},
    start::choose_start,
};
use risex_log::LogHandle;
use risex_source::{
    Block, BlockSource, SourceError, TxLogs,
    shred::{Shred, StreamItem},
};
use risex_state::state::State;
use tokio::sync::{Notify, mpsc};

const POLL: Duration = Duration::from_millis(5);

/// Long enough for any of these runs; a run that takes it hangs.
const HANG: Duration = Duration::from_secs(10);

/// No block here opens a market: the order book is never asked.
struct NoBook;

impl BookConfigs for NoBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no order book here"))
    }
}

/// Serves `blocks` at once and `NotYetAvailable` past them. Records the name of the thread of every call,
/// and notifies `past` when asked for a block past them: by then the run has taken every block before it.
#[derive(Clone)]
struct Recorded {
    blocks: Vec<Block>,
    names: Arc<Mutex<Vec<Option<String>>>>,
    past: Arc<Notify>,
}

impl Recorded {
    fn new(blocks: &[Block]) -> Self {
        Self {
            blocks: with_snapshot_block(blocks.to_vec()),
            names: Arc::default(),
            past: Arc::default(),
        }
    }
}

impl BlockSource for Recorded {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        let name = std::thread::current().name().map(str::to_owned);
        self.names.lock().unwrap().push(name);
        let block = self.blocks.iter().find(|b| b.number == number).cloned();
        if block.is_none() {
            self.past.notify_one();
        }
        block.ok_or(SourceError::NotYetAvailable(number))
    }
}

fn options_with(pending_thread: bool) -> RunOptions {
    RunOptions {
        on_error: OnError::Continue,
        poll: POLL,
        pending_thread,
        ..options()
    }
}

/// A run of `source`'s blocks from the snapshot before them, `shreds` delivered up front, stopped once
/// `past` says the source was asked for a block past its own.
async fn run_with(
    dir: &Path,
    source: impl BlockSource + Send + 'static,
    past: Arc<Notify>,
    shreds: Vec<Shred>,
    options: &RunOptions,
    log: Option<LogHandle>,
) -> RunReport {
    let stop = async move { past.notified().await };
    let run = run_from_logged(dir, source, shreds, options, &NoBook, stop, pending(), log);
    tokio::time::timeout(HANG, run).await.unwrap().unwrap()
}

/// [`run_with`] over a [`Recorded`] source.
async fn run_over(
    dir: &Path,
    source: Recorded,
    shreds: Vec<Shred>,
    pending_thread: bool,
) -> RunReport {
    let past = Arc::clone(&source.past);
    run_with(
        dir,
        source,
        past,
        shreds,
        &options_with(pending_thread),
        None,
    )
    .await
}

/// The sealed state the run wrote.
fn written(dir: &Path) -> State {
    risex_store::read(&dir.join("out.snap")).unwrap().1
}

/// The same blocks and shreds as `the_split_ends_where_the_follower_does` (tests/split.rs), both ways: a
/// rollback, a block completed from its receipts and a reducer error under `OnError::Continue`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_threaded_run_ends_where_a_joined_one_does() {
    let mut blocks = blocks(4);
    blocks[2].txs.push(TxLogs {
        tx_index: 1,
        ..deposit(0x33, ALICE)
    });
    blocks[3].txs = vec![deposit(0x34, Address::repeat_byte(0xbb))];
    let mut sent = blocks.clone();
    sent[1].txs = vec![deposit(0x22, ALICE)];
    let mut shreds = shreds(&sent[..3]);
    shreds.pop();
    let (threaded_dir, joined_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let threaded = run_over(
        threaded_dir.path(),
        Recorded::new(&blocks),
        shreds.clone(),
        true,
    )
    .await;
    let joined = run_over(joined_dir.path(), Recorded::new(&blocks), shreds, false).await;
    let (threaded_state, joined_state) = (written(threaded_dir.path()), written(joined_dir.path()));
    assert_eq!(threaded_state, joined_state);
    assert_eq!(threaded.stats, joined.stats);
    assert_eq!(
        (threaded.reducer_errors, threaded.pending_errors),
        (joined.reducer_errors, joined.pending_errors)
    );
    assert!(threaded.states_equal);
}

/// Review Focus 4: `stop` resolves after 200 ms; `hurry` is a future dropped without resolving. Pending
/// holds four blocks at the stop and the source serves one every 100 ms, so the drain is still waiting for
/// blocks when the stop comes: a hurry read from nothing would cut it short.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_reaches_the_pending_thread_and_a_dropped_hurry_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(4);
    let source = VecSource {
        blocks: with_snapshot_block(blocks.clone()),
        latency: Duration::from_millis(100),
    };
    let stop = tokio::time::sleep(Duration::from_millis(200));
    let options = options_with(true);
    let run = run_from_logged(
        dir.path(),
        source,
        shreds(&blocks),
        &options,
        &NoBook,
        stop,
        pending(),
        None,
    );
    let report = tokio::time::timeout(HANG, run).await.unwrap().unwrap();
    assert_eq!(report.unsealed, None);
    assert!(report.states_equal);
}

/// Review Focus 3: the source panics at block n. The panic is in the fetch task on the run's runtime, and
/// the error crosses back from the pending thread as the run's. The thread's own panic is covered by the
/// unit test `a_panic_on_the_thread_is_an_error`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_in_the_sealed_source_ends_a_threaded_run() {
    let dir = tempfile::tempdir().unwrap();
    let options = options_with(true);
    let run = run_from_logged(
        dir.path(),
        PanicsPast(with_snapshot_block(blocks(3))),
        Vec::new(),
        &options,
        &NoBook,
        pending(),
        pending(),
        None,
    );
    let error = tokio::time::timeout(HANG, run).await.unwrap().unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("the sealed fetch task failed"), "{error}");
}

/// Review Focus 6: the source records `std::thread::current().name()` in every `block()` call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetches_do_not_run_on_the_pending_thread() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(4);
    let source = Recorded::new(&blocks);
    let names = Arc::clone(&source.names);
    // Behind `Ahead`, whose fetches are tasks of their own: the production path.
    let past = Arc::clone(&source.past);
    let source = Ahead::new(source, 2);
    let options = options_with(true);
    let report = run_with(dir.path(), source, past, shreds(&blocks), &options, None).await;
    assert_eq!(report.end_block, START + 3);
    assert!(
        !names
            .lock()
            .unwrap()
            .iter()
            .any(|n| n.as_deref() == Some("pending"))
    );
}

/// The monitor and the log writer run on the pending thread and beside it, over the same blocks as the
/// first test: this checks the wiring of the log and the monitor on the thread, and that the log has
/// every block.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_threaded_run_keeps_its_log_and_monitor() {
    let blocks = blocks(4);
    let (threaded_dir, joined_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let source = Recorded::new(&blocks);
    let past = Arc::clone(&source.past);
    let log = risex_log::spawn(log_config(threaded_dir.path())).unwrap();
    let options = RunOptions {
        monitor: Some(MonitorOptions {
            shards: 1,
            wake: true,
            queue: 64,
            shard_queue: 1_024,
            batch: 1,
            out: Some(threaded_dir.path().join("changes.jsonl")),
            hold: None,
            shard_hold: None,
        }),
        ..options_with(true)
    };
    let threaded = run_with(
        threaded_dir.path(),
        source,
        past,
        shreds(&blocks),
        &options,
        Some(log),
    )
    .await;
    let joined = run_over(
        joined_dir.path(),
        Recorded::new(&blocks),
        shreds(&blocks),
        false,
    )
    .await;
    assert_eq!(written(threaded_dir.path()), written(joined_dir.path()));
    assert_eq!(threaded.blocks, joined.blocks);
    let log = threaded.log.unwrap();
    assert_eq!(
        (log.written, log.dropped, log.failed),
        (threaded.blocks, 0, false)
    );
    assert!(threaded.monitor.is_some());
}

fn thread_name() -> Option<String> {
    std::thread::current().name().map(str::to_owned)
}

/// The closure records the thread it is called on, and its closing future the thread it is awaited on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stream_is_started_and_closed_on_the_pending_thread() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = common::own_snapshot(dir.path());
    risex_store::write(
        &snapshot,
        4153,
        START - 1,
        common::SNAPSHOT_HASH,
        999,
        &common::state(),
    )
    .unwrap();
    let start = choose_start(Some(&snapshot), None).unwrap();
    let blocks = blocks(4);
    let source = Recorded::new(&blocks);
    let past = Arc::clone(&source.past);
    let (tx, rx) = mpsc::channel(256);
    for shred in shreds(&blocks) {
        let recv = Instant::now();
        let item = StreamItem::Shred {
            shred,
            recv,
            parsed: recv,
        };
        tx.send(item).await.unwrap();
    }
    drop(tx);
    let (started_on, closed_on) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
    let (started, closed) = (Arc::clone(&started_on), Arc::clone(&closed_on));
    let shreds = move || {
        *started.lock().unwrap() = thread_name();
        (rx, async move {
            *closed.lock().unwrap() = thread_name();
        })
    };
    let options = options_with(true);
    let paths = common::paths(dir.path());
    let run = run(
        &paths,
        &options,
        start,
        shreds,
        source,
        &NoBook,
        async move { past.notified().await },
        pending(),
        None,
    );
    tokio::time::timeout(HANG, run).await.unwrap().unwrap();
    assert_eq!(started_on.lock().unwrap().as_deref(), Some("pending"));
    assert_eq!(closed_on.lock().unwrap().as_deref(), Some("pending"));
}

/// Pending holds blocks 101 to 103 when `stop` comes at 150 ms, and the source never serves them: the drain
/// waits, until `hurry` at 300 ms cuts it short. The signal crosses to the thread, the state written is of
/// the last sealed block.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hurry_reaches_the_pending_thread_and_ends_the_drain() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = blocks(4);
    let source = VecSource {
        blocks: with_snapshot_block(blocks[..1].to_vec()),
        latency: POLL,
    };
    let options = options_with(true);
    let run = run_from_logged(
        dir.path(),
        source,
        shreds(&blocks),
        &options,
        &NoBook,
        tokio::time::sleep(Duration::from_millis(150)),
        tokio::time::sleep(Duration::from_millis(300)),
        None,
    );
    let report = tokio::time::timeout(HANG, run).await.unwrap().unwrap();
    assert_eq!(report.unsealed, Some((START + 1, START + 3)));
    assert!(dir.path().join("out.snap").exists());
}

/// `OnError::Stop`, the binary's default, with the pending side on its thread: a reducer error in the third
/// block ends the run there, with no snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_cause_ends_a_threaded_run_at_its_block() {
    let dir = tempfile::tempdir().unwrap();
    let mut blocks = blocks(5);
    // An account nobody registered: the reducer cannot apply the deposit.
    blocks[2].txs = vec![deposit(0x33, Address::repeat_byte(0xbb))];
    let options = RunOptions {
        on_error: OnError::Stop,
        ..options_with(true)
    };
    let run = run_from_logged(
        dir.path(),
        Recorded::new(&blocks),
        shreds(&blocks),
        &options,
        &NoBook,
        pending(),
        pending(),
        None,
    );
    let report = tokio::time::timeout(HANG, run).await.unwrap().unwrap();
    assert_eq!(report.stopped_on.unwrap().block, START + 2);
    assert_eq!((report.end_block, report.blocks), (START + 2, 3));
    assert!(!dir.path().join("out.snap").exists());
}

/// The stop cause is in the last block the source has and no shred follows it: the pending side gets no
/// further item, and the run must still end. (It waited for ever before the sealed side's end was a stop.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_cause_in_the_last_block_ends_a_threaded_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut blocks = blocks(3);
    blocks[2].txs = vec![deposit(0x33, Address::repeat_byte(0xbb))];
    let options = RunOptions {
        on_error: OnError::Stop,
        ..options_with(true)
    };
    let run = run_from_logged(
        dir.path(),
        Recorded::new(&blocks),
        shreds(&blocks),
        &options,
        &NoBook,
        pending(),
        pending(),
        None,
    );
    let report = tokio::time::timeout(HANG, run).await.unwrap().unwrap();
    assert_eq!(report.stopped_on.unwrap().block, START + 2);
    assert_eq!((report.end_block, report.blocks), (START + 2, 3));
    assert!(!dir.path().join("out.snap").exists());
}
