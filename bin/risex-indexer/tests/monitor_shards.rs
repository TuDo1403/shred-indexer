//! The monitor's shards on threads: the same units for any number of shards, a shard that cannot keep up is
//! reset and equals a fresh start, and the loop never waits for one.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use alloy::primitives::{I256, U256};
use risex_indexer::monitor::{Monitor, MonitorOptions, Unit};
use risex_state::state::State;
use risex_views::{At, Publisher, Update, Verdict, sweep, unhealthy};

/// The replay fixture's state before its first block, and its first `blocks` blocks.
fn fixture(blocks: usize) -> (State, Vec<risex_source::Block>) {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ));
    let (_, state) = risex_store::read(&dir.join("anchors/26946852.snap")).unwrap();
    let blocks = risex_log::Reader::open(dir)
        .unwrap()
        .blocks(26_946_853, 26_946_952)
        .take(blocks)
        .map(|block| block.unwrap().to_block())
        .collect();
    (state, blocks)
}

/// Scales the mark of `market` in place by `num / den`: every input of the mark is.
fn scale_mark(state: &mut State, market: u16, num: u64, den: u64) {
    let scale = |x: U256| x * U256::from(num) / U256::from(den);
    let oracle = state.oracle_mut();
    let m = *oracle.market(market).unwrap();
    for feed in [m.index_feed, m.mark_feed].into_iter().flatten() {
        let feed = oracle.feed_mut(feed);
        feed.stork_value = I256::from_raw(scale(feed.stork_value.into_raw()));
        feed.fallback_price = scale(feed.fallback_price);
    }
    let m = oracle.market_mut(market);
    m.impact_bid = scale(m.impact_bid);
    m.impact_ask = scale(m.impact_ask);
    m.premium_ema = m.premium_ema * i128::from(num) / i128::from(den);
}

const fn options(shards: usize) -> MonitorOptions {
    MonitorOptions {
        shards,
        wake: true,
        queue: 1_024,
        shard_queue: 4_096,
        batch: 1,
        out: None,
        hold: None,
        shard_hold: None,
    }
}

/// Applies one block's transactions, publishing each, and the seal.
fn apply_block(state: &mut State, monitor: &mut Monitor, block: &risex_source::Block) {
    state.begin_block(block.timestamp);
    for tx in &block.txs {
        let report = state.apply_tx(&tx.logs);
        state.opened_markets();
        state.take_inexact();
        let at = At {
            block: block.number,
            tx: tx.tx_index,
        };
        monitor.after_tx(state, !report.is_clean(), at, Some(Instant::now()));
    }
    monitor.time_moved(
        state,
        At {
            block: block.number,
            tx: 0,
        },
    );
    monitor.sealed(block.number);
}

/// The units a full pass finds that are not healthy.
fn reference(state: &State) -> Vec<Unit> {
    let mut units: Vec<Unit> = unhealthy(&sweep(state))
        .into_iter()
        .map(|(user, market, health)| {
            let verdict = match health {
                risex_state::margin::Health::Healthy => Verdict::Healthy,
                risex_state::margin::Health::Liquidatable => Verdict::Liquidatable,
                risex_state::margin::Health::Closeout => Verdict::Closeout,
            };
            (user, market, verdict)
        })
        .collect();
    units.sort_unstable_by_key(|&(user, market, _)| (user, market));
    units
}

#[test]
fn one_four_and_sixteen_shards_give_the_same_units() {
    let (start, blocks) = fixture(17);
    let largest = start
        .markets()
        .max_by_key(|(_, market)| market.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let mut states: Vec<State> = [1, 4, 16].iter().map(|_| start.clone()).collect();
    let mut monitors: Vec<Monitor> = [1, 4, 16]
        .iter()
        .zip(&mut states)
        .map(|(&shards, state)| Monitor::start(&options(shards), state).unwrap())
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
                scale_mark(state, largest, target, percent);
                monitor.after_tx(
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
        let units: Vec<Vec<Unit>> = monitors.iter_mut().map(Monitor::units).collect();
        assert_eq!(units[0], units[1], "four shards, block {b}");
        assert_eq!(units[0], units[2], "sixteen shards, block {b}");
        seen.extend(units[0].iter().map(|&(user, market, _)| (user, market)));
    }
    assert_eq!(monitors[2].units(), reference(&states[2]));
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
    let mut monitor = Monitor::start(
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
    // They are free again: the next transactions find room, and the shards are told to start over.
    for block in &blocks[5..] {
        apply_block(&mut state, &mut monitor, block);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(monitor.units(), reference(&state));
    let report = monitor.finish();
    assert!(report.shard_overflows > 0, "no queue ever filled");
    assert!(report.shard_resets > 0, "{report:?}");
}

#[test]
fn the_loop_does_not_wait_for_a_stopped_shard() {
    let (mut state, blocks) = fixture(6);
    let hold = Arc::new(Mutex::new(()));
    let guard = hold.lock().unwrap();
    let mut monitor = Monitor::start(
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
fn run_held(hold: Duration) -> risex_indexer::monitor::MonitorReport {
    let (mut state, blocks) = fixture(1);
    let lock = Arc::new(Mutex::new(()));
    let guard = lock.lock().unwrap();
    let mut monitor = Monitor::start(
        &MonitorOptions {
            shard_hold: Some((Arc::clone(&lock), None)),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    let block = &blocks[0];
    state.begin_block(block.timestamp);
    let tx = &block.txs[0];
    state.apply_tx(&tx.logs);
    let at = At {
        block: block.number,
        tx: tx.tx_index,
    };
    monitor.note_tx(&mut state, false, at, Some(Instant::now()));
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

fn note(state: &mut State, monitor: &mut Monitor, block: &risex_source::Block, tx: usize) {
    let tx = &block.txs[tx];
    let report = state.apply_tx(&tx.logs);
    state.opened_markets();
    state.take_inexact();
    let at = At {
        block: block.number,
        tx: tx.tx_index,
    };
    monitor.note_tx(state, !report.is_clean(), at, Some(Instant::now()));
}

/// For each transaction of the block, which of two shards its flush gives updates: a second publisher over
/// a copy of the state says.
fn shards_with_updates(state: &State, block: &risex_source::Block) -> Vec<[bool; 2]> {
    let mut twin = state.clone();
    twin.report_touched(true);
    let mut publisher = Publisher::new(2);
    publisher.start(&twin, &mut |_, _| {});
    twin.begin_block(block.timestamp);
    block
        .txs
        .iter()
        .map(|tx| {
            let report = twin.apply_tx(&tx.logs);
            twin.opened_markets();
            twin.take_inexact();
            let at = At {
                block: block.number,
                tx: tx.tx_index,
            };
            publisher.note_tx(&mut twin, !report.is_clean(), at);
            let mut sent = [false; 2];
            publisher.flush(&twin, &mut |to, update| match to {
                _ if update == Update::Commit => {}
                Some(shard) => sent[shard % 2] = true,
                None => sent = [true; 2],
            });
            sent
        })
        .collect()
}

/// Two shard threads, one of them held for `hold` while one transaction is flushed: the report of the run, and
/// how many flushes had updates and how many shard commits had updates. The held shard is the one the flush
/// gives nothing when `one_shard`, else a shard it gives updates.
fn run_with_one_shard_held(
    one_shard: bool,
    hold: Duration,
) -> (risex_indexer::monitor::MonitorReport, usize, usize) {
    let (mut state, blocks) = fixture(1);
    let block = &blocks[0];
    let sent = shards_with_updates(&state, block);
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
    let mut monitor = Monitor::start(
        &MonitorOptions {
            shard_hold: Some((Arc::clone(&lock), Some(held))),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    state.begin_block(block.timestamp);
    for index in 0..target {
        note(&mut state, &mut monitor, block, index);
    }
    // Every shard has taken what was sent: only the flush of the target meets the held shard.
    monitor.units();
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

#[test]
fn a_flush_is_one_message_to_a_shard() {
    let (mut state, blocks) = fixture(1);
    let largest = state
        .markets()
        .max_by_key(|(_, market)| market.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let mut monitor = Monitor::start(
        &MonitorOptions {
            batch: 32,
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    let block = &blocks[0];
    state.begin_block(block.timestamp);
    for tx in 0..3 {
        note(&mut state, &mut monitor, block, tx);
    }
    // A market row, which is for both shards.
    scale_mark(&mut state, largest, 99, 100);
    monitor.flush(&state);
    assert_eq!(monitor.units(), reference(&state));
    let report = monitor.finish();
    assert_eq!(report.flushes, 1, "{report:?}");
    // The start is one batch to each shard, and the flush one message to each.
    assert_eq!(report.shard_messages, 2 + 2, "{report:?}");
}

/// Half of the fixture's first block published on two shard threads, a transaction a flush, and then, with
/// `roll`, pending replaced by the state before the block.
fn half_a_block(roll: bool) -> risex_indexer::monitor::MonitorReport {
    let (mut state, blocks) = fixture(1);
    let mut monitor = Monitor::start(&options(2), &mut state).unwrap();
    let sealed = state.clone();
    let block = &blocks[0];
    state.begin_block(block.timestamp);
    for tx in 0..block.txs.len() / 2 {
        note(&mut state, &mut monitor, block, tx);
    }
    if roll {
        state.restore_from(&sealed);
        monitor.rolled_back(
            &state,
            At {
                block: block.number,
                tx: 0,
            },
        );
        let units = monitor.units();
        assert_eq!(units, reference(&state));
        let mut fresh = state.clone();
        let mut again = Monitor::start(&options(2), &mut fresh).unwrap();
        assert_eq!(units, again.units());
        again.finish();
    }
    monitor.finish()
}

#[test]
fn a_rollback_republish_is_one_message_to_a_shard() {
    let (kept, rolled) = (half_a_block(false), half_a_block(true));
    assert!(kept.flushes > 1, "{kept:?}");
    assert_eq!(rolled.rollbacks_republished, 1);
    assert_eq!(rolled.shard_messages, kept.shard_messages + 2, "{rolled:?}");
    // What the shards checked before the rollback is still counted.
    assert!(rolled.rechecks >= kept.rechecks, "{rolled:?}");
    assert_eq!((rolled.shard_overflows, rolled.shard_resets), (0, 0));
}

#[test]
fn a_flush_wakes_only_the_shards_it_has_updates_for() {
    let (mut state, blocks) = fixture(1);
    // A second publisher over a copy of the state says which shards each flush has updates for.
    let mut twin = state.clone();
    twin.report_touched(true);
    let mut publisher = Publisher::new(2);
    publisher.start(&twin, &mut |_, _| {});
    let mut monitor = Monitor::start(&options(2), &mut state).unwrap();
    let block = &blocks[0];
    state.begin_block(block.timestamp);
    twin.begin_block(block.timestamp);
    let (mut expected, mut of_one_shard, mut flushes) = (0, 0, 0);
    for (index, tx) in block.txs.iter().enumerate() {
        note(&mut state, &mut monitor, block, index);
        let report = twin.apply_tx(&tx.logs);
        twin.opened_markets();
        twin.take_inexact();
        let at = At {
            block: block.number,
            tx: tx.tx_index,
        };
        publisher.note_tx(&mut twin, !report.is_clean(), at);
        let mut to_shard = [false; 2];
        publisher.flush(&twin, &mut |to, update| match to {
            _ if update == Update::Commit => {}
            Some(shard) => to_shard[shard % 2] = true,
            None => to_shard = [true; 2],
        });
        let shards = to_shard.iter().filter(|&&sent| sent).count() as u64;
        expected += shards;
        of_one_shard += u64::from(shards == 1);
        flushes += u64::from(shards > 0);
    }
    assert_eq!(monitor.units(), reference(&state));
    let report = monitor.finish();
    assert!(
        of_one_shard > 0,
        "no flush was for one shard: the test proves little"
    );
    assert_eq!(report.shard_messages, 2 + expected, "{report:?}");
    // A check for each shard that had something to check, and one verdict for each flush that had any.
    assert_eq!(report.check.count, expected);
    assert_eq!(report.shred_to_verdict.count, flushes);
}

#[test]
fn a_market_row_goes_to_every_shard() {
    let (mut state, _) = fixture(0);
    let largest = state
        .markets()
        .max_by_key(|(_, market)| market.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let mut monitor = Monitor::start(&options(2), &mut state).unwrap();
    // An oracle write and nothing else.
    scale_mark(&mut state, largest, 99, 100);
    monitor.after_tx(&mut state, false, At { block: 1, tx: 0 }, None);
    assert_eq!(monitor.units(), reference(&state));
    let report = monitor.finish();
    assert_eq!(report.market_rows, 1, "{report:?}");
    assert_eq!(report.shard_messages, 2 + 2, "{report:?}");
}

#[test]
fn an_owed_full_set_reaches_the_consumer_without_another_transaction() {
    let (mut state, _) = fixture(0);
    let largest = state
        .markets()
        .max_by_key(|(_, market)| market.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("changes.jsonl");
    let hold = Arc::new(Mutex::new(()));
    let guard = hold.lock().unwrap();
    let mut monitor = Monitor::start(
        &MonitorOptions {
            queue: 1,
            out: Some(out.clone()),
            hold: Some(Arc::clone(&hold)),
            ..options(2)
        },
        &mut state,
    )
    .unwrap();
    // The consumer is held with its queue full of the start: what these two moves change is dropped.
    let mut percent = 100;
    for (tx, target) in [(1, 90), (2, 75)] {
        scale_mark(&mut state, largest, target, percent);
        monitor.after_tx(&mut state, false, At { block: 7, tx }, None);
        percent = target;
    }
    // The shards have taken both moves.
    assert!(!monitor.units().is_empty());
    drop(guard);
    // Nothing more is published: the shards hand over what they owe by themselves.
    std::thread::sleep(Duration::from_millis(600));
    let report = monitor.finish();
    assert!(report.queue_overflows > 0, "the queue never filled");
    let lines = std::fs::read_to_string(&out).unwrap();
    let owed = lines
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| line.get("full").is_some() && line["block"] == 7 && line["tx"] == 2)
        .count() as u64;
    assert_eq!(owed, report.units_now, "{report:?}\n{lines}");
}
