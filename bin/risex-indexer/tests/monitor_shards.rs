//! The monitor's shards on threads: the same units for any number of shards, a shard that cannot keep up is
//! reset and equals a fresh start, and the loop never waits for one.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    path::Path,
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

use common::{after_tx, monitor_options, start_monitor, units};
use rise_engine::host::{Host, HostReport};
use rise_plugin::At;
use rise_plugin::{Keys, Plugin, Route};
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_risk::Risk;
use risex_risk::Unit;
use risex_state::state::State;
use risex_testkit::{reference_units, scale_mark};

/// The replay fixture's state before its first block, and its first `blocks` blocks.
fn fixture(blocks: usize) -> (Risex, Vec<rise_source::Block>) {
    let (state, blocks) = risex_testkit::replay_fixture(blocks);
    (Risex::new(state), blocks)
}

type Monitor = Host<Risex>;

fn options(shards: usize) -> MonitorOptions {
    MonitorOptions {
        shards,
        shard_queue: 4_096,
        ..monitor_options()
    }
}

/// Applies one block's transactions, publishing each, and the seal.
fn apply_block(state: &mut Risex, monitor: &mut Monitor, block: &rise_source::Block) {
    state.state.begin_block(block.timestamp);
    for tx in &block.txs {
        let report = state.state.apply_tx(&tx.logs);
        state.state.opened_markets();
        state.state.take_inexact();
        let at = At {
            block: block.number,
            tx: tx.tx_index,
        };
        monitor.note_tx(state, tx, !report.is_clean(), at, Some(Instant::now()));
        monitor.flush(state);
    }
    let at = At {
        block: block.number,
        tx: 0,
    };
    monitor.time_moved(state, at, block.timestamp);
    monitor.sealed(state, block.number);
}

#[test]
fn one_four_and_sixteen_shards_give_the_same_units() {
    let (start, blocks) = fixture(17);
    let largest = start
        .state
        .markets()
        .max_by_key(|(_, market)| market.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let mut states: Vec<Risex> = [1, 4, 16].iter().map(|_| start.clone()).collect();
    let mut monitors: Vec<Monitor> = [1, 4, 16]
        .iter()
        .zip(&mut states)
        .map(|(&shards, state)| start_monitor(&options(shards), state).unwrap())
        .collect();
    let mut percent = 100;
    let mut seen = std::collections::BTreeSet::new();
    for (b, block) in blocks.iter().enumerate() {
        for (state, monitor) in states.iter_mut().zip(&mut monitors) {
            apply_block(state, monitor, block);
        }
        if b % 8 == 7 {
            let target = [90u64, 75, 100][b / 8];
            for (state, monitor) in states.iter_mut().zip(&mut monitors) {
                scale_mark(&mut state.state, largest, target, percent);
                after_tx(
                    monitor,
                    state,
                    false,
                    At {
                        block: block.number,
                        tx: 99,
                    },
                    None,
                );
            }
            percent = target;
        }
        // Joined at the block boundary: every shard has taken what was sent.
        let units: Vec<Vec<Unit>> = monitors.iter_mut().map(units).collect();
        assert_eq!(units[0], units[1], "four shards, block {b}");
        assert_eq!(units[0], units[2], "sixteen shards, block {b}");
        seen.extend(units[0].iter().map(|&(user, market, _)| (user, market)));
    }
    assert_eq!(
        units(&mut monitors[2]),
        reference_units(&states[2].state, false)
    );
    assert!(
        seen.len() >= 3,
        "no unit ever crossed the line: the test proves little"
    );
    for (monitor, shards) in monitors.into_iter().zip([1, 4, 16]) {
        let report = monitor.finish();
        // At most one verdict for each transaction that came by a shred, whatever the number of shards: a
        // flush that gave no shard an update has none.
        assert!(report.shred_to_verdict.count > 0, "{shards}");
        assert!(report.shred_to_verdict.count <= report.shred_to_detected.count);
        assert_eq!((report.queue_overflows, report.shard_overflows), (0, 0));
        assert_eq!(report.shard_resets, 0);
    }
}

#[test]
fn a_shard_that_fell_behind_is_reset_and_equals_a_fresh_start() {
    let (mut state, blocks) = fixture(9);
    let hold = Arc::new(Mutex::new(()));
    let (locked, wait) = std::sync::mpsc::channel();
    let holder = Arc::clone(&hold);
    let release = std::thread::spawn(move || {
        let held = holder.lock().unwrap();
        locked.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        drop(held);
    });
    wait.recv().unwrap();
    let mut monitor = start_monitor(
        &MonitorOptions {
            shard_queue: 8,
            batch: 1,
            shard_hold: Some((Arc::clone(&hold), None)),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    // The shards are held: their queues fill, and the loop goes on.
    for block in &blocks[..5] {
        apply_block(&mut state, &mut monitor, block);
    }
    release.join().unwrap();
    // They are free again: the next transactions find room, and the shards are told to start over. A shard
    // that has no room is retried at a block's seal after a backoff that doubles from 50 ms, so the retry
    // that follows the 400 ms hold may be up to 400 ms away: each block waits longer than that, or a slow
    // runner reaches the end before any retry.
    for block in &blocks[5..] {
        apply_block(&mut state, &mut monitor, block);
        std::thread::sleep(Duration::from_millis(450));
    }
    assert_eq!(units(&mut monitor), reference_units(&state.state, false));
    let report = monitor.finish();
    assert!(report.shard_overflows > 0, "no queue ever filled");
    assert!(report.shard_resets > 0, "{report:?}");
}

#[test]
fn the_loop_does_not_wait_for_a_stopped_shard() {
    let (mut state, blocks) = fixture(6);
    let hold = Arc::new(Mutex::new(()));
    let guard = hold.lock().unwrap();
    let mut monitor = start_monitor(
        &MonitorOptions {
            shard_queue: 4,
            batch: 1,
            shard_hold: Some((Arc::clone(&hold), None)),
            ..options(4)
        },
        &mut state,
    )
    .unwrap();
    let began = Instant::now();
    for block in &blocks {
        apply_block(&mut state, &mut monitor, block);
    }
    // Every shard is stopped, yet the loop got through six blocks without waiting for any of them.
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "{:?}",
        began.elapsed()
    );
    drop(guard);
    let report = monitor.finish();
    assert!(report.shard_overflows > 0);
}

/// Two shard threads held for `hold` while one transaction is noted and flushed: the report of the run.
fn run_held(hold: Duration) -> HostReport {
    let (mut state, blocks) = fixture(1);
    let lock = Arc::new(Mutex::new(()));
    let guard = lock.lock().unwrap();
    let mut monitor = start_monitor(
        &MonitorOptions {
            shard_hold: Some((Arc::clone(&lock), None)),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    let block = &blocks[0];
    state.state.begin_block(block.timestamp);
    let tx = &block.txs[0];
    state.state.apply_tx(&tx.logs);
    let at = At {
        block: block.number,
        tx: tx.tx_index,
    };
    monitor.note_tx(&mut state, tx, false, at, Some(Instant::now()));
    monitor.flush(&state);
    std::thread::sleep(hold);
    drop(guard);
    monitor.finish()
}

#[test]
fn a_verdict_is_stamped_when_the_shard_has_checked_not_when_it_was_queued() {
    let report = run_held(Duration::from_millis(50));
    assert!(report.shred_to_detected.p50_us < 50_000, "{report:?}");
    assert!(report.shred_to_verdict.p50_us >= 50_000, "{report:?}");
    // One verdict for the flush, taken at the slower of its shards.
    assert_eq!(report.shred_to_verdict.count, 1);
    assert!(report.check.count >= 1 && report.publish.count == 1);
}

fn note(state: &mut Risex, monitor: &mut Monitor, block: &rise_source::Block, tx: usize) {
    let tx = &block.txs[tx];
    let report = state.state.apply_tx(&tx.logs);
    state.state.opened_markets();
    state.state.take_inexact();
    let at = At {
        block: block.number,
        tx: tx.tx_index,
    };
    monitor.note_tx(state, tx, !report.is_clean(), at, Some(Instant::now()));
}

/// For each transaction of the block, which of two shards its flush gives updates: a second publisher over
/// a copy of the state says.
fn shards_with_updates(state: &State, block: &rise_source::Block) -> Vec<[bool; 2]> {
    let mut twin = state.clone();
    twin.report_touched(true);
    let (mut publisher, _) = risex_testkit::publish::started(&twin);
    twin.begin_block(block.timestamp);
    let mut sent_items = Vec::new();
    block
        .txs
        .iter()
        .map(|tx| {
            twin.apply_tx(&tx.logs);
            twin.opened_markets();
            twin.take_inexact();
            publisher.note_touched(&twin.take_touched(), block.number);
            let mut sent = [false; 2];
            sent_items.clear();
            publisher.flush(&twin, &mut sent_items);
            for item in &sent_items {
                match <Risk as Plugin<Risex>>::route(item) {
                    Route::To(key) => sent[Keys::worker_of(key, 2, 1) as usize] = true,
                    Route::All => sent = [true; 2],
                }
            }
            sent
        })
        .collect()
}

/// Two shard threads, one of them held for `hold` while one transaction is flushed: the report of the run, and
/// how many flushes had updates and how many shard commits had updates. The held shard is the one the flush
/// gives nothing when `one_shard`, else a shard it gives updates.
fn run_with_one_shard_held(one_shard: bool, hold: Duration) -> (HostReport, usize, usize) {
    let (mut state, blocks) = fixture(1);
    let block = &blocks[0];
    let sent = shards_with_updates(&state.state, block);
    let target = sent
        .iter()
        .position(|s| {
            if one_shard {
                s[0] != s[1]
            } else {
                s[0] && s[1]
            }
        })
        .expect("no such flush in the fixture: the test proves nothing");
    let held = if one_shard && sent[target][0] {
        1
    } else if one_shard {
        0
    } else {
        1
    };
    let lock = Arc::new(Mutex::new(()));
    let mut monitor = start_monitor(
        &MonitorOptions {
            shard_hold: Some((Arc::clone(&lock), Some(held))),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    state.state.begin_block(block.timestamp);
    for index in 0..target {
        note(&mut state, &mut monitor, block, index);
    }
    // Every shard has taken what was sent: only the flush of the target meets the held shard.
    units(&mut monitor);
    let guard = lock.lock().unwrap();
    note(&mut state, &mut monitor, block, target);
    std::thread::sleep(hold);
    drop(guard);
    let report = monitor.finish();
    let flushes = sent[..=target].iter().filter(|s| s[0] || s[1]).count();
    let commits = sent[..=target].iter().flatten().filter(|&&s| s).count();
    (report, flushes, commits)
}

#[test]
fn a_verdict_waits_only_for_the_shards_that_had_updates() {
    let hold = Duration::from_millis(400);
    let (report, flushes, commits) = run_with_one_shard_held(true, hold);
    // The flush gave the held shard nothing: its verdict is the other shard's, taken at once.
    assert!(report.shred_to_verdict.max_us < 200_000, "{report:?}");
    // One verdict per flush, and a check only for a commit that had updates.
    assert_eq!(report.shred_to_verdict.count as usize, flushes);
    assert_eq!(report.check.count as usize, commits);
}

#[test]
fn a_verdict_is_the_slowest_shard_that_had_updates() {
    let hold = Duration::from_millis(400);
    let (report, flushes, commits) = run_with_one_shard_held(false, hold);
    assert!(report.shred_to_verdict.max_us >= 400_000, "{report:?}");
    assert_eq!(report.shred_to_verdict.count as usize, flushes);
    assert_eq!(report.check.count as usize, commits);
}

const fn block_end(block: &rise_source::Block) -> At {
    At {
        block: block.number,
        tx: 0,
    }
}

/// Shard 0 is held while four blocks overflow its queue and one transaction has a reducer error, so the
/// doubt is dropped for it; then it is freed and driven until it was rebuilt. The block after the error is
/// never sealed, so the doubt stands. Returns the monitor, its state and the file the consumer wrote.
fn rebuilt_during_a_doubt(
    dir: &Path,
) -> (Monitor, Risex, std::path::PathBuf, Vec<rise_source::Block>) {
    let (mut state, blocks) = fixture(10);
    let lock = Arc::new(Mutex::new(()));
    let guard = lock.lock().unwrap();
    let out = dir.join("changes.jsonl");
    let mut monitor = start_monitor(
        &MonitorOptions {
            shard_queue: 64,
            out: Some(out.clone()),
            shard_hold: Some((Arc::clone(&lock), Some(0))),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    // The free shard is given time to drain after each transaction, so that only the held one overflows.
    for block in &blocks[..4] {
        state.state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.state.apply_tx(&tx.logs);
            state.state.opened_markets();
            state.state.take_inexact();
            let at = At {
                block: block.number,
                tx: tx.tx_index,
            };
            monitor.note_tx(&mut state, tx, false, at, None);
            monitor.flush(&state);
            std::thread::sleep(Duration::from_millis(2));
        }
        monitor.time_moved(&state, block_end(block), block.timestamp);
    }
    let block = &blocks[4];
    state.state.begin_block(block.timestamp);
    let tx = &block.txs[0];
    state.state.apply_tx(&tx.logs);
    state.state.opened_markets();
    state.state.take_inexact();
    let at = At {
        block: block.number,
        tx: tx.tx_index,
    };
    monitor.note_tx(&mut state, tx, true, at, None);
    monitor.flush(&state);
    drop(guard);
    // Each flush waits longer than the retry backoff, or a slow runner reaches the end before any retry.
    for block in &blocks[5..] {
        state.state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.state.apply_tx(&tx.logs);
            state.state.opened_markets();
            state.state.take_inexact();
            let at = At {
                block: block.number,
                tx: tx.tx_index,
            };
            monitor.note_tx(&mut state, tx, false, at, None);
            monitor.flush(&state);
        }
        monitor.time_moved(&state, block_end(block), block.timestamp);
        std::thread::sleep(Duration::from_millis(450));
    }
    (monitor, state, out, blocks)
}

/// The doubt lines the consumer wrote, in order: `true` for a doubt, `false` for none.
fn doubts(out: &Path) -> Vec<bool> {
    std::fs::read_to_string(out)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|line| line.get("suspect").map(|doubt| !doubt.is_null()))
        .collect()
}

#[test]
fn a_shard_rebuilt_during_a_doubt_still_reports_it() {
    let dir = tempfile::tempdir().unwrap();
    let (monitor, _state, out, _) = rebuilt_during_a_doubt(dir.path());
    let report = monitor.finish();
    assert!(report.shard_resets >= 1, "{report:?}");
    // The doubt began and nothing put it right: the last word is a doubt.
    assert_eq!(doubts(&out).last(), Some(&true), "{:?}", doubts(&out));
}

#[test]
fn a_rollback_after_the_rebuild_ends_the_doubt_for_both_shards() {
    let dir = tempfile::tempdir().unwrap();
    let (mut monitor, state, out, blocks) = rebuilt_during_a_doubt(dir.path());
    let at = At {
        block: blocks[9].number,
        tx: 0,
    };
    monitor.rolled_back(&state, at);
    // A fresh monitor over the same state is the reference: what a shard rebuilt in a doubt must equal.
    let mut copy = state.clone();
    let mut fresh = start_monitor(&options(2), &mut copy).unwrap();
    let reference = units(&mut fresh);
    // A shard still behind is rebuilt at the next call after its backoff (at most two seconds): call until
    // the units are the reference and the doubt is over, up to a bound far above the backoff, not for a
    // fixed time.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut now = units(&mut monitor);
    while (now != reference || doubts(&out).last() != Some(&false)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        monitor.time_moved(&state, at, blocks[9].timestamp);
        now = units(&mut monitor);
    }
    assert!(now == reference, "units differ from a fresh start");
    fresh.finish();
    let report = monitor.finish();
    assert!(report.shard_resets >= 1, "{report:?}");
    assert_eq!(doubts(&out).last(), Some(&false), "{:?}", doubts(&out));
}

#[test]
fn a_rollback_in_a_condemned_run_ends_no_doubt_even_for_a_shard_it_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let (mut monitor, state, out, blocks) = rebuilt_during_a_doubt(dir.path());
    // The run went on past the cause of the doubt: the rollback restores a state it spoiled.
    let cause = At {
        block: blocks[4].number,
        tx: blocks[4].txs[0].tx_index,
    };
    monitor.condemned(&state, cause);
    let (told, periods) = (doubts(&out), monitor.live().suspect_periods.load(Relaxed));
    assert_eq!(told.last(), Some(&true), "{told:?}");
    let at = At {
        block: blocks[9].number,
        tx: 0,
    };
    // The rebuild this test is about is one made after this point, not one the doubt's setup already made.
    let resets_before = resets(&monitor.live());
    monitor.rolled_back(&state, at);
    // A shard still behind is rebuilt at the next call after its backoff: wait that out.
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(450));
        monitor.time_moved(&state, at, blocks[9].timestamp);
    }
    let live = monitor.live();
    let report = monitor.finish();
    assert!(report.shard_resets > resets_before, "{report:?}");
    // Nothing is told of the doubt after the rollback: it did not end, and it did not begin again.
    assert_eq!(doubts(&out), told, "the doubt lines after the rollback");
    assert_eq!(live.suspect_periods.load(Relaxed), periods);
}

/// How many times a shard that had fallen behind was rebuilt, so far.
fn resets(live: &rise_engine::live::Live) -> u64 {
    let drops = live.drops.lock().unwrap();
    drops.values().map(|d| d.shard_resets.load(Relaxed)).sum()
}

/// A lock a thread panicked holding: the shard or consumer thread that is held by it panics at its next message.
fn poisoned() -> Arc<Mutex<()>> {
    let lock = Arc::new(Mutex::new(()));
    let held = Arc::clone(&lock);
    let _ = std::thread::spawn(move || {
        let _guard = held.lock().unwrap();
        panic!("poisoning the hold");
    })
    .join();
    lock
}

#[test]
fn a_shard_thread_that_panicked_is_reported_dead_and_not_retried_as_full() {
    let (mut state, blocks) = fixture(6);
    let mut monitor = start_monitor(
        &MonitorOptions {
            shard_hold: Some((poisoned(), Some(0))),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    let mut dead = None;
    for block in &blocks {
        apply_block(&mut state, &mut monitor, block);
        dead = monitor.dead();
        if dead.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(dead, Some(0));
    let report = monitor.finish();
    assert_eq!((report.shards_dead, report.panicked), (1, 1), "{report:?}");
    // A dead shard is not a full one: nothing was counted as an overflow or tried again as a reset.
    assert_eq!((report.shard_overflows, report.shard_resets), (0, 0));
    assert!(!report.healthy());
}

#[test]
fn a_consumer_thread_that_panicked_is_reported() {
    let (mut state, blocks) = fixture(2);
    let mut monitor = start_monitor(
        &MonitorOptions {
            hold: Some(poisoned()),
            ..options(1)
        },
        &mut state,
    )
    .unwrap();
    // The consumer dies on the first message, the start's. A doubt is a message that finds nobody.
    std::thread::sleep(Duration::from_millis(200));
    apply_block(&mut state, &mut monitor, &blocks[0]);
    let at = At {
        block: blocks[0].number,
        tx: 99,
    };
    after_tx(&mut monitor, &mut state, true, at, None);
    let report = monitor.finish();
    assert!(report.consumer_gone, "{report:?}");
    assert_eq!(report.panicked, 1);
    assert!(!report.healthy());
}

#[test]
fn the_live_counters_follow_what_the_shards_dropped_and_rebuilt() {
    let (mut state, blocks) = fixture(9);
    let hold = Arc::new(Mutex::new(()));
    let guard = hold.lock().unwrap();
    let mut monitor = start_monitor(
        &MonitorOptions {
            shard_queue: 8,
            shard_hold: Some((Arc::clone(&hold), None)),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    let live = monitor.live();
    assert!(live.to_string().contains("shard_overflows=0"), "{live}");
    for block in &blocks[..5] {
        apply_block(&mut state, &mut monitor, block);
    }
    drop(guard);
    let seen: u64 = live
        .drops
        .lock()
        .unwrap()
        .values()
        .map(|drops| {
            drops
                .shard_overflows
                .load(std::sync::atomic::Ordering::Relaxed)
        })
        .sum();
    let report = monitor.finish();
    assert!(seen > 0, "{live}");
    assert!(seen <= report.shard_overflows, "{live} against {report:?}");
}
