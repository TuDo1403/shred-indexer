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
use risex_views::{At, Verdict, sweep, unhealthy};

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
        // One verdict from each shard for each transaction that came by a shred.
        assert_eq!(
            report.shred_to_verdict.count,
            report.shred_to_detected.count * shards
        );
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
            shard_hold: Some(Arc::clone(&hold)),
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
            shard_hold: Some(Arc::clone(&hold)),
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
            shard_hold: Some(Arc::clone(&lock)),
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
    // One verdict from each of the two shards.
    assert_eq!(report.shred_to_verdict.count, 2);
    assert!(report.check.count >= 1 && report.publish.count == 1);
}
