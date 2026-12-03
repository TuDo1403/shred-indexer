//! The liquidatable monitor inside the run: changes reach the consumer, a full queue costs the loop nothing,
//! a rollback and a pending error leave the units equal to a fresh start, and without the flag nothing changes.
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
    ALICE, CM, POLL, RunReport, SNAPSHOT_HASH, START, TOKEN, VecSource, deposit, glue, lines,
    monitor_options, paths, risk, shreds, start_from, with_snapshot_block,
};
use rise_engine::run::{OnError, RunOptions};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::WithdrawnCollateral;
use risex_indexer::glue::NodeReads;
use risex_indexer::monitor::MonitorOptions;
use risex_state::state::State;

const BOB: Address = Address::repeat_byte(0xbb);

/// Alice (user 9) and Bob (user 10), and a token with 6 decimals.
fn state() -> State {
    let mut state = common::state();
    state.register(BOB, 10);
    state
}

fn logs(seed: u8, tx_index: u32, data: alloy::primitives::LogData) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(seed),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log { address: CM, data }],
    }
}

/// Bob withdraws more than he has: his Cross balance is negative with no margin to cover it.
fn withdrawal(seed: u8, sender: Address) -> TxLogs {
    let event = WithdrawnCollateral {
        sender,
        to: sender,
        token: TOKEN,
        amount: U256::from(3_000_000),
    };
    logs(seed, 0, event.encode_log_data())
}

/// Block 100 deposits to Alice; each later block withdraws from a user that has nothing, one more each.
fn blocks(count: u8) -> Vec<Block> {
    (0..count)
        .map(|i| Block {
            parent_hash: None,
            number: START + u64::from(i),
            hash: B256::repeat_byte(i + 1),
            timestamp: 1_000 + u64::from(i),
            txs: vec![if i == 0 {
                deposit(1, ALICE)
            } else {
                withdrawal(i + 1, if i % 2 == 1 { BOB } else { ALICE })
            }],
        })
        .collect()
}

struct NoGrids;

impl NodeReads for NoGrids {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no market was opened"))
    }
}

/// What a run here is given: its options, and the monitor's.
struct Setup {
    run: RunOptions,
    monitor: Option<MonitorOptions>,
    /// Told when the run is told to stop: a test that holds the consumer lets it go then.
    on_stop: Option<Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>>,
}

const fn options(monitor: Option<MonitorOptions>) -> Setup {
    Setup {
        run: RunOptions {
            on_error: OnError::Continue,
            ..common::options()
        },
        monitor,
        on_stop: None,
    }
}

fn monitor(dir: &Path) -> MonitorOptions {
    MonitorOptions {
        queue: 64,
        shard_queue: 1_024,
        out: Some(dir.join("changes.jsonl")),
        ..monitor_options()
    }
}

/// Runs over `blocks` with `shreds` delivered up front, stopped after five seconds of virtual time.
async fn run_over(
    dir: &Path,
    blocks: Vec<Block>,
    shreds: Vec<rise_source::shred::Shred>,
    options: &Setup,
) -> RunReport {
    let snapshot = dir.join("in.snap");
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
    let source = VecSource {
        blocks: with_snapshot_block(blocks),
        latency: POLL,
    };
    common::run_started(
        &paths(dir),
        start,
        source,
        shreds,
        &options.run,
        glue(NoGrids)
            .with_monitor(options.monitor.clone())
            .with_effects(Some(dir.to_path_buf())),
        {
            let on_stop = options.on_stop.clone();
            let changes = dir.join("changes.jsonl");
            async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if let Some(release) = on_stop.and_then(|cell| cell.lock().unwrap().take()) {
                    let _ = release.send(());
                    // The end of the run waits two seconds of the wall clock for room in the consumer's queue, and a
                    // loaded machine may start the consumer late: it has written once it is running and holds nothing
                    // (the file is empty until then), so its start is waited for here and not in that bound.
                    for _ in 0..1_000 {
                        if std::fs::metadata(&changes).is_ok_and(|meta| meta.len() > 0) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        },
        pending(),
        None,
    )
    .await
    .unwrap()
}

/// How many units a full pass of the state the run ended with finds that are not healthy.
fn unhealthy_in(dir: &Path) -> u64 {
    let (_, state) =
        rise_store::read::<State>(&dir.join("out.snap"), &risex_state::reducer_version()).unwrap();
    risex_views::unhealthy(&risex_views::sweep(&state)).len() as u64
}

#[test]
fn changes_reach_the_consumer_with_their_position() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(3);
        let report = run_over(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(Some(monitor(dir.path()))),
        )
        .await;
        // The report's JSON keeps the host's section as `monitor`, where `scripts/live-compare.sh` reads it.
        assert!(serde_json::to_value(&report).unwrap()["monitor"]["flushes"].is_u64());
        let monitor = report.host.unwrap();
        let risk = risk(&monitor);
        assert!(report.states_equal);
        // Bob (block 101) and Alice (block 102, after her deposit of 5 and a withdrawal of 3: healthy) ...
        let changes: Vec<_> = lines(dir.path())
            .into_iter()
            .filter(|line| line.get("verdict").is_some() && line.get("full").is_none())
            .collect();
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0]["user"], 10);
        assert_eq!(changes[0]["verdict"], "Closeout");
        assert_eq!(changes[0]["block"], START + 1);
        assert_eq!(risk.units_now, 1);
        assert_eq!(risk.units_now, unhealthy_in(dir.path()));
        assert_eq!(monitor.consumed.rows, 1);
        assert_eq!(monitor.queue_overflows, 0);
        // Every pending transaction was detected on; the time from a shred is taken only once the run is
        // sealing from shreds, which it has not started to do in a run this short.
        assert_eq!(monitor.detect.count, 3);
        // The risk plugin raises no intent and no alert, so a run with effects on writes neither file.
        assert!(!dir.path().join("intents.jsonl").exists());
        assert!(!dir.path().join("alerts.jsonl").exists());
    });
}

#[test]
fn a_full_queue_does_not_stop_the_loop_and_the_consumer_is_owed_the_full_set() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(8);
        let hold = Arc::new(Mutex::new(()));
        let consumer = MonitorOptions {
            queue: 1,
            hold: Some(hold.clone()),
            ..monitor(dir.path())
        };
        // The consumer is released when the run is told to stop, by when every block was applied and the queue
        // has overflowed (the clock is paused: the stop comes when nothing else is left to do), so that the end of
        // the run can hand it the full set and join it.
        let (locked, wait) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = hold.clone();
        let release = std::thread::spawn(move || {
            let held = holder.lock().unwrap();
            locked.send(()).unwrap();
            let _ = release_rx.recv();
            drop(held);
        });
        wait.recv().unwrap();
        let mut setup = options(Some(consumer));
        setup.on_stop = Some(Arc::new(Mutex::new(Some(release_tx))));
        let report = run_over(dir.path(), blocks.clone(), shreds(&blocks), &setup).await;
        release.join().unwrap();
        // The loop applied every block, and pending equals sealed.
        assert_eq!(report.end_block, START + 7);
        assert!(report.states_equal);
        let monitor = report.host.unwrap();
        let risk = risk(&monitor);
        assert!(monitor.queue_overflows > 0, "the queue never filled");
        // What was dropped is made up by a full set, the last one after every change.
        assert!(monitor.consumed.fulls >= 2, "{:?}", monitor.consumed);
        assert_eq!(risk.units_now, unhealthy_in(dir.path()));
        let lines = lines(dir.path());
        // The file may end in more than one full set: a consumer that took the first late leaves the queue full once more
        // before it, and each full set is at its own transaction. The last is the trailing lines that are `full` and at the
        // last line's position. A worker with no unit left has a line of its own (`full` and no verdict), and a market
        // with no book has one: they are not units.
        let end = lines.last().unwrap();
        let last_full: Vec<_> = lines
            .iter()
            .rev()
            .take_while(|line| {
                line.get("full").is_some()
                    && line["block"] == end["block"]
                    && line["tx"] == end["tx"]
            })
            .filter(|line| line.get("verdict").is_some())
            .collect();
        assert_eq!(last_full.len() as u64, risk.units_now);
    });
}

#[test]
fn a_rollback_is_followed_by_units_equal_to_a_fresh_start() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(3);
        // The shred of block 101 carries a withdrawal by Alice where the sealed block has Bob's.
        let mut corrupt = blocks.clone();
        corrupt[1].txs = vec![withdrawal(7, ALICE)];
        let report = run_over(
            dir.path(),
            blocks,
            shreds(&corrupt),
            &options(Some(monitor(dir.path()))),
        )
        .await;
        assert_eq!(report.stats.rollbacks, 1);
        assert!(report.states_equal);
        let monitor = report.host.unwrap();
        let risk = risk(&monitor);
        assert!(monitor.rollbacks_republished >= 1);
        assert_eq!(risk.units_now, unhealthy_in(dir.path()));
        assert_eq!(risk.units_now, 1);
    });
}

#[test]
fn a_pending_error_is_suspect_and_no_seal_clears_it_when_the_run_goes_on() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        // A third block: the run goes on past the error (`--on-error continue`), so no seal ends the doubt.
        let mut blocks = blocks(3);
        // A deposit to an account the registry does not know: pending and sealed fail on it alike.
        blocks[1].txs = vec![deposit(9, Address::repeat_byte(0xcc))];
        let report = run_over(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(Some(monitor(dir.path()))),
        )
        .await;
        assert!(report.pending_errors >= 1);
        let monitor = report.host.unwrap();
        assert_eq!(monitor.suspect_periods, 1);
        let doubts: Vec<_> = lines(dir.path())
            .into_iter()
            .filter_map(|line| line.get("suspect").cloned())
            .collect();
        assert_eq!(doubts.len(), 1, "{doubts:?}");
        assert_eq!(doubts[0]["block"], START + 1);
    });
}

#[test]
fn without_the_flag_nothing_changes() {
    common::paused_test(|| async {
        let (plain, monitored) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let blocks = blocks(4);
        let off = run_over(
            plain.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(None),
        )
        .await;
        let on = run_over(
            monitored.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(Some(monitor(monitored.path()))),
        )
        .await;
        assert!(off.host.is_none());
        assert_eq!(off.blocks, on.blocks);
        assert_eq!(off.stats, on.stats);
        assert_eq!(off.reducer_errors, on.reducer_errors);
        assert_eq!(off.states_equal, on.states_equal);
        let (_, a) = rise_store::read::<State>(
            &plain.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        let (_, b) = rise_store::read::<State>(
            &monitored.path().join("out.snap"),
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert_eq!(a, b);
    });
}

/// [`monitor`] with batches of up to 32 transactions.
fn batched(dir: &Path) -> MonitorOptions {
    MonitorOptions {
        batch: 32,
        ..monitor(dir)
    }
}

#[test]
fn a_batched_run_reports_what_a_run_of_one_does() {
    common::paused_test(|| async {
        let blocks = blocks(8);
        let mut units = Vec::new();
        for options_of in [monitor, batched] {
            let dir = tempfile::tempdir().unwrap();
            let report = run_over(
                dir.path(),
                blocks.clone(),
                shreds(&blocks),
                &options(Some(options_of(dir.path()))),
            )
            .await;
            assert!(report.states_equal);
            let monitor = report.host.unwrap();
            let risk = risk(&monitor);
            assert_eq!(risk.units_now, unhealthy_in(dir.path()));
            units.push((risk.units_now, monitor.consumed.rows));
            assert!(monitor.flushes > 0 && monitor.flushes <= 8);
        }
        assert_eq!(units[0], units[1]);
    });
}

#[test]
fn a_rollback_with_a_batched_monitor_leaves_units_equal_to_a_fresh_start() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(3);
        let mut corrupt = blocks.clone();
        corrupt[1].txs = vec![withdrawal(7, ALICE)];
        let report = run_over(
            dir.path(),
            blocks,
            shreds(&corrupt),
            &options(Some(batched(dir.path()))),
        )
        .await;
        assert_eq!(report.stats.rollbacks, 1);
        assert!(report.states_equal);
        let monitor = report.host.unwrap();
        let risk = risk(&monitor);
        assert!(monitor.rollbacks_republished >= 1);
        assert_eq!(risk.units_now, unhealthy_in(dir.path()));
        assert_eq!(risk.units_now, 1);
    });
}

#[test]
fn a_pending_error_is_suspect_and_no_seal_clears_it_when_the_run_goes_on_batched() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        // A third block: the run goes on past the error (`--on-error continue`), so no seal ends the doubt.
        let mut blocks = blocks(3);
        blocks[1].txs = vec![deposit(9, Address::repeat_byte(0xcc))];
        let report = run_over(
            dir.path(),
            blocks.clone(),
            shreds(&blocks),
            &options(Some(batched(dir.path()))),
        )
        .await;
        let monitor = report.host.unwrap();
        assert_eq!(monitor.suspect_periods, 1);
        let doubts: Vec<_> = lines(dir.path())
            .into_iter()
            .filter_map(|line| line.get("suspect").cloned())
            .collect();
        assert_eq!(doubts.len(), 1, "{doubts:?}");
        assert_eq!(doubts[0]["block"], START + 1);
    });
}

/// Block 101 of [`blocks`] with three withdrawals, delivered as one shred: three transactions that no
/// receipt separates, which is what a batch is for.
fn one_shred_of_three() -> (Vec<Block>, Vec<rise_source::shred::Shred>) {
    let mut blocks = blocks(3);
    blocks[1].txs = (0..3)
        .map(|i| TxLogs {
            tx_index: i,
            ..withdrawal(20 + i as u8, BOB)
        })
        .collect();
    let mut shreds = shreds(&blocks);
    // Block 100 has one shred; block 101's three follow it.
    let rest = shreds.split_off(2);
    let mut merged = shreds.pop().unwrap();
    for shred in rest.iter().take(2) {
        merged.transactions.extend(shred.transactions.clone());
    }
    shreds.push(merged);
    shreds.extend(rest.into_iter().skip(2));
    (blocks, shreds)
}

#[test]
fn the_transactions_of_one_shred_are_one_batch() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let (blocks, shreds) = one_shred_of_three();
        let report = run_over(
            dir.path(),
            blocks,
            shreds,
            &options(Some(batched(dir.path()))),
        )
        .await;
        assert!(report.states_equal);
        let monitor = report.host.unwrap();
        let risk = risk(&monitor);
        assert_eq!(monitor.max_batch, 3, "{monitor:?}");
        assert!(monitor.flushes < monitor.detect.count, "{monitor:?}");
        assert_eq!(risk.units_now, unhealthy_in(dir.path()));
    });
}

/// After a rollback pending keeps reporting what it touches: Alice's overdraft in the last block is seen.
#[test]
fn the_monitor_still_sees_changes_after_a_rollback() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let blocks = blocks(5);
        let mut corrupt = blocks.clone();
        corrupt[1].txs = vec![withdrawal(7, ALICE)];
        let report = run_over(
            dir.path(),
            blocks,
            shreds(&corrupt),
            &options(Some(monitor(dir.path()))),
        )
        .await;
        assert_eq!(report.stats.rollbacks, 1);
        assert!(report.states_equal);
        let monitor = report.host.unwrap();
        let risk = risk(&monitor);
        // Bob and, from the block after the rollback, Alice.
        assert_eq!(risk.units_now, 2);
        assert_eq!(risk.units_now, unhealthy_in(dir.path()));
    });
}
