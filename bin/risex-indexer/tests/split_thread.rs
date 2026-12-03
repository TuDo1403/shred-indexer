//! The pending side on a thread of its own: the run ends where a joined one does, the operator's signals
//! reach the thread, a failure there is the run's, and the sealed fetch stays off it. In real time on a
//! runtime of two workers: the thread has a clock of its own, which a paused test clock does not reach.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use common::{
    ALICE, CM, PanicsPast, RunReport, START, SlowBook, TOKEN, VecSource, blocks,
    blocks_opening_a_market, deposit, glue, log_config, options, risk, run_from_logged, shreds,
    with_snapshot_block, written,
};
use rise_engine::{
    ahead::Ahead,
    run::{OnError, RunOptions},
};
use rise_log::LogHandle;
use rise_source::{Block, BlockSource, SourceError, TxLogs, shred::Shred};
use risex_abi::RisexEvents::WithdrawnCollateral;
use risex_indexer::glue::NodeReads;
use risex_indexer::monitor::MonitorOptions;
use tokio::sync::Notify;

const POLL: Duration = Duration::from_millis(5);

/// Long enough for any of these runs; a run that takes it hangs.
const HANG: Duration = Duration::from_secs(10);

/// No block here opens a market: the order book is never asked.
struct NoBook;

impl NodeReads for NoBook {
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

const fn options_with(pending_thread: bool) -> RunOptions {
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
    monitor: Option<MonitorOptions>,
    log: Option<LogHandle>,
) -> RunReport {
    let stop = async move { past.notified().await };
    let glue = glue(NoBook).with_monitor(monitor);
    let run = run_from_logged(dir, source, shreds, options, glue, stop, pending(), log);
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
        None,
    )
    .await
}

/// The same blocks and shreds as `the_split_ends_where_the_follower_does` (tests/split.rs), both ways: a
/// rollback and a block completed from its receipts, under `OnError::Continue`.
#[test]
fn a_threaded_run_ends_where_a_joined_one_does() {
    common::threaded_test(|| async {
        let mut blocks = blocks(4);
        blocks[2].txs.push(TxLogs {
            tx_index: 1,
            ..deposit(0x33, ALICE)
        });
        blocks[3].txs = vec![deposit(0x34, ALICE)];
        let mut sent = blocks.clone();
        sent[1].txs = vec![deposit(0x22, ALICE)];
        let mut shreds = shreds(&sent[..3]);
        shreds.pop();
        let (threaded_dir, joined_dir) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let threaded = run_over(
            threaded_dir.path(),
            Recorded::new(&blocks),
            shreds.clone(),
            true,
        )
        .await;
        let joined = run_over(joined_dir.path(), Recorded::new(&blocks), shreds, false).await;
        let (threaded_state, joined_state) =
            (written(threaded_dir.path()), written(joined_dir.path()));
        assert_eq!(threaded_state, joined_state);
        assert_eq!(threaded.stats, joined.stats);
        assert_eq!(
            (threaded.reducer_errors, threaded.pending_errors),
            (joined.reducer_errors, joined.pending_errors)
        );
        assert!(threaded.states_equal);
    });
}

/// `stop` resolves after 200 ms; `hurry` is a future dropped without resolving. Pending
/// holds four blocks at the stop and the source serves one every 100 ms, so the drain is still waiting for
/// blocks when the stop comes: a hurry read from nothing would cut it short.
#[test]
fn a_stop_reaches_the_pending_thread_and_a_dropped_hurry_does_not() {
    common::threaded_test(|| async {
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
            glue(NoBook),
            stop,
            pending(),
            None,
        );
        let report = tokio::time::timeout(HANG, run).await.unwrap().unwrap();
        assert_eq!(report.unsealed, None);
        assert!(report.states_equal);
    });
}

/// The source panics at block n. The panic is in the fetch task on the run's runtime, and
/// the error crosses back from the pending thread as the run's. The thread's own panic is covered by the
/// unit test `a_panic_on_the_thread_is_an_error`.
#[test]
fn a_panic_in_the_sealed_source_ends_a_threaded_run() {
    common::threaded_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = options_with(true);
        let run = run_from_logged(
            dir.path(),
            PanicsPast(with_snapshot_block(blocks(3))),
            Vec::new(),
            &options,
            glue(NoBook),
            pending(),
            pending(),
            None,
        );
        let error = tokio::time::timeout(HANG, run).await.unwrap().unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("the sealed fetch task failed"), "{error}");
    });
}

/// An order book that panics: the sealed side's grid check of a new market breaks.
struct PanicBook;

impl NodeReads for PanicBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        panic!("the order book client broke")
    }
}

/// The sealed side panics in the grid check of block START + 1, with the pending side on its thread and nothing
/// to stop the run but the panic: the thread still ends, the event log writer is finished with the blocks the
/// sealed side had handed it, the run's error is the sealed side's, and no snapshot is written.
#[test]
fn a_panic_on_the_sealed_side_ends_a_threaded_run_and_finishes_the_log() {
    common::threaded_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_opening_a_market();
        let log = rise_log::spawn(log_config(dir.path())).unwrap();
        let source = VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: POLL,
        };
        let options = options_with(true);
        let run = run_from_logged(
            dir.path(),
            source,
            shreds(&blocks),
            &options,
            glue(PanicBook),
            pending(),
            pending(),
            Some(log),
        );
        let error = tokio::time::timeout(HANG, run).await.unwrap().unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("sealed side"), "{error}");
        let reader = rise_log::Reader::open(&dir.path().join("log")).unwrap();
        assert_eq!(reader.coverage(), [(START, START + 1)]);
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// The source records `std::thread::current().name()` in every `block()` call.
#[test]
fn fetches_do_not_run_on_the_pending_thread() {
    common::threaded_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(4);
        let source = Recorded::new(&blocks);
        let names = Arc::clone(&source.names);
        // Behind `Ahead`, whose fetches are tasks of their own: the production path.
        let past = Arc::clone(&source.past);
        let source = Ahead::new(source, 2);
        let options = options_with(true);
        let report = run_with(
            dir.path(),
            source,
            past,
            shreds(&blocks),
            &options,
            None,
            None,
        )
        .await;
        assert_eq!(report.end_block, START + 3);
        assert!(
            !names
                .lock()
                .unwrap()
                .iter()
                .any(|n| n.as_deref() == Some("pending"))
        );
    });
}

/// The monitor and the log writer run on the pending thread and beside it, over the same blocks as the
/// first test: this checks the wiring of the log and the monitor on the thread, and that the log has
/// every block.
#[test]
fn a_threaded_run_keeps_its_log_and_monitor() {
    common::threaded_test(|| async {
        let blocks = blocks(4);
        let (threaded_dir, joined_dir) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let source = Recorded::new(&blocks);
        let past = Arc::clone(&source.past);
        let log = rise_log::spawn(log_config(threaded_dir.path())).unwrap();
        let monitor = MonitorOptions {
            shards: 1,
            wake: true,
            queue: 64,
            shard_queue: 1_024,
            batch: 1,
            out: Some(threaded_dir.path().join("changes.jsonl")),
            hold: None,
            shard_hold: None,
            feed: None,
        };
        let threaded = run_with(
            threaded_dir.path(),
            source,
            past,
            shreds(&blocks),
            &options_with(true),
            Some(monitor),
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
        assert!(threaded.host.is_some());
    });
}

/// Pending holds blocks 101 to 103 when `stop` comes, and the source never serves them: the drain waits, until
/// `hurry` cuts it short. The signal crosses to the thread, the state written is of the last sealed block. Both
/// signals are timed from the moment the sealed side first asked for a block the source does not have, when the run is
/// going, and not from the call: a start slowed by load must not put them before the pending side has the shreds.
#[test]
fn a_hurry_reaches_the_pending_thread_and_ends_the_drain() {
    common::threaded_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(4);
        let source = Recorded::new(&blocks[..1]);
        let (past, also) = (Arc::clone(&source.past), Arc::clone(&source.past));
        let options = options_with(true);
        let run = run_from_logged(
            dir.path(),
            source,
            shreds(&blocks),
            &options,
            glue(NoBook),
            async move {
                past.notified().await;
                tokio::time::sleep(Duration::from_millis(150)).await;
            },
            async move {
                also.notified().await;
                tokio::time::sleep(Duration::from_millis(300)).await;
            },
            None,
        );
        let report = tokio::time::timeout(HANG, run).await.unwrap().unwrap();
        assert_eq!(report.unsealed, Some((START + 1, START + 3)));
        assert!(dir.path().join("out.snap").exists());
    });
}

/// `OnError::Stop`, the binary's default, with the pending side on its thread: a reducer error in the third
/// block ends the run there, with no snapshot.
#[test]
fn a_stop_cause_ends_a_threaded_run_at_its_block() {
    common::threaded_test(|| async {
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
            glue(NoBook),
            pending(),
            pending(),
            None,
        );
        let report = tokio::time::timeout(HANG, run).await.unwrap().unwrap();
        assert_eq!(report.stopped_on.unwrap().block, START + 2);
        assert_eq!((report.end_block, report.blocks), (START + 2, 3));
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// The stop cause is in the last block the source has and no shred follows it: the pending side gets no
/// further item, and the run must still end. (It waited for ever before the sealed side's end was a stop.)
#[test]
fn a_stop_cause_in_the_last_block_ends_a_threaded_run() {
    common::threaded_test(|| async {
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
            glue(NoBook),
            pending(),
            pending(),
            None,
        );
        let report = tokio::time::timeout(HANG, run).await.unwrap().unwrap();
        assert_eq!(report.stopped_on.unwrap().block, START + 2);
        assert_eq!((report.end_block, report.blocks), (START + 2, 3));
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// A run of `blocks` with `shreds`, the node `node`, joined or on the pending thread, stopped once the
/// source was asked for a block past its own.
async fn run_node(
    dir: &Path,
    blocks: &[Block],
    shreds: Vec<Shred>,
    options: &RunOptions,
    node: SlowBook,
    monitor: Option<MonitorOptions>,
) -> RunReport {
    let source = Recorded::new(blocks);
    let past = Arc::clone(&source.past);
    let stop = async move { past.notified().await };
    let glue = glue(node).with_monitor(monitor);
    let run = run_from_logged(dir, source, shreds, options, glue, stop, pending(), None);
    tokio::time::timeout(HANG, run).await.unwrap().unwrap()
}

/// The sealed side is busy with a new market's grid check (300 ms) while the block after it waits in the
/// queue, when the shreds of the block after that disagree with its receipts: the copy pending is reset to is
/// of the state after the queued block, and the run ends where the joined one does.
#[test]
fn a_rollback_while_the_sealed_side_lags_ends_where_a_joined_run_does() {
    common::threaded_test(|| async {
        let mut blocks = blocks_opening_a_market();
        blocks.extend(self::blocks(4).split_off(2));
        let mut sent = blocks.clone();
        sent[3].txs = vec![deposit(0x22, ALICE)];
        let node = SlowBook(Duration::from_millis(300));
        let (threaded_dir, joined_dir) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let options = |thread| RunOptions {
            on_error: OnError::Stop,
            ..options_with(thread)
        };
        let threaded = run_node(
            threaded_dir.path(),
            &blocks,
            shreds(&sent),
            &options(true),
            node,
            None,
        )
        .await;
        let joined = run_node(
            joined_dir.path(),
            &blocks,
            shreds(&sent),
            &options(false),
            node,
            None,
        )
        .await;
        assert_eq!((threaded.stats.rollbacks, joined.stats.rollbacks), (1, 1));
        assert_eq!(threaded.stopped_on.is_none(), joined.stopped_on.is_none());
        assert!(threaded.states_equal);
        assert_eq!(written(threaded_dir.path()), written(joined_dir.path()));
    });
}

/// A queue of one and a grid check of 300 ms at the first of twenty blocks: the pending side blocks on the
/// full queue, no block is lost or reordered, and the run ends where the joined one does.
#[test]
fn a_full_queue_makes_a_threaded_pending_side_wait_and_loses_nothing() {
    common::threaded_test(|| async {
        let mut blocks = blocks(20);
        blocks[0].txs = blocks_opening_a_market().remove(1).txs;
        let node = SlowBook(Duration::from_millis(300));
        let (threaded_dir, joined_dir) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let options = |thread| RunOptions {
            sealed_queue: 1,
            ..options_with(thread)
        };
        let threaded = run_node(
            threaded_dir.path(),
            &blocks,
            shreds(&blocks),
            &options(true),
            node,
            None,
        )
        .await;
        let joined = run_node(
            joined_dir.path(),
            &blocks,
            shreds(&blocks),
            &options(false),
            node,
            None,
        )
        .await;
        assert_eq!((threaded.blocks, threaded.end_block), (20, START + 19));
        assert!(
            threaded.sealed_backlog_max >= 1,
            "{}",
            threaded.sealed_backlog_max
        );
        assert!(threaded.states_equal);
        assert_eq!(written(threaded_dir.path()), written(joined_dir.path()));
        assert_eq!(threaded.stats, joined.stats);
    });
}

/// Alice overdraws her 5 tokens in block START + 1 (a closeout) and deposits again in START + 2 (healthy).
fn overdraft_blocks() -> Vec<Block> {
    let mut blocks = blocks(3);
    let event = WithdrawnCollateral {
        sender: ALICE,
        to: ALICE,
        token: TOKEN,
        amount: U256::from(6_000_000),
    };
    blocks[1].txs = vec![TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(0x22),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log {
            address: CM,
            data: event.encode_log_data(),
        }],
    }];
    blocks
}

/// What the consumer was told, one line per message part.
fn consumer_lines(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("changes.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The monitor on the pending thread tells its consumer what it tells it beside the sealed side: the same
/// changes, with their blocks, and the same units at the end, with a batch of one and with a batch of 32.
#[test]
fn the_monitor_tells_a_threaded_run_s_consumer_what_a_joined_run_s() {
    common::threaded_test(|| async {
        let blocks = overdraft_blocks();
        for batch in [1, 32] {
            let (threaded_dir, joined_dir) =
                (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let monitor = |dir: &Path| {
                Some(MonitorOptions {
                    shards: 1,
                    wake: true,
                    queue: 64,
                    shard_queue: 1_024,
                    batch,
                    out: Some(dir.join("changes.jsonl")),
                    hold: None,
                    shard_hold: None,
                    feed: None,
                })
            };
            let node = SlowBook(Duration::ZERO);
            let threaded = run_node(
                threaded_dir.path(),
                &blocks,
                shreds(&blocks),
                &options_with(true),
                node,
                monitor(threaded_dir.path()),
            )
            .await;
            let joined = run_node(
                joined_dir.path(),
                &blocks,
                shreds(&blocks),
                &options_with(false),
                node,
                monitor(joined_dir.path()),
            )
            .await;
            let (threaded_lines, joined_lines) = (
                consumer_lines(threaded_dir.path()),
                consumer_lines(joined_dir.path()),
            );
            assert_eq!(threaded_lines, joined_lines, "batch {batch}");
            let verdicts: Vec<_> = threaded_lines
                .iter()
                .filter_map(|line| {
                    Some((line.get("block")?.as_u64()?, line.get("verdict")?.as_str()?))
                })
                .collect();
            assert_eq!(
                verdicts,
                [(START + 1, "Closeout"), (START + 2, "Healthy")],
                "batch {batch}"
            );
            let (threaded, joined) = (threaded.host.unwrap(), joined.host.unwrap());
            assert_eq!(risk(&threaded).units_now, risk(&joined).units_now);
            assert_eq!(threaded.consumed.rows, 2);
            assert_eq!(threaded.consumed.rows, joined.consumed.rows);
        }
    });
}
