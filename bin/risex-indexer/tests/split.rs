//! The run as two halves joined by a bounded channel: the pending side applies shreds, the sealed side
//! applies, checks and saves sealed blocks. Each test compares the run with the reference
//! `Follower<Risex>` over the same orderer output.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{future::pending, path::Path, time::Duration};

use alloy::primitives::{Address, B256};
use common::{
    ALICE, POLL, PanicsPast, RunReport, SNAPSHOT_HASH, START, SlowBook, VecSource, blocks,
    blocks_opening_a_market, deposit, glue, log_config, options, own_snapshot, paths,
    run_from_logged, run_started, shreds, start_from, state, with_snapshot_block, written,
};
use rise_engine::run::{OnError, RunOptions, RunPaths};
use rise_order::{Follower, Orderer};
use rise_source::{Block, TxLogs, shred::Shred};
use risex_dapp::Risex;
use risex_indexer::glue::NodeReads;

/// How long the order book takes to answer: under the third of the ten seconds one attempt of a grid
/// check is given, so the first attempt confirms the grid.
const GRID_CHECK: Duration = Duration::from_secs(3);

/// The reference: `shreds`, then `blocks` in order, through an orderer, as a run takes them when every
/// shred is delivered up front and each block is served after a poll; its output applied by a follower.
fn reference(blocks: &[Block], shreds: &[Shred]) -> Follower<Risex> {
    let mut orderer = Orderer::new(START);
    let mut ordered = Vec::new();
    for shred in shreds {
        orderer.on_shred(shred.clone(), None, &mut ordered);
    }
    for block in blocks {
        orderer.on_sealed(block.clone(), &mut ordered).unwrap();
    }
    let mut reference = Follower::new(Risex::new(state()));
    for item in &ordered {
        reference.on(item);
    }
    reference
}

/// A run over `blocks` from the snapshot before them, each block served after [`POLL`], `shreds` delivered
/// up front, stopped after twenty seconds.
async fn run_over(
    dir: &Path,
    blocks: &[Block],
    shreds: Vec<Shred>,
    options: &RunOptions,
    node: SlowBook,
    log: Option<rise_log::LogHandle>,
) -> RunReport {
    let source = VecSource {
        blocks: with_snapshot_block(blocks.to_vec()),
        latency: POLL,
    };
    let stop = tokio::time::sleep(Duration::from_secs(20));
    run_from_logged(
        dir,
        source,
        shreds,
        options,
        glue(node),
        stop,
        pending(),
        log,
    )
    .await
    .unwrap()
}

/// The sealed state the split writes is the reference follower's, rollback and completed block included.
#[test]
fn the_split_ends_where_the_follower_does() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(4);
        // START + 2 has two transactions, and only the first one's shred comes: its receipts complete it.
        blocks[2].txs.push(TxLogs {
            tx_index: 1,
            ..deposit(0x33, ALICE)
        });
        // START + 3 has no shreds and a deposit. (Not one that fails: a run that goes on past a reducer error
        // writes no snapshot, and the state it ended with is what this test reads.)
        blocks[3].txs = vec![deposit(0x34, ALICE)];
        let mut sent = blocks.clone();
        // The shred of START + 1 carries another transaction than its receipts: a rollback.
        sent[1].txs = vec![deposit(0x22, ALICE)];
        let mut shreds = shreds(&sent[..3]);
        shreds.pop();
        let options = RunOptions {
            on_error: OnError::Continue,
            ..options()
        };
        let node = SlowBook(Duration::ZERO);
        let report = run_over(dir.path(), &blocks, shreds.clone(), &options, node, None).await;
        let reference = reference(&blocks, &shreds);
        assert_eq!(written(dir.path()), reference.sealed().state);
        assert!(report.states_equal);
        assert_eq!(report.reducer_errors, reference.sealed().errors);
        assert_eq!(report.reducer_errors, 0);
        assert_eq!(report.stats.rollbacks, 1);
        assert_eq!(report.stats.completed_blocks, 1);
    });
}

/// The sealed side is busy with block n (a new market whose grid check takes 3 s) while
/// block n + 1 waits in the queue, when the shreds of block n + 2 disagree with its receipts. The copy
/// pending is reset to is of the state after block n + 1: not before n, and not taken ahead of n + 1.
#[test]
fn a_rollback_waits_for_the_sealed_side() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks_opening_a_market();
        blocks.extend(self::blocks(4).split_off(2));
        let mut sent = blocks.clone();
        sent[3].txs = vec![deposit(0x22, ALICE)];
        let shreds = shreds(&sent);
        let node = SlowBook(GRID_CHECK);
        let report = run_over(dir.path(), &blocks, shreds.clone(), &options(), node, None).await;
        let reference = reference(&blocks, &shreds);
        assert_eq!(report.stats.rollbacks, 1);
        assert_eq!(report.stopped_on, None);
        assert!(report.states_equal);
        assert_eq!(written(dir.path()), reference.sealed().state);
    });
}

/// Block n has a reducer error, found by the sealed side after its grid check of the block
/// before; blocks n + 1 (another error) and n + 2 are served at once, and sent to the sealed side while it
/// checks the grid. Neither is applied nor logged.
#[test]
fn nothing_after_a_stop_cause_is_applied_or_logged() {
    common::paused_test(|| async {
        const N: u64 = START + 2;
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks_opening_a_market();
        let mut after = self::blocks(5).split_off(2);
        after[0].txs = vec![deposit(0x22, Address::repeat_byte(0xbb))];
        after[1].txs = vec![deposit(0x23, Address::repeat_byte(0xbb))];
        blocks.extend(after);
        let log = rise_log::spawn(log_config(dir.path())).unwrap();
        let node = SlowBook(GRID_CHECK);
        let shreds = shreds(&blocks);
        let report = run_over(dir.path(), &blocks, shreds, &options(), node, Some(log)).await;
        assert_eq!(report.stopped_on.as_ref().map(|s| s.block), Some(N));
        assert_eq!(report.end_block, N);
        assert_eq!(report.blocks, 3);
        // The error of N + 1 was not applied.
        assert_eq!(report.reducer_errors, 1);
        assert!(!dir.path().join("out.snap").exists());
        assert_eq!(report.log.as_ref().map(|l| l.written), Some(3));
        let reader = rise_log::Reader::open(&dir.path().join("log")).unwrap();
        assert_eq!(reader.coverage(), [(START, N)]);
    });
}

/// A queue of one, a grid check of 3 s at the first block, 20 blocks. The pending side
/// waits for room, and no block is lost or reordered.
#[test]
fn a_full_queue_makes_the_pending_side_wait() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(20);
        blocks[0].txs = blocks_opening_a_market().remove(1).txs;
        let shreds = shreds(&blocks);
        let options = RunOptions {
            sealed_queue: 1,
            ..options()
        };
        let node = SlowBook(GRID_CHECK);
        let report = run_over(dir.path(), &blocks, shreds.clone(), &options, node, None).await;
        let reference = reference(&blocks, &shreds);
        assert_eq!(report.blocks, 20);
        assert_eq!(report.end_block, START + 19);
        assert!(
            report.sealed_backlog_max >= 1,
            "{}",
            report.sealed_backlog_max
        );
        assert!(report.states_equal);
        assert_eq!(written(dir.path()), reference.sealed().state);
    });
}

/// The source panics at block n. The run's error is the pending side's, and the event log
/// writer was finished with every block before n.
#[test]
fn a_failure_of_the_pending_side_is_the_run_s_error() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let log = rise_log::spawn(log_config(dir.path())).unwrap();
        let result = run_from_logged(
            dir.path(),
            PanicsPast(with_snapshot_block(blocks(3))),
            Vec::new(),
            &options(),
            glue(SlowBook(Duration::ZERO)),
            pending(),
            pending(),
            Some(log),
        )
        .await;
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("the sealed fetch task failed"), "{error}");
        let reader = rise_log::Reader::open(&dir.path().join("log")).unwrap();
        assert_eq!(reader.coverage(), [(START, START + 2)]);
    });
}

/// A queue that holds nothing would never take a block: the run refuses it before it starts.
#[test]
fn a_sealed_queue_of_nothing_is_refused() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            sealed_queue: 0,
            ..options()
        };
        let result = run_from_logged(
            dir.path(),
            VecSource {
                blocks: with_snapshot_block(blocks(1)),
                latency: POLL,
            },
            Vec::new(),
            &options,
            glue(SlowBook(Duration::ZERO)),
            pending(),
            pending(),
            None,
        )
        .await;
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("the sealed queue must hold a block"),
            "{error}"
        );
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// A snapshot is of the sealed state at the block in its header, whatever the sealed side does meanwhile: each
/// history snapshot and the final one equal the reference follower's sealed state there, and the counts are exact.
#[test]
fn a_snapshot_is_of_the_block_it_is_named_for() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(10);
        let shreds = shreds(&blocks);
        let snapshot = own_snapshot(dir.path());
        rise_store::write(
            &snapshot,
            &risex_state::reducer_version(),
            4153,
            START - 1,
            SNAPSHOT_HASH,
            999,
            &state(),
        )
        .unwrap();
        let start = start_from(Some(&snapshot), None);
        let options = RunOptions {
            snapshot_every: 3,
            history_every: 3,
            ..options()
        };
        let paths = RunPaths {
            log: Some(dir.path().join("log")),
            ..paths(dir.path())
        };
        let source = VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: POLL,
        };
        let log = rise_log::spawn(log_config(dir.path())).unwrap();
        let stop = tokio::time::sleep(Duration::from_secs(20));
        let report = run_started(
            &paths,
            start,
            source,
            shreds.clone(),
            &options,
            glue(SlowBook(Duration::ZERO)),
            stop,
            pending(),
            Some(log),
        )
        .await
        .unwrap();
        // Blocks 100 to 109: periodic snapshots after the third, sixth and ninth block, history at the
        // multiples of 3 (102, 105 and 108).
        assert_eq!(report.snapshots_written, 3);
        assert_eq!(report.snapshot_failures, 0);
        assert_eq!(report.snapshot_copy.count, 3);
        assert_eq!(report.history_snapshots_written, 3);
        assert_eq!(report.history_snapshot_failures, 0);
        let at = |block: u64| {
            let upto = (block - START + 1) as usize;
            let shreds: Vec<_> = shreds
                .iter()
                .filter(|s| s.block_number <= block)
                .cloned()
                .collect();
            reference(&blocks[..upto], &shreds).sealed().state.clone()
        };
        let history = rise_history::snapshots_dir(&dir.path().join("log"));
        for block in [102, 105, 108] {
            let file = std::fs::read(history.join(format!("{block}.snap.zst"))).unwrap();
            let (header, held) = rise_store::decode::<risex_state::state::State>(
                &zstd::decode_all(&file[..]).unwrap(),
                &risex_state::reducer_version(),
            )
            .unwrap();
            assert_eq!(header.block, block);
            assert_eq!(held, at(block), "history snapshot {block}");
        }
        let (header, last) = rise_store::read::<risex_state::state::State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(header.block, START + 9);
        assert_eq!(last, at(START + 9));
    });
}

/// The stop cause is in block n of a chain that has gone silent: pending holds the shred of block n + 1, which the
/// source does not serve and no seal will ever complete. The sealed side ending the run ends the drain too,
/// at once and not after its timeout, and the run does not say that the snapshot is of the last sealed block:
/// no snapshot is written.
#[test]
fn a_stop_cause_with_a_silent_chain_ends_the_run_at_once() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(5);
        blocks[2].txs = vec![deposit(0x33, Address::repeat_byte(0xbb))];
        let source = VecSource {
            blocks: with_snapshot_block(blocks[..3].to_vec()),
            latency: POLL,
        };
        let (captured, _guard) = common::capture();
        let options = options();
        let run = run_from_logged(
            dir.path(),
            source,
            shreds(&blocks),
            &options,
            glue(SlowBook(Duration::ZERO)),
            pending(),
            pending(),
            None,
        );
        let report = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("the drain waited for the chain")
            .unwrap();
        assert_eq!(report.stopped_on.as_ref().map(|s| s.block), Some(START + 2));
        assert!(!dir.path().join("out.snap").exists());
        let log = captured.log();
        assert!(
            !log.contains("the snapshot is of the last sealed block"),
            "{log}"
        );
    });
}

/// An order book that panics: the sealed side's grid check of a new market breaks.
struct PanicBook;

impl NodeReads for PanicBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        panic!("the order book client broke")
    }
}

/// The sealed side panics in the grid check of block START + 1. The run ends with an error and not a panic,
/// and the event log writer was finished with the blocks the sealed side had handed it.
#[test]
fn a_panic_on_the_sealed_side_is_the_run_s_error_and_the_log_is_finished() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_opening_a_market();
        let log = rise_log::spawn(log_config(dir.path())).unwrap();
        let source = VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: POLL,
        };
        let options = options();
        let run = run_from_logged(
            dir.path(),
            source,
            shreds(&blocks),
            &options,
            glue(PanicBook),
            tokio::time::sleep(Duration::from_secs(20)),
            pending(),
            Some(log),
        );
        let error = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .unwrap()
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("sealed side"), "{error}");
        let reader = rise_log::Reader::open(&dir.path().join("log")).unwrap();
        assert_eq!(reader.coverage(), [(START, START + 1)]);
        // The state after a panic is not one to start from.
        assert!(!dir.path().join("out.snap").exists());
    });
}
