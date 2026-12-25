//! The reducer state inside the follower: applied from shreds and from sealed blocks, rolled back, and
//! written as a snapshot at the last sealed block.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::{Future, pending},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use alloy::primitives::{Address, B256, I256, Log};
use common::{
    ALICE, CM, POLL, PanicsPast, RunReport, SNAPSHOT_HASH, START, TOKEN, VecSource, blocks,
    blocks_opening_a_market, capture, deposit, global_rule, glue, log_config, options,
    own_snapshot, paths, run_from_logged, run_started, shreds, start_from, state,
    with_snapshot_block,
};
use rise_engine::run::{OnError, RunOptions, RunPaths};
use rise_log::LogHandle;
use rise_order::{Cause, Follower, Ordered};
use rise_source::{Block, BlockSource, TxLogs};
use risex_dapp::Risex;
use risex_indexer::glue::{NodeReads, RisexGlue};
use risex_indexer::start::Start;
use risex_rules::{Kind, Rule, Verdict};
use risex_state::state::State;

fn tokens(n: u64) -> I256 {
    I256::try_from(n).unwrap() * I256::try_from(1_000_000_000_000_000_000u64).unwrap()
}

fn balance(reducer: &Risex) -> I256 {
    reducer.state.balance(TOKEN, 9)
}

fn pending_tx(block: &Block) -> Ordered {
    Ordered::Tx {
        block: block.number,
        timestamp: block.timestamp,
        tx: std::sync::Arc::new(block.txs[0].clone()),
        storage: None,
    }
}

#[test]
fn reducer_applies_a_deposit_through_the_follower() {
    let block = blocks(1).remove(0);
    let mut follower = Follower::new(Risex::new(state()));
    follower.on(&pending_tx(&block));
    assert_eq!(balance(follower.pending()), tokens(5));
    assert_eq!(balance(follower.sealed()), tokens(0));
    follower.on(&Ordered::Seal {
        block: std::sync::Arc::new(block),
        from_shreds: true,
    });
    assert_eq!(balance(follower.pending()), tokens(5));
    assert_eq!(balance(follower.sealed()), tokens(5));
    assert_eq!(follower.sealed().errors, 0);
    assert_eq!(follower.sealed().last_block, START);
}

#[test]
fn rollback_restores_the_reducer_state() {
    let block = blocks(1).remove(0);
    let mut follower = Follower::new(Risex::new(state()));
    follower.on(&pending_tx(&block));
    follower.on(&Ordered::Rollback {
        block: START,
        cause: Cause::Logs,
    });
    assert_eq!(balance(follower.pending()), tokens(0));
    assert_eq!(follower.pending().state, follower.sealed().state);
}

/// The sealed side's copy moved over the pending reducer: everything is the copy's but the setting of
/// reporting touched accounts, which stays pending's.
#[test]
fn a_reducer_restored_from_a_moved_copy_keeps_its_reporting_setting() {
    use rise_order::Apply;
    let mut sealed = Risex::new(state());
    sealed.apply(START, 1_000, &deposit(7, Address::repeat_byte(0xbb)));
    let mut pending = Risex::new(state());
    pending.state.report_touched(true);
    pending.apply(START, 1_000, &deposit(1, ALICE));
    pending.restore(sealed.clone());
    assert_eq!(pending.state, sealed.state);
    assert_eq!(
        (pending.errors, pending.error_rows.len(), pending.last_block),
        (1, 1, START)
    );
    assert!(pending.state.reporting());
}

#[test]
fn reducer_records_an_error_with_its_block_and_transaction() {
    let mut block = blocks(1).remove(0);
    block.txs = vec![deposit(7, Address::repeat_byte(0xbb))];
    let mut follower = Follower::new(Risex::new(state()));
    follower.on(&Ordered::Seal {
        block: std::sync::Arc::new(block),
        from_shreds: false,
    });
    let sealed = follower.sealed();
    assert_eq!(sealed.errors, 1);
    assert_eq!(sealed.error_rows.len(), 1);
    assert_eq!(
        (sealed.error_rows[0].block, sealed.error_rows[0].tx),
        (START, B256::repeat_byte(7))
    );
    assert_eq!(follower.pending().errors, 0);
}

/// The reducer sets a log that does not decode aside with its place, whoever emitted it: the run decides
/// from the emitter whether it matters.
#[test]
fn reducer_keeps_a_log_that_does_not_decode_with_its_block_and_emitter() {
    let mut block = blocks(1).remove(0);
    block.txs = vec![unknown_event(Address::repeat_byte(0xcc))];
    let mut follower = Follower::new(Risex::new(state()));
    follower.on(&Ordered::Seal {
        block: std::sync::Arc::new(block),
        from_shreds: false,
    });
    let sealed = follower.sealed();
    assert_eq!((sealed.undecodable, sealed.errors), (1, 0));
    let row = &sealed.undecodable_rows[0];
    assert_eq!(
        (row.block, row.tx, row.address),
        (START, B256::repeat_byte(0x55), Address::repeat_byte(0xcc))
    );
    assert!(row.error.contains("unknown"), "{}", row.error);
}

/// A reducer error names the log and the event it came from.
#[test]
fn a_reducer_error_row_names_its_event_and_log() {
    let mut block = blocks(1).remove(0);
    block.txs = vec![deposit(7, Address::repeat_byte(0xbb))];
    let mut follower = Follower::new(Risex::new(state()));
    follower.on(&Ordered::Seal {
        block: std::sync::Arc::new(block),
        from_shreds: false,
    });
    let row = &follower.sealed().error_rows[0];
    assert!(
        row.error.starts_with("DepositedCollateral (log 0): "),
        "{}",
        row.error
    );
}

/// Shreds need not carry a transaction without logs and the seal check does not compare them: one must
/// leave the reducer as it was, or pending and sealed could differ over nothing.
#[test]
fn logless_transaction_does_not_touch_the_reducer() {
    use rise_order::Apply;
    let mut reducer = Risex::new(state());
    let logless = TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(1),
        from: Default::default(),
        first_log_index: 0,
        logs: Vec::new(),
    };
    reducer.apply(START, 1_000, &logless);
    assert_eq!(reducer.state, state());
    assert_eq!(reducer.last_block, 0);
}

/// The order book's grid of every market, or why it cannot be read, and the calls made.
#[derive(Clone)]
struct Grids {
    answer: Result<(u64, u64), String>,
    calls: Arc<Mutex<Vec<(u16, B256)>>>,
}

impl Grids {
    fn new(answer: Result<(u64, u64), String>) -> Self {
        Self {
            answer,
            calls: Arc::default(),
        }
    }
}

impl NodeReads for Grids {
    async fn book_config(&self, market: u16, block: B256) -> eyre::Result<(u64, u64)> {
        self.calls.lock().unwrap().push((market, block));
        self.answer.clone().map_err(|e| eyre::eyre!(e))
    }
}

/// Runs from a snapshot at `START - 1` over what `source` serves, which must include that block with
/// [`SNAPSHOT_HASH`]. `shreds` are all delivered up front and the channel is then closed.
async fn run_from(
    dir: &Path,
    source: impl BlockSource + Send + 'static,
    shreds: Vec<rise_source::shred::Shred>,
    options: &RunOptions,
    glue: RisexGlue<impl NodeReads + Send + Sync + 'static>,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
) -> eyre::Result<RunReport> {
    run_from_logged(dir, source, shreds, options, glue, stop, hurry, None).await
}

/// [`run_from`] over `blocks`, each served after [`POLL`], stopped after five seconds.
async fn run_with(
    dir: &Path,
    blocks: Vec<Block>,
    shreds: Vec<rise_source::shred::Shred>,
    options: &RunOptions,
    grids: &Grids,
) -> eyre::Result<RunReport> {
    run_with_glue(dir, blocks, shreds, options, glue(grids.clone())).await
}

/// [`run_with`] with the glue of the run given.
async fn run_with_glue(
    dir: &Path,
    blocks: Vec<Block>,
    shreds: Vec<rise_source::shred::Shred>,
    options: &RunOptions,
    glue: RisexGlue<Grids>,
) -> eyre::Result<RunReport> {
    let source = VecSource {
        blocks: with_snapshot_block(blocks),
        latency: POLL,
    };
    let stop = tokio::time::sleep(Duration::from_secs(5));
    run_from(dir, source, shreds, options, glue, stop, pending()).await
}

async fn run_over(
    dir: &Path,
    blocks: Vec<Block>,
    shreds: Vec<rise_source::shred::Shred>,
) -> RunReport {
    let grids = Grids::new(Err("no market was opened".to_owned()));
    run_with(dir, blocks, shreds, &options(), &grids)
        .await
        .unwrap()
}

#[test]
fn run_writes_the_sealed_state_at_its_last_block() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let report = run_over(dir.path(), blocks(3), shreds(&blocks(3))).await;
        assert_eq!((report.start_block, report.end_block), (START, START + 2));
        assert_eq!(report.stats.seals_from_shreds, 3);
        assert_eq!(report.reducer_errors, 0);
        assert!(report.states_equal);
        assert!(report.ok());

        let (header, state) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(
            (
                header.chain_id,
                header.block,
                header.block_hash,
                header.timestamp
            ),
            (4153, START + 2, B256::repeat_byte(3), 1_002)
        );
        assert_eq!(state.balance(TOKEN, 9), tokens(15));
        for file in ["errors.jsonl", "inexact.jsonl"] {
            assert_eq!(
                std::fs::read_to_string(dir.path().join("run").join(file)).unwrap(),
                ""
            );
        }
    });
}

/// A snapshot far behind the tip: the old blocks have no shreds, and the shreds of the tip are too far
/// ahead to buffer. Every block comes from its receipts, and none of them costs a rollback.
#[test]
fn catch_up_from_an_old_snapshot_does_not_roll_back() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(80);
        let tip = shreds(&blocks[77..]);
        let report = run_over(dir.path(), blocks, tip).await;
        assert_eq!(report.stats.rollbacks, 0);
        assert_eq!(report.stats.seals_from_receipts, 80);
        assert_eq!(report.end_block, START + 79);
        assert!(report.states_equal);
        // No block ever sealed from shreds: the run stopped while still catching up, and proved nothing
        // about the live path.
        assert_eq!(report.catch_up_blocks, None);
        assert!(!report.ok());
        let (_, state) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(state.balance(TOKEN, 9), tokens(400));
    });
}

/// Two blocks, the second with a deposit to an account the registry does not know.
fn blocks_with_an_error() -> Vec<Block> {
    let mut blocks = blocks(2);
    blocks[1].txs = vec![deposit(9, Address::repeat_byte(0xbb))];
    blocks
}

#[test]
fn sealed_reducer_error_stops_the_run_without_a_snapshot() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_with_an_error();
        let report = run_over(dir.path(), blocks.clone(), shreds(&blocks)).await;
        let stopped = report.stopped_on.clone().unwrap();
        assert_eq!(
            (stopped.block, stopped.tx_index, stopped.tx_hash),
            (START + 1, 0, B256::repeat_byte(9))
        );
        assert!(stopped.cause.contains("no user id"), "{}", stopped.cause);
        assert_eq!(report.reducer_errors, 1);
        assert!(!report.ok());
        assert_eq!(report.exit_code(), 2);
        assert!(!dir.path().join("out.snap").exists());
        let errors = std::fs::read_to_string(dir.path().join("run/errors.jsonl")).unwrap();
        assert_eq!(errors.lines().count(), 1);
    });
}

#[test]
fn on_error_continue_records_and_goes_on() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_with_an_error();
        let options = RunOptions {
            on_error: OnError::Continue,
            ..options()
        };
        let grids = Grids::new(Err(String::new()));
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options,
            &grids,
        )
        .await
        .unwrap();
        assert_eq!(report.stopped_on, None);
        assert_eq!(report.reducer_errors, 1);
        assert!(!report.ok());
        assert_eq!(report.exit_code(), 1);
        let errors = std::fs::read_to_string(dir.path().join("run/errors.jsonl")).unwrap();
        assert_eq!(errors.lines().count(), 1);
        assert!(errors.contains("no user id"), "{errors}");
        // A state the run counted a cause against is not one to start from.
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// A run that goes on past a cause keeps the periodic snapshots of the blocks before it and writes none from
/// it on, nor at the end.
#[test]
fn a_run_that_continues_past_a_cause_writes_no_snapshot_from_it() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            on_error: OnError::Continue,
            snapshot_every: 1,
            ..options()
        };
        let mut blocks = blocks_with_an_error();
        blocks.extend(self::blocks(4).split_off(2));
        let grids = Grids::new(Err(String::new()));
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options,
            &grids,
        )
        .await
        .unwrap();
        assert_eq!(report.blocks, 4);
        assert_eq!(report.snapshots_written, 1, "{report:?}");
        let (header, _) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(header.block, START);
    });
}

/// With no cause, `--on-error continue` writes its snapshots as a stop run does.
#[test]
fn a_continued_run_with_no_cause_writes_its_snapshots() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            on_error: OnError::Continue,
            snapshot_every: 1,
            ..options()
        };
        let blocks = blocks(3);
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options,
            &no_grids(),
        )
        .await
        .unwrap();
        assert!(report.ok());
        let (header, _) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(header.block, START + 2);
    });
}

const BROKEN_MIRROR: &[Rule] = &[global_rule("test.mirror", Kind::Mirror, |_, _| {
    Verdict::Broken("kept 1, computed 2".to_owned())
})];

/// A run over `blocks` with the rules of `rules`.
async fn run_with_rules(
    dir: &Path,
    blocks: Vec<Block>,
    options: &RunOptions,
    rules: &'static [Rule],
) -> RunReport {
    let shreds = shreds(&blocks);
    let glue = glue(no_grids()).with_rules(rules);
    run_with_glue(dir, blocks, shreds, options, glue)
        .await
        .unwrap()
}

#[test]
fn a_broken_mirror_rule_when_a_snapshot_is_due_stops_the_run_and_leaves_no_snapshot() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            snapshot_every: 2,
            ..options()
        };
        let report = run_with_rules(dir.path(), blocks(4), &options, BROKEN_MIRROR).await;
        assert_eq!(report.exit_code(), 2);
        assert_eq!(report.snapshots_written, 0);
        // At the block the first snapshot is due, after every transaction of it.
        let stopped = report.stopped_on.unwrap();
        assert_eq!(
            (stopped.block, stopped.tx_index, stopped.tx_hash),
            (START + 1, u32::MAX, B256::ZERO)
        );
        assert_eq!(
            stopped.cause,
            "mirror rule test.mirror is broken for Global: kept 1, computed 2"
        );
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// The cause of a transaction is the news when the block's state then breaks a mirror rule too.
#[test]
fn a_transactions_cause_comes_before_a_broken_mirror_rule_of_its_block() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            snapshot_every: 2,
            ..options()
        };
        let report =
            run_with_rules(dir.path(), blocks_with_an_error(), &options, BROKEN_MIRROR).await;
        let stopped = report.stopped_on.unwrap();
        assert_eq!((stopped.block, stopped.tx_index), (START + 1, 0));
        assert!(stopped.cause.contains("no user id"), "{}", stopped.cause);
    });
}

#[test]
fn a_run_that_continues_past_a_broken_mirror_rule_is_condemned_and_writes_no_snapshot() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            on_error: OnError::Continue,
            snapshot_every: 1,
            ..options()
        };
        let report = run_with_rules(dir.path(), blocks(4), &options, BROKEN_MIRROR).await;
        assert_eq!(report.stopped_on, None);
        assert_eq!(report.condemned, Some((START, u32::MAX)));
        assert_eq!((report.blocks, report.snapshots_written), (4, 0));
        assert!(!dir.path().join("out.snap").exists());
    });
}

#[test]
fn no_mirror_rule_is_asked_where_no_snapshot_is_due() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let report = run_with_rules(dir.path(), blocks(4), &options(), BROKEN_MIRROR).await;
        assert!(report.ok(), "{report:?}");
    });
}

#[test]
fn a_broken_protocol_rule_does_not_stop_the_run() {
    const BROKEN: &[Rule] = &[global_rule("test.protocol", Kind::Protocol, |_, _| {
        Verdict::Broken("drained".to_owned())
    })];
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            snapshot_every: 1,
            ..options()
        };
        let report = run_with_rules(dir.path(), blocks(4), &options, BROKEN).await;
        assert_eq!(report.stopped_on, None);
        assert!(report.snapshots_written >= 1, "{report:?}");
        assert!(report.ok(), "{report:?}");
    });
}

/// Two runs on one snapshot path would rename their states over each other, and on one log directory they would
/// share the open segment: the second is refused while the first holds its locks, and not after.
#[test]
fn a_second_run_on_the_same_files_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RunPaths {
        out_snapshot: dir.path().join("out.snap"),
        out: dir.path().join("run"),
        log: Some(dir.path().join("log")),
    };
    let first = paths.lock().unwrap();
    let error = paths.lock().unwrap_err().to_string();
    assert!(error.contains("held"), "{error}");
    drop(first);
    paths.lock().unwrap();
}

/// A log directory held by another writer is refused in the words of `rise_log::lock`, the one way its `LOCK` is
/// taken: it names the directory and says a live run or another writer holds it.
#[test]
fn a_held_log_directory_is_refused_in_the_words_of_the_log_lock() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let paths = RunPaths {
        out_snapshot: dir.path().join("out.snap"),
        out: dir.path().join("run"),
        log: Some(log.clone()),
    };
    let _held = rise_log::lock(&log).unwrap();
    let error = paths.lock().unwrap_err().to_string();
    assert_eq!(error, rise_log::lock(&log).unwrap_err().to_string());
    assert!(
        error.contains("held by a live run or another writer"),
        "{error}"
    );
}

/// `blocks` with each block's parent hash the hash of the block before it; the first's is the snapshot's.
fn chained(mut blocks: Vec<Block>) -> Vec<Block> {
    let mut parent = SNAPSHOT_HASH;
    for block in &mut blocks {
        block.parent_hash = Some(parent);
        parent = block.hash;
    }
    blocks
}

/// A source that serves block START + 2 as the child of another block: another fork. Under `--on-error
/// continue` too, the run ends there, applies nothing of it, and writes no snapshot.
#[test]
fn a_sealed_block_that_does_not_follow_the_last_one_stops_the_run() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = chained(blocks(4));
        let other = B256::repeat_byte(0x99);
        blocks[2].parent_hash = Some(other);
        let options = RunOptions {
            on_error: OnError::Continue,
            snapshot_every: 1,
            ..options()
        };
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options,
            &no_grids(),
        )
        .await
        .unwrap();
        let stopped = report.stopped_on.clone().unwrap();
        assert_eq!(stopped.block, START + 2);
        // Both hashes are named: the block's parent, and the last block applied.
        assert!(
            stopped.cause.contains(&other.to_string()),
            "{}",
            stopped.cause
        );
        assert!(
            stopped.cause.contains(&B256::repeat_byte(2).to_string()),
            "{}",
            stopped.cause
        );
        assert_eq!(report.blocks, 2);
        assert_eq!(report.end_block, START + 1);
        assert!(!report.ok());
        // The periodic snapshot of the block before it stands; none was written at the stop.
        let (header, _) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(header.block, START + 1);
    });
}

/// The first block after the snapshot is compared with the snapshot's hash.
#[test]
fn the_first_block_after_the_snapshot_is_checked_against_its_hash() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = chained(blocks(2));
        blocks[0].parent_hash = Some(B256::repeat_byte(0x99));
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(),
            &no_grids(),
        )
        .await
        .unwrap();
        assert_eq!(report.stopped_on.map(|s| s.block), Some(START));
        assert_eq!(report.blocks, 0);
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// A chain whose every block names the right parent runs to its end.
#[test]
fn a_chain_of_blocks_that_follow_each_other_runs_to_its_end() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = chained(blocks(4));
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(),
            &no_grids(),
        )
        .await
        .unwrap();
        assert!(report.ok(), "{report:?}");
        assert_eq!(report.blocks, 4);
    });
}

/// A shred carried a transaction the sealed block does not: pending fails on it, the seal rolls it back.
#[test]
fn pending_only_error_does_not_stop() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(2);
        let mut corrupt = blocks.clone();
        corrupt[0].txs = vec![deposit(1, Address::repeat_byte(0xbb))];
        let report = run_over(dir.path(), blocks, shreds(&corrupt)).await;
        assert_eq!(report.stopped_on, None);
        assert_eq!(report.reducer_errors, 0);
        assert_eq!(report.pending_errors, 1);
        assert_eq!(report.stats.rollbacks, 1);
        assert!(report.states_equal);
        let (_, state) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(state.balance(TOKEN, 9), tokens(10));
    });
}

/// With no hold in the stream, the first copy of a block's first shred is the one pending applies. When
/// the sealed block holds another transaction in its place, the seal rolls pending back.
#[test]
fn a_first_shred_replaced_by_a_differing_copy_rolls_back_and_ends_equal() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(2);
        let mut first_copy = blocks.clone();
        first_copy[0].txs = vec![deposit(9, ALICE)];
        let report = run_over(dir.path(), blocks, shreds(&first_copy)).await;
        assert_eq!(report.stats.rollbacks, 1);
        assert!(report.states_equal);
        assert_eq!(report.reducer_errors, 0);
        assert_eq!(report.pending_errors, 0);
        let (_, state) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(state.balance(TOKEN, 9), tokens(10));
    });
}

/// A transaction with one log of `emitter` that is no event of the ABI.
fn unknown_event(emitter: Address) -> TxLogs {
    TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(0x55),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log::new_unchecked(
            emitter,
            vec![B256::repeat_byte(0x77)],
            alloy::primitives::Bytes::new(),
        )],
    }
}

#[test]
fn undecodable_log_of_a_tracked_contract_stops_the_run() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(2);
        blocks[1].txs = vec![unknown_event(CM)];
        let report = run_over(dir.path(), blocks.clone(), shreds(&blocks)).await;
        let stopped = report.stopped_on.clone().unwrap();
        assert_eq!(
            (stopped.block, stopped.tx_index, stopped.tx_hash),
            (START + 1, 0, B256::repeat_byte(0x55))
        );
        assert!(
            stopped.cause.contains("does not decode"),
            "{}",
            stopped.cause
        );
        assert!(
            stopped.cause.contains("collateral_manager"),
            "{}",
            stopped.cause
        );
        assert_eq!(report.exit_code(), 2);
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// The reducer keeps the most recent undecodable logs, whoever emitted them; a tracked one that a flood of
/// untracked ones follows in the same block must still stop the run.
#[test]
fn a_tracked_undecodable_log_is_not_lost_among_a_flood_of_untracked_ones() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(2);
        // One transaction: the tracked log, then more untracked ones than the reducer keeps.
        let mut tx = unknown_event(CM);
        let flood = unknown_event(Address::repeat_byte(0x99)).logs.remove(0);
        tx.logs.extend(std::iter::repeat_n(flood, 1_100));
        blocks[1].txs = vec![tx];
        let report = run_over(dir.path(), blocks.clone(), shreds(&blocks)).await;
        let stopped = report.stopped_on.clone().unwrap();
        assert_eq!((stopped.block, stopped.tx_index), (START + 1, 0));
        assert!(
            stopped.cause.contains("collateral_manager"),
            "{}",
            stopped.cause
        );
        assert_eq!(report.undecodable, 1);
    });
}

/// A collateral token is tracked for its transfers: a log of it that does not decode (a mint, a burn) is not a
/// cause, where the same log of a contract the reducer implements is.
#[test]
fn an_undecodable_log_of_a_collateral_token_does_not_stop_the_run() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(2);
        blocks[1].txs = vec![unknown_event(TOKEN)];
        let report = run_with_token(dir.path(), blocks).await;
        assert_eq!(report.stopped_on, None);
        assert!(report.ok());
    });
}

/// A run over `blocks` with [`common::tracked_with_token`] and a versions file that lists no implementation.
async fn run_with_token(dir: &Path, blocks: Vec<Block>) -> RunReport {
    let glue = RisexGlue::new(
        Grids::new(Err("no market was opened".to_owned())),
        common::tracked_with_token(),
        common::no_implementations(),
    );
    run_with_glue(dir, blocks.clone(), shreds(&blocks), &options(), glue)
        .await
        .unwrap()
}

/// A collateral token behind a proxy upgrades its own implementation, and `Upgraded` decodes with the ABI: no
/// stop. The versions file lists none for it, as the import's check skips it ([`risex_config::Emitters::ours`]).
#[test]
fn an_upgrade_of_a_collateral_token_does_not_stop_the_run() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(2);
        blocks[1].txs = vec![upgraded(TOKEN, Address::with_last_byte(1))];
        let report = run_with_token(dir.path(), blocks).await;
        assert_eq!(report.stopped_on, None);
        assert!(report.ok());
    });
}

#[test]
fn undecodable_log_of_an_untracked_contract_is_skipped() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(2);
        blocks[1].txs = vec![unknown_event(Address::repeat_byte(0x99))];
        let report = run_over(dir.path(), blocks.clone(), shreds(&blocks)).await;
        assert_eq!(report.stopped_on, None);
        assert_eq!(report.undecodable, 0);
        assert!(report.ok());
    });
}

#[test]
fn snapshot_of_another_chain_is_refused() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            chain_id: 1,
            ..options()
        };
        let grids = Grids::new(Err(String::new()));
        let error = run_with(dir.path(), blocks(1), Vec::new(), &options, &grids)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("the indexer's own snapshot is of chain 4153")
                && error.contains("chain 1"),
            "{error}"
        );
        assert!(!dir.path().join("out.snap").exists());
    });
}

#[test]
fn snapshot_block_hash_must_match_the_endpoint() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(1);
        let other = B256::repeat_byte(0xdd);
        blocks.push(Block {
            parent_hash: None,
            number: START - 1,
            hash: other,
            timestamp: 999,
            txs: Vec::new(),
        });
        let grids = Grids::new(Err(String::new()));
        let error = run_with(dir.path(), blocks, Vec::new(), &options(), &grids)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("the indexer's own snapshot is of block")
                && error.contains(&SNAPSHOT_HASH.to_string())
                && error.contains(&other.to_string()),
            "{error}"
        );
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// The mark's freshness is judged against the block time: a block that moved nothing still moves it.
#[test]
fn a_block_without_logs_advances_the_block_time() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut blocks = blocks(3);
        blocks[2].txs = Vec::new();
        let report = run_over(dir.path(), blocks.clone(), shreds(&blocks)).await;
        assert!(report.states_equal);
        let (header, state) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!((header.block, header.timestamp), (START + 2, 1_002));
        assert_eq!(state.now(), 1_002);
    });
}

#[test]
fn opened_market_with_a_matching_grid_goes_on() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_opening_a_market();
        let grids = Grids::new(Ok((5, 6)));
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(),
            &grids,
        )
        .await
        .unwrap();
        assert_eq!(report.stopped_on, None);
        assert!(report.ok());
        // Asked once, at the block that sealed the event.
        assert_eq!(*grids.calls.lock().unwrap(), [(2, blocks[1].hash)]);
        let (_, state) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(state.market(2).unwrap().step_price, 6);
    });
}

#[test]
fn opened_market_with_another_grid_stops_the_run() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_opening_a_market();
        let grids = Grids::new(Ok((5, 7)));
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(),
            &grids,
        )
        .await
        .unwrap();
        let stopped = report.stopped_on.clone().unwrap();
        assert_eq!(
            (stopped.block, stopped.tx_index, stopped.tx_hash),
            (START + 1, 0, B256::repeat_byte(0x44))
        );
        assert!(
            stopped.cause.contains("market 2")
                && stopped.cause.contains("(5, 6)")
                && stopped.cause.contains("(5, 7)"),
            "{}",
            stopped.cause
        );
        assert_eq!(report.exit_code(), 2);
        assert!(!dir.path().join("out.snap").exists());
    });
}

#[test]
fn opened_market_whose_grid_cannot_be_read_stops_the_run() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_opening_a_market();
        let grids = Grids::new(Err("execution reverted".to_owned()));
        let report = run_with(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(),
            &grids,
        )
        .await
        .unwrap();
        let stopped = report.stopped_on.unwrap();
        assert!(
            stopped.cause.contains("execution reverted"),
            "{}",
            stopped.cause
        );
        // Retried before giving up.
        assert_eq!(grids.calls.lock().unwrap().len(), 5);
    });
}

/// Serves blocks `0..blocks` after one second each and counts the requests.
#[derive(Clone)]
struct SlowSource {
    blocks: std::sync::Arc<std::sync::atomic::AtomicU64>,
    calls: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl rise_source::BlockSource for SlowSource {
    async fn block(&mut self, number: u64) -> Result<Block, rise_source::SourceError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(1)).await;
        if number >= self.blocks.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(rise_source::SourceError::NotYetAvailable(number));
        }
        Ok(Block {
            parent_hash: None,
            number,
            hash: B256::ZERO,
            timestamp: number,
            txs: Vec::new(),
        })
    }
}

/// Behind the chain, blocks are fetched several at once and still handed out in order; at the tip, where
/// the next block does not exist yet, one request is made per poll.
#[test]
fn ahead_fetches_in_parallel_while_behind_and_one_at_a_time_at_the_tip() {
    common::paused_test(|| async {
        use rise_engine::ahead::Ahead;
        use rise_source::{BlockSource, SourceError};

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let load = || calls.load(std::sync::atomic::Ordering::Relaxed);
        let mut source = Ahead::new(
            SlowSource {
                blocks: std::sync::Arc::new(40.into()),
                calls: std::sync::Arc::clone(&calls),
            },
            8,
        );
        let started = tokio::time::Instant::now();
        for number in 0..40 {
            assert_eq!(source.block(number).await.unwrap().number, number);
        }
        // 40 seconds one by one.
        assert!(
            started.elapsed() <= Duration::from_secs(6),
            "{:?}",
            started.elapsed()
        );

        assert!(matches!(
            source.block(40).await,
            Err(SourceError::NotYetAvailable(40))
        ));
        let at_tip = load();
        for _ in 0..3 {
            assert!(matches!(
                source.block(40).await,
                Err(SourceError::NotYetAvailable(40))
            ));
        }
        assert_eq!(load() - at_tip, 3);
    });
}

/// At the tip the depth is one. When the chain is seen to be far ahead again (a stall of the endpoint,
/// say), blocks are fetched at the full depth once more.
#[test]
fn catch_up_depth_returns_after_falling_behind() {
    common::paused_test(|| async {
        use rise_engine::ahead::Ahead;
        use rise_source::{BlockSource, SourceError};
        use std::sync::{Arc, atomic::AtomicU64};

        let have = Arc::new(AtomicU64::new(40));
        let mut source = Ahead::new(
            SlowSource {
                blocks: Arc::clone(&have),
                calls: Arc::default(),
            },
            16,
        );
        for number in 0..40 {
            source.block(number).await.unwrap();
        }
        assert!(matches!(
            source.block(40).await,
            Err(SourceError::NotYetAvailable(40))
        ));

        // Seven blocks ahead is still the tip: one at a time, seven seconds.
        have.store(47, std::sync::atomic::Ordering::Relaxed);
        source.chain_tip(47);
        let started = tokio::time::Instant::now();
        for number in 40..47 {
            source.block(number).await.unwrap();
        }
        assert_eq!(started.elapsed(), Duration::from_secs(7));

        // Twenty behind: sixteen at once, then the rest.
        have.store(67, std::sync::atomic::Ordering::Relaxed);
        source.chain_tip(67);
        let started = tokio::time::Instant::now();
        for number in 47..67 {
            source.block(number).await.unwrap();
        }
        assert!(
            started.elapsed() <= Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    });
}

/// No grid is ever asked for.
fn no_grids() -> Grids {
    Grids::new(Err("no market was opened".to_owned()))
}

#[test]
fn periodic_snapshot_is_written_at_the_interval() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            snapshot_every: 2,
            ..options()
        };
        // The snapshot's block is served at 1 s, then one block a second: the second seals at 3 s.
        let source = VecSource {
            blocks: with_snapshot_block(blocks(5)),
            latency: Duration::from_secs(1),
        };
        let out = dir.path().join("out.snap");
        let during = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&during);
        let stop = async {
            // Counted from the first poll, which is after the snapshot's block: 4.5 s into the run, between
            // the third block and the fourth.
            tokio::time::sleep(Duration::from_millis(3_500)).await;
            // The write runs on a blocking thread, in real time.
            for _ in 0..400 {
                if out.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            *seen.lock().unwrap() =
                rise_store::read::<State>(&out, &risex_state::reducer_version())
                    .ok()
                    .map(|(header, _)| header.block);
        };
        let report = run_from(
            dir.path(),
            source,
            shreds(&blocks(5)),
            &options,
            glue(no_grids()),
            stop,
            pending(),
        )
        .await
        .unwrap();
        // While the run went on, the state as of the second block was on disk.
        assert_eq!(*during.lock().unwrap(), Some(START + 1));
        assert_eq!(report.snapshots_written, 2);
        assert_eq!(report.snapshot_failures, 0);
        let (header, state) =
            rise_store::read::<State>(&out, &risex_state::reducer_version()).unwrap();
        assert_eq!(header.block, START + 4);
        assert_eq!(state.balance(TOKEN, 9), tokens(25));
        assert!(report.ok());
    });
}

/// The stop comes while pending is three blocks ahead of a slow sealed side: the run waits for them.
#[test]
fn sigterm_writes_the_sealed_snapshot() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let source = VecSource {
            blocks: with_snapshot_block(blocks(3)),
            latency: Duration::from_secs(2),
        };
        let stop = tokio::time::sleep(Duration::from_millis(3_500));
        let report = run_from(
            dir.path(),
            source,
            shreds(&blocks(3)),
            &options(),
            glue(no_grids()),
            stop,
            pending(),
        )
        .await
        .unwrap();
        assert_eq!(report.unsealed, None);
        assert_eq!(report.exit_code(), 0);
        let (header, state) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(header.block, START + 2);
        assert_eq!(state.balance(TOKEN, 9), tokens(15));
    });
}

/// Pending holds a third block that the endpoint never serves.
async fn run_with_a_block_that_never_seals(
    dir: &Path,
    hurry: impl Future<Output = ()>,
) -> (RunReport, Duration) {
    let source = VecSource {
        blocks: with_snapshot_block(blocks(2)),
        latency: POLL,
    };
    let started = tokio::time::Instant::now();
    let stop = tokio::time::sleep(Duration::from_secs(5));
    let report = run_from(
        dir,
        source,
        shreds(&blocks(3)),
        &options(),
        glue(no_grids()),
        stop,
        hurry,
    )
    .await
    .unwrap();
    (report, started.elapsed())
}

#[test]
fn drain_timeout_still_writes_the_sealed_state() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let (report, took) = run_with_a_block_that_never_seals(dir.path(), pending()).await;
        assert_eq!(report.unsealed, Some((START + 2, START + 2)));
        assert_eq!(took, Duration::from_secs(65));
        assert!(!report.ok());
        assert_eq!(report.exit_code(), 3);
        let (header, state) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(
            (header.block, header.block_hash),
            (START + 1, B256::repeat_byte(2))
        );
        assert_eq!(state.balance(TOKEN, 9), tokens(10));
    });
}

#[test]
fn second_signal_ends_the_drain_at_once() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let hurry = tokio::time::sleep(Duration::from_secs(7));
        let (report, took) = run_with_a_block_that_never_seals(dir.path(), hurry).await;
        assert_eq!(report.unsealed, Some((START + 2, START + 2)));
        assert_eq!(took, Duration::from_secs(7));
        assert_eq!(report.exit_code(), 3);
        let (header, _) = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(header.block, START + 1);
    });
}

/// Shreds seal `from_shreds` blocks and then the stream ends: every later block comes from its receipts.
async fn run_after_the_stream_closed(dir: &Path, count: u8, from_shreds: usize) -> RunReport {
    let blocks = blocks(count);
    let first = shreds(&blocks[..from_shreds]);
    run_with(dir, blocks, first, &options(), &no_grids())
        .await
        .unwrap()
}

#[test]
fn closed_stream_is_reported_and_the_run_is_not_ok() {
    common::paused_test(|| async {
        let (captured, _guard) = capture();
        let dir = tempfile::tempdir().unwrap();
        let report = run_after_the_stream_closed(dir.path(), 120, 60).await;
        assert!(report.stream_closed);
        assert_eq!(report.stats.seals_from_shreds, 60);
        assert_eq!(report.receipts_since_shreds, 60);
        assert_eq!(report.reducer_errors, 0);
        assert!(report.states_equal);
        assert!(!report.ok());
        assert_eq!(report.exit_code(), 1);

        // Said once, when the sixtieth block in a row came from its receipts.
        let log = captured.log();
        assert_eq!(log.matches("pending is not ahead").count(), 1, "{log}");

        // One block fewer from receipts is still a run that shreds were sealing.
        let dir = tempfile::tempdir().unwrap();
        let report = run_after_the_stream_closed(dir.path(), 119, 60).await;
        assert_eq!(report.receipts_since_shreds, 59);
        assert!(report.ok());
    });
}

/// The stream was there at the end, but most of the run it was not: the report says how much, and the
/// run is not one that shreds were sealing.
#[test]
fn a_run_sealed_mostly_from_receipts_is_not_ok() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let report = run_after_the_stream_closed(dir.path(), 10, 4).await;
        assert_eq!(report.catch_up_blocks, Some(0));
        assert_eq!(report.receipts_after_catch_up, 6);
        assert!(report.receipts_since_shreds < 60);
        assert!(!report.ok());

        // Half is still ok.
        let dir = tempfile::tempdir().unwrap();
        let report = run_after_the_stream_closed(dir.path(), 10, 5).await;
        assert_eq!(report.receipts_after_catch_up, 5);
        assert!(report.ok());
    });
}

/// The line that says a snapshot is on disk is written when it is, not when the next one starts.
#[test]
fn periodic_snapshot_is_logged_when_it_is_written() {
    common::paused_test(|| async {
        let (captured, _guard) = capture();
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            snapshot_every: 2,
            ..options()
        };
        // As in the test above: the second block seals at 3 s, the stop comes at 4.5 s.
        let source = VecSource {
            blocks: with_snapshot_block(blocks(5)),
            latency: Duration::from_secs(1),
        };
        let stop = tokio::time::sleep(Duration::from_millis(3_500));
        run_from(
            dir.path(),
            source,
            shreds(&blocks(5)),
            &options,
            glue(no_grids()),
            stop,
            pending(),
        )
        .await
        .unwrap();
        let log = captured.log();
        let written = log
            .find(&format!("snapshot written block={}", START + 1))
            .unwrap_or_else(|| panic!("{log}"));
        assert!(written < log.find("stopping").unwrap(), "{log}");
    });
}

#[test]
fn error_rows_are_capped() {
    use rise_order::Apply;
    let mut reducer = Risex::new(state());
    for i in 0..1_005u32 {
        let mut tx = deposit(1, Address::repeat_byte(0xbb));
        tx.tx_index = i;
        reducer.apply(START, 1_000, &tx);
    }
    assert_eq!(reducer.errors, 1_005);
    assert_eq!(reducer.error_rows.len(), 1_000);
    // The most recent thousand.
    assert_eq!(reducer.error_rows.front().unwrap().tx_index, 5);
    assert_eq!(reducer.error_rows.back().unwrap().tx_index, 1_004);
}

/// An order book that takes the call and never answers.
struct SilentBook;

impl NodeReads for SilentBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        pending().await
    }
}

/// The follow loop waits for the confirmation: a call that is never answered must not hold it for ever.
#[test]
fn opened_market_whose_grid_call_is_never_answered_stops_the_run() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_opening_a_market();
        let source = VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: POLL,
        };
        let stop = tokio::time::sleep(Duration::from_secs(5));
        let report = run_from(
            dir.path(),
            source,
            shreds(&blocks),
            &options(),
            glue(SilentBook),
            stop,
            pending(),
        )
        .await
        .unwrap();
        let stopped = report.stopped_on.unwrap();
        assert_eq!(stopped.block, START + 1);
        assert!(
            stopped.cause.contains("no answer within"),
            "{}",
            stopped.cause
        );
    });
}

/// An order book whose first answer never comes and whose later ones are the grid.
struct HangsOnce {
    asked: std::sync::atomic::AtomicBool,
    grid: (u64, u64),
}

impl NodeReads for HangsOnce {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        if self.asked.swap(true, std::sync::atomic::Ordering::Relaxed) {
            Ok(self.grid)
        } else {
            pending().await
        }
    }
}

/// One call that hangs does not use the whole budget: the next attempt is made and the market is confirmed.
#[test]
fn a_grid_call_that_hangs_once_is_asked_again() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_opening_a_market();
        let node = HangsOnce {
            asked: std::sync::atomic::AtomicBool::new(false),
            grid: (5, 6),
        };
        let source = VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: POLL,
        };
        let report = run_from(
            dir.path(),
            source,
            shreds(&blocks),
            &options(),
            glue(node),
            tokio::time::sleep(Duration::from_secs(5)),
            pending(),
        )
        .await
        .unwrap();
        assert_eq!(report.stopped_on, None);
        assert_eq!(report.unconfirmed_grids, 0);
    });
}

/// The confirmation has ten seconds in all, however many attempts they hold: the loop does not wait for
/// five unanswered calls one after another.
#[test]
fn an_unanswered_grid_call_holds_the_loop_for_ten_seconds_at_most() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks_opening_a_market();
        let source = VecSource {
            blocks: with_snapshot_block(blocks.clone()),
            latency: POLL,
        };
        let began = tokio::time::Instant::now();
        run_from(
            dir.path(),
            source,
            shreds(&blocks),
            &options(),
            glue(SilentBook),
            tokio::time::sleep(Duration::from_secs(5)),
            pending(),
        )
        .await
        .unwrap();
        let held = began.elapsed();
        assert!(held <= Duration::from_secs(20), "{held:?}");
    });
}

/// The endpoint answers but does not advance while shreds run on: the block it lacks is asked for once
/// per poll, not sixteen at a time.
#[test]
fn ahead_asks_once_per_poll_for_a_block_the_endpoint_lacks() {
    common::paused_test(|| async {
        use rise_engine::ahead::Ahead;
        use rise_source::{BlockSource, SourceError};
        use std::sync::{Arc, atomic::AtomicU64};

        let calls = Arc::new(AtomicU64::new(0));
        let mut source = Ahead::new(
            SlowSource {
                blocks: Arc::new(AtomicU64::new(40)),
                calls: Arc::clone(&calls),
            },
            16,
        );
        source.chain_tip(1_000);
        assert_eq!(source.block(39).await.unwrap().number, 39);
        assert!(matches!(
            source.block(40).await,
            Err(SourceError::NotYetAvailable(40))
        ));
        let before = calls.load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..5 {
            assert!(matches!(
                source.block(40).await,
                Err(SourceError::NotYetAvailable(40))
            ));
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed) - before, 5);
    });
}

#[test]
fn a_run_that_timed_nothing_still_reports() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let report = run_after_the_stream_closed(dir.path(), 1, 0).await;
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["latency"]["shred_to_applied"]["count"], 0);
        assert_eq!(json["latency"]["shred_to_applied"]["max_us"], 0);
        assert_eq!(json["latency"]["on_seal"]["count"], 1);
        assert_eq!(json["snapshot_copy"]["count"], 0);
    });
}

#[test]
fn a_periodic_snapshot_times_its_copy() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            snapshot_every: 1,
            ..options()
        };
        let report = run_with(
            dir.path(),
            blocks(3),
            shreds(&blocks(3)),
            &options,
            &no_grids(),
        )
        .await
        .unwrap();
        assert!(report.snapshot_copy.count >= 1);
    });
}

/// [`run_over`] with the event log in `dir/log`.
async fn run_over_logged(dir: &Path, blocks: Vec<Block>, log: LogHandle) -> RunReport {
    let shreds = shreds(&blocks);
    let source = VecSource {
        blocks: with_snapshot_block(blocks),
        latency: POLL,
    };
    let grids = Grids::new(Err("no market was opened".to_owned()));
    let stop = tokio::time::sleep(Duration::from_secs(5));
    run_from_logged(
        dir,
        source,
        shreds,
        &options(),
        glue(grids.clone()),
        stop,
        pending(),
        Some(log),
    )
    .await
    .unwrap()
}

#[test]
fn a_run_with_a_log_writes_every_sealed_block() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let log = rise_log::spawn(log_config(dir.path())).unwrap();
        let report = run_over_logged(dir.path(), blocks(5), log).await;
        let stats = report.log.unwrap();
        assert_eq!((stats.written, stats.dropped, stats.failed), (5, 0, false));
        let reader = rise_log::Reader::open(&dir.path().join("log")).unwrap();
        assert_eq!(reader.coverage(), [(START, START + 4)]);
        assert!(report.ok());
    });
}

#[test]
fn a_run_restarted_from_its_snapshot_leaves_no_gap_and_no_duplicate() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let first = rise_log::spawn(log_config(dir.path())).unwrap();
        run_over_logged(dir.path(), blocks(5), first).await;
        // The second run starts from the same snapshot, at START, and goes three blocks further.
        let second = rise_log::spawn(log_config(dir.path())).unwrap();
        let report = run_over_logged(dir.path(), blocks(8), second).await;
        let stats = report.log.unwrap();
        assert_eq!((stats.written, stats.skipped_known, stats.gaps), (3, 5, 0));
        let reader = rise_log::Reader::open(&dir.path().join("log")).unwrap();
        assert_eq!(reader.coverage(), [(START, START + 7)]);
    });
}

#[test]
fn a_stalled_log_does_not_delay_the_loop() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let mut config = log_config(dir.path());
        config.queue = 1;
        let log = rise_log::spawn_with(config, move |_: &rise_log::LoggedBlock| {
            let _ = gate.recv();
            Ok(())
        })
        .unwrap();
        // Let the writer go after the run has had its time; `finish` waits for it at the end.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            drop(release);
        });
        let report = run_over_logged(dir.path(), blocks(20), log).await;
        let stats = report.log.unwrap();
        assert!(stats.dropped > 0, "{stats:?}");
        assert_eq!(report.blocks, 20);
        assert!(report.states_equal);
        assert!(report.ok());
    });
}

#[test]
fn a_run_that_fails_still_hands_the_log_writer_every_block_it_pushed() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = rise_log::spawn_with(log_config(dir.path()), {
            let seen = std::sync::Arc::clone(&seen);
            move |block: &rise_log::LoggedBlock| {
                // Slow enough that the run is over before the writer has taken the queue.
                std::thread::sleep(Duration::from_millis(100));
                seen.lock().unwrap().push(block.number);
                Ok(())
            }
        })
        .unwrap();
        let grids = Grids::new(Err("no market was opened".to_owned()));
        let result = run_from_logged(
            dir.path(),
            PanicsPast(with_snapshot_block(blocks(3))),
            Vec::new(),
            &options(),
            glue(grids.clone()),
            std::future::pending(),
            pending(),
            Some(log),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(*seen.lock().unwrap(), [START, START + 1, START + 2]);
    });
}

// History: snapshots written while the run goes on, the stop recorded when it ends itself, and a run that
// starts from the log.

/// The log directory `log_config` writes to.
fn log_dir(dir: &Path) -> std::path::PathBuf {
    dir.join("log")
}

/// A run over `blocks` from `start`, with the event log in `dir/log` and history snapshots every
/// `history_every` blocks. The shreds seal every block; the snapshot's block is `start`'s.
async fn run_with_history(
    dir: &Path,
    start: Start,
    blocks: Vec<Block>,
    history_every: u64,
) -> eyre::Result<RunReport> {
    let options = RunOptions {
        history_every,
        ..options()
    };
    run_with_history_as(dir, start, blocks, options, dir.join("run")).await
}

/// [`run_with_history`] with its options and the directory its reports go to given.
async fn run_with_history_as(
    dir: &Path,
    start: Start,
    blocks: Vec<Block>,
    options: RunOptions,
    out: std::path::PathBuf,
) -> eyre::Result<RunReport> {
    let shreds = shreds(&blocks);
    let source = VecSource {
        blocks: with_snapshot_block(blocks),
        latency: POLL,
    };
    let log = rise_log::spawn(log_config(dir)).unwrap();
    let paths = RunPaths {
        log: Some(log_dir(dir)),
        out,
        ..paths(dir)
    };
    let stop = tokio::time::sleep(Duration::from_secs(5));
    let grids = Grids::new(Err("no market was opened".to_owned()));
    run_started(
        &paths,
        start,
        source,
        shreds,
        &options,
        glue(grids.clone()),
        stop,
        pending(),
        Some(log),
    )
    .await
}

/// The start the indexer would choose from its own snapshot at `START - 1`, registering it as an anchor.
fn own_start_with_log(dir: &Path) -> Start {
    let snapshot = own_snapshot(dir);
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
    start_from(Some(&snapshot), Some(&log_dir(dir)))
}

/// The state in the history snapshot `file` of a log directory.
fn state_in(file: &Path) -> State {
    let raw = zstd::decode_all(&std::fs::read(file).unwrap()[..]).unwrap();
    rise_store::decode::<State>(&raw, &risex_state::reducer_version())
        .unwrap()
        .1
}

#[test]
fn a_run_writes_a_history_snapshot_at_each_multiple() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let start = own_start_with_log(dir.path());
        let report = run_with_history(dir.path(), start, blocks(6), 2)
            .await
            .unwrap();
        // Blocks 100 to 105: the multiples of 2 are 100, 102 and 104.
        assert_eq!(report.history_snapshots_written, 3);
        assert_eq!(report.history_snapshot_failures, 0);
        assert!(report.ok());
        let snapshots = rise_history::snapshots_dir(&log_dir(dir.path()));
        let mut names: Vec<_> = std::fs::read_dir(&snapshots)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["100.snap.zst", "102.snap.zst", "104.snap.zst"]);
        // Each is the state the log gives at its block: read them, then ask with no snapshot to start from.
        let held: Vec<_> = [100, 102, 104]
            .map(|n| state_in(&snapshots.join(format!("{n}.snap.zst"))))
            .into();
        std::fs::remove_dir_all(&snapshots).unwrap();
        let history = risex_dapp::history::open(&log_dir(dir.path())).unwrap();
        // With the snapshots gone the first replay starts from the anchor.
        assert_eq!(history.state_at(100, None).unwrap().from, START - 1);
        for (block, held) in [100, 102, 104].into_iter().zip(held) {
            let at = history.state_at(block, None).unwrap();
            assert_eq!(at.state, held, "block {block}");
        }
        assert_eq!(held_balance(&history, 104), tokens(25));
    });
}

fn held_balance(history: &risex_dapp::history::History, block: u64) -> I256 {
    history
        .state_at(block, None)
        .unwrap()
        .state
        .balance(TOKEN, 9)
}

#[test]
fn a_run_writes_no_history_snapshot_when_told_not_to_or_with_no_log() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let start = own_start_with_log(dir.path());
        let report = run_with_history(dir.path(), start, blocks(6), 0)
            .await
            .unwrap();
        assert_eq!(report.history_snapshots_written, 0);
        assert!(!rise_history::snapshots_dir(&log_dir(dir.path())).exists());
        // A history interval with no log directory is nothing to write to.
        let other = tempfile::tempdir().unwrap();
        let options = RunOptions {
            history_every: 1,
            ..options()
        };
        let report = run_with(
            other.path(),
            blocks(3),
            shreds(&blocks(3)),
            &options,
            &no_grids(),
        )
        .await
        .unwrap();
        assert_eq!(report.history_snapshots_written, 0);
        assert!(!other.path().join("snapshots").exists());
    });
}

#[test]
fn a_run_that_stops_itself_records_the_stop() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let start = own_start_with_log(dir.path());
        let report = run_with_history(dir.path(), start, blocks_with_an_error(), 0)
            .await
            .unwrap();
        let stopped = report.stopped_on.unwrap();
        assert_eq!(stopped.block, START + 1);
        let coverage = rise_history::Coverage::load(&log_dir(dir.path())).unwrap();
        let stops: Vec<_> = coverage
            .stops()
            .iter()
            .map(|s| (s.block, s.cause.clone()))
            .collect();
        assert_eq!(stops, [(START + 1, stopped.cause)]);
        // The block that stopped the run is in the log, and state ends before it.
        let history = risex_dapp::history::open(&log_dir(dir.path())).unwrap();
        assert_eq!(history.latest().unwrap().block, START);
    });
}

#[test]
fn a_run_that_does_not_stop_records_nothing() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let start = own_start_with_log(dir.path());
        run_with_history(dir.path(), start, blocks(3), 0)
            .await
            .unwrap();
        assert!(!log_dir(dir.path()).join("coverage.json").exists());
    });
}

/// What a run over the six blocks from `START` ends in, started from the snapshot before them.
async fn end_state_from_the_snapshot(dir: &Path) -> State {
    run_over(dir, blocks(6), shreds(&blocks(6))).await;
    rise_store::read::<State>(&dir.join("out.snap"), &risex_state::reducer_version())
        .unwrap()
        .1
}

#[test]
fn a_run_started_from_history_ends_equal_to_one_started_from_its_own_snapshot() {
    common::paused_test(|| async {
        let reference = tempfile::tempdir().unwrap();
        let expected = end_state_from_the_snapshot(reference.path()).await;

        // Three blocks with a log, then a second process with no snapshot of its own: it starts from the log.
        let dir = tempfile::tempdir().unwrap();
        let start = own_start_with_log(dir.path());
        run_with_history(dir.path(), start, blocks(3), 0)
            .await
            .unwrap();
        let from_log = start_from(None, Some(&log_dir(dir.path())));
        assert_eq!((from_log.header.block, from_log.replayed), (START + 2, 3));
        assert_eq!(from_log.header.block_hash, B256::repeat_byte(3));
        let report = run_with_history(dir.path(), from_log, blocks(6), 0)
            .await
            .unwrap();
        assert_eq!(report.start_block, START + 3);
        assert_eq!(report.end_block, START + 5);
        assert!(report.ok());
        let ended = rise_store::read::<State>(
            &dir.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap()
        .1;
        assert_eq!(ended, expected);
    });
}

/// With `--on-error continue` the run goes on past a cause, but state in history must end before it: the
/// replay of the log cannot see an unconfirmed grid or a log that does not decode.
#[test]
fn a_run_that_continues_past_an_error_still_records_the_stop_and_writes_no_history_after_it() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let start = own_start_with_log(dir.path());
        let options = RunOptions {
            history_every: 1,
            on_error: OnError::Continue,
            ..options()
        };
        // Block 100 is fine, block 101 has the error, and 102 and 103 follow it.
        let mut blocks = blocks_with_an_error();
        blocks.extend(self::blocks(4).split_off(2));
        let report =
            run_with_history_as(dir.path(), start, blocks, options, dir.path().join("run"))
                .await
                .unwrap();
        assert!(report.stopped_on.is_none());
        assert_eq!(report.blocks, 4);
        let coverage = rise_history::Coverage::load(&log_dir(dir.path())).unwrap();
        let stops: Vec<_> = coverage.stops().iter().map(|s| s.block).collect();
        assert_eq!(stops, [START + 1]);
        let snapshots = rise_history::snapshots_dir(&log_dir(dir.path()));
        let names: Vec<_> = std::fs::read_dir(&snapshots)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["100.snap.zst"]);
        assert_eq!(report.history_snapshots_written, 1);
    });
}

/// The stop is durable as soon as it is seen: a run that cannot write its reports afterwards still left it.
#[test]
fn the_stop_is_recorded_before_the_reports_are_written() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let start = own_start_with_log(dir.path());
        // `out` is a file, so creating it as a directory fails at the end of the run.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"").unwrap();
        let result = run_with_history_as(
            dir.path(),
            start,
            blocks_with_an_error(),
            options(),
            blocker.join("out"),
        )
        .await;
        assert!(result.is_err());
        let coverage = rise_history::Coverage::load(&log_dir(dir.path())).unwrap();
        let stops: Vec<_> = coverage.stops().iter().map(|s| s.block).collect();
        assert_eq!(stops, [START + 1]);
    });
}

// An `Upgraded` log of a proxy of ours is checked against the versions file (contracts v0.1.31 on).

const ORACLE: Address = Address::repeat_byte(4);
const STORK: Address = Address::repeat_byte(5);
/// The oracle's v0.1.31 implementation, which the versions file of [`upgrade_options`] lists.
const ORACLE_V0_1_31: Address =
    alloy::primitives::address!("299f9eaf750cffeac8b19b177fd68b4c90398d1e");

/// A transaction whose one log is the ERC-1967 `Upgraded(implementation)` of `proxy`.
fn upgraded(proxy: Address, implementation: Address) -> TxLogs {
    use alloy::sol_types::SolEvent;
    TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(0x66),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log {
            address: proxy,
            data: risex_abi::RisexEvents::Upgraded { implementation }.encode_log_data(),
        }],
    }
}

/// [`glue`] with the oracle and Stork tracked, and a versions file that lists the oracle's v0.1.31
/// implementation and one for Stork.
fn upgrade_glue(grids: Grids) -> RisexGlue<Grids> {
    let tracked = risex_config::Emitters::parse(&format!(
        "chain_id = 4153\n[emitters]\ncollateral_manager = \"{CM}\"\nperps_manager = \"{}\"\n\
         oracle = \"{ORACLE}\"\nstork = \"{STORK}\"",
        common::PM
    ))
    .unwrap();
    let versions = risex_config::Versions::parse(
        &format!(
            "[[version]]\nfrom = 0\ncontracts = \"v0.1.31\"\nreducer = true\n\
             [version.implementations]\noracle = [\"{ORACLE_V0_1_31}\"]\nstork = [\"{}\"]\n",
            Address::repeat_byte(0x55)
        ),
        &tracked,
    )
    .unwrap();
    RisexGlue::new(grids, tracked, versions)
}

/// Runs two blocks, the second holding `tx` alone.
async fn run_with_upgrade(dir: &Path, tx: TxLogs) -> RunReport {
    run_with_upgrade_under(dir, tx, &options()).await
}

/// [`run_with_upgrade`] under `options`.
async fn run_with_upgrade_under(dir: &Path, tx: TxLogs, options: &RunOptions) -> RunReport {
    let mut blocks = blocks(2);
    blocks[1].txs = vec![tx];
    let grids = Grids::new(Err("no market was opened".to_owned()));
    run_with_glue(
        dir,
        blocks.clone(),
        shreds(&blocks),
        options,
        upgrade_glue(grids),
    )
    .await
    .unwrap()
}

#[test]
fn unknown_implementation_is_a_cause() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let unknown = Address::with_last_byte(1);
        let report = run_with_upgrade(dir.path(), upgraded(ORACLE, unknown)).await;
        let stopped = report.stopped_on.clone().unwrap();
        assert_eq!(
            (stopped.block, stopped.tx_index, stopped.tx_hash),
            (START + 1, 0, B256::repeat_byte(0x66))
        );
        assert_eq!(
            stopped.cause,
            format!(
                "contracts upgraded at block {}: oracle now runs {unknown}, which config/versions.toml does not list",
                START + 1
            )
        );
        assert_eq!(report.exit_code(), 2);
        assert!(!dir.path().join("out.snap").exists());
    });
}

/// Under `--on-error continue` the upgrade is gone past, not stopped on: the state is condemned and no snapshot is
/// written, so the run is not proved. The report names the block and the transaction, for the one who reads
/// only it (no reducer error comes with this cause).
#[test]
fn unknown_implementation_gone_past_is_not_proved() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let options = RunOptions {
            on_error: OnError::Continue,
            ..options()
        };
        let unknown = Address::with_last_byte(1);
        let report = run_with_upgrade_under(dir.path(), upgraded(ORACLE, unknown), &options).await;
        assert_eq!(report.stopped_on, None);
        assert_eq!(report.reducer_errors, 0);
        assert_eq!(report.condemned, Some((START + 1, 0)));
        assert!(!report.ok());
        assert_eq!(report.exit_code(), 1);
        assert!(!dir.path().join("out.snap").exists());
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["condemned"], serde_json::json!([START + 1, 0]));
    });
}

#[test]
fn known_upgrade_is_not_a_cause() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let report = run_with_upgrade(dir.path(), upgraded(ORACLE, ORACLE_V0_1_31)).await;
        assert_eq!(report.stopped_on, None);
        assert!(report.ok());
    });
}

#[test]
fn unknown_upgrade_of_stork_is_a_cause() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let report = run_with_upgrade(dir.path(), upgraded(STORK, ORACLE_V0_1_31)).await;
        let stopped = report.stopped_on.unwrap();
        assert!(
            stopped.cause.starts_with(&format!(
                "contracts upgraded at block {}: stork now runs",
                START + 1
            )),
            "{}",
            stopped.cause
        );
    });
}

/// An `Upgraded` of a contract the run does not track is not its business.
#[test]
fn upgrade_of_an_untracked_contract_is_not_a_cause() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let report = run_with_upgrade(
            dir.path(),
            upgraded(Address::repeat_byte(0x99), Address::ZERO),
        )
        .await;
        assert_eq!(report.stopped_on, None);
    });
}
