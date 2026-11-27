//! The monitor against the full pass over a stretch of a recorded event log: after every block the units the
//! monitor holds equal the units of a full pass of the same state. Needs a log; ignored otherwise.
//!
//! `RISEX_MONITOR_LOG=<dir> RISEX_MONITOR_FROM=<anchor block> RISEX_MONITOR_TO=<last block>
//! [RISEX_MONITOR_SHARDS=1] [RISEX_MONITOR_WAKE=1] [RISEX_MONITOR_PERTURB=<every n blocks>]
//! [RISEX_MONITOR_ROLLBACKS=<every n blocks: half the block is applied, pending is replaced by sealed, the block is applied whole>]
//! [RISEX_MONITOR_BATCH=<transactions per flush, 1; 0 for a flush at the end of every block>]
//! cargo test --release -p risex-indexer --test monitor_log -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{after_tx, env, monitor_options, rechecks, risk, start_monitor, units};
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_testkit::{reference_units, scale_mark};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use rise_plugin::At;

#[test]
#[ignore = "needs RISEX_MONITOR_LOG, a recorded event log"]
#[expect(clippy::too_many_lines, reason = "one replay, start to report")]
fn the_monitor_equals_the_full_pass_over_the_log() {
    let (Some(dir), Some(from), Some(to)) = (
        env("RISEX_MONITOR_LOG"),
        env("RISEX_MONITOR_FROM"),
        env("RISEX_MONITOR_TO"),
    ) else {
        eprintln!("RISEX_MONITOR_LOG, _FROM and _TO are not set: nothing checked");
        return;
    };
    let (dir, from, to) = (
        PathBuf::from(dir),
        from.parse::<u64>().unwrap(),
        to.parse::<u64>().unwrap(),
    );
    let shards = env("RISEX_MONITOR_SHARDS").map_or(1, |n| n.parse().unwrap());
    let wake = env("RISEX_MONITOR_WAKE").is_none_or(|v| v == "1");
    // Without the comparison after every block (a full pass each), only the monitor is run: for timing it.
    let check = env("RISEX_MONITOR_NOCHECK").is_none();
    let perturb = env("RISEX_MONITOR_PERTURB").map(|n| n.parse::<u64>().unwrap());
    let rollbacks = env("RISEX_MONITOR_ROLLBACKS").map(|n| n.parse::<u64>().unwrap());
    let mut rolled = 0u64;
    // Transactions noted before a flush; a flush also ends every block, as the loop's seal does.
    let batch = env("RISEX_MONITOR_BATCH").map_or(1, |n| match n.parse::<usize>().unwrap() {
        0 => usize::MAX,
        n => n,
    });
    let history = risex_dapp::history::open(&dir).unwrap();
    let mut state = Risex::new(history.state_at(from, None).unwrap().state);
    let largest = state
        .state
        .markets()
        .max_by_key(|(_, m)| m.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let all: Vec<u16> = state.state.markets().map(|(id, _)| id).collect();
    let mut monitor = start_monitor(
        &MonitorOptions {
            shards,
            wake,
            batch,
            ..monitor_options()
        },
        &mut state,
    )
    .unwrap();
    assert_eq!(
        units(&mut monitor),
        reference_units(&state.state, true),
        "at the start"
    );
    let pushes: [(bool, u64); 8] = [
        (false, 95),
        (false, 90),
        (false, 80),
        (false, 110),
        (false, 100),
        (true, 90),
        (true, 70),
        (true, 100),
    ];
    let mut percent: std::collections::HashMap<u16, u64> =
        all.iter().map(|&id| (id, 100)).collect();
    let (mut blocks, mut txs, mut pushed, mut ever) =
        (0u64, 0u64, 0usize, std::collections::BTreeSet::new());
    let (mut apply, mut detect, mut most_woken) = (Duration::ZERO, Duration::ZERO, 0u64);
    let reader = rise_log::Reader::open(&dir).unwrap();
    for block in reader.blocks(from + 1, to) {
        let block = block.unwrap().into_block();
        // What is noted is published before the block's time moves.
        let began = Instant::now();
        monitor.flush(&state);
        detect += began.elapsed();
        // A rollback of this block: half of it goes to pending, then pending is replaced by the state the
        // previous block left (the sealed one), the monitor is told, and the block is applied whole. Every
        // other time what was noted is published first, as the loop does; the rest leave it unpublished.
        if rollbacks.is_some_and(|every| (blocks + 1) % every == 0) && block.txs.len() > 1 {
            let sealed = state.state.clone();
            state.state.begin_block(block.timestamp);
            for tx in &block.txs[..block.txs.len() / 2] {
                let report = state.state.apply_tx(&tx.logs);
                state.state.opened_markets();
                state.state.take_inexact();
                let at = At {
                    block: block.number,
                    tx: tx.tx_index,
                };
                monitor.note_tx(&mut state, tx, !report.is_clean(), at, None);
            }
            rolled += 1;
            if rolled.is_multiple_of(2) {
                monitor.flush(&state);
            }
            state.state.restore_from(&sealed);
            monitor.rolled_back(
                &state,
                At {
                    block: block.number,
                    tx: 0,
                },
            );
            assert_eq!(
                units(&mut monitor),
                reference_units(&state.state, true),
                "after the rollback of block {}",
                block.number
            );
        }
        state.state.begin_block(block.timestamp);
        for tx in &block.txs {
            let began = Instant::now();
            let report = state.state.apply_tx(&tx.logs);
            state.state.opened_markets();
            state.state.take_inexact();
            apply += began.elapsed();
            // The count is read outside the time taken for the detection.
            let before = direct_rechecks(&mut monitor, shards);
            let began = Instant::now();
            let at = At {
                block: block.number,
                tx: tx.tx_index,
            };
            monitor.note_tx(&mut state, tx, !report.is_clean(), at, None);
            detect += began.elapsed();
            most_woken = most_woken.max(direct_rechecks(&mut monitor, shards) - before);
            txs += 1;
        }
        // And before a seal.
        let began = Instant::now();
        monitor.flush(&state);
        detect += began.elapsed();
        monitor.time_moved(
            &state,
            At {
                block: block.number,
                tx: 0,
            },
            block.timestamp,
        );
        monitor.sealed(&state, block.number);
        blocks += 1;
        if check {
            assert_eq!(
                units(&mut monitor),
                reference_units(&state.state, true),
                "after block {}",
                block.number
            );
        }
        ever.extend(
            units(&mut monitor)
                .iter()
                .map(|&(user, market, _)| (user, market)),
        );
        if let Some(every) = perturb.filter(|every| blocks % every == 0 && pushed < pushes.len()) {
            let _ = every;
            let (everything, target) = pushes[pushed];
            for &id in if everything {
                &all[..]
            } else {
                std::slice::from_ref(&largest)
            } {
                scale_mark(&mut state.state, id, target, percent[&id]);
                percent.insert(id, target);
            }
            pushed += 1;
            after_tx(
                &mut monitor,
                &mut state,
                false,
                At {
                    block: block.number,
                    tx: 99_999,
                },
                None,
            );
            assert_eq!(
                units(&mut monitor),
                reference_units(&state.state, true),
                "marks at {target} % after block {}",
                block.number
            );
            ever.extend(
                units(&mut monitor)
                    .iter()
                    .map(|&(user, market, _)| (user, market)),
            );
        }
    }
    let units_now = units(&mut monitor).len();
    let report = monitor.finish();
    let risk = risk(&report);
    println!(
        "{}",
        serde_json::json!({
            "from": from, "to": to, "shards": shards, "wake": wake, "blocks": blocks, "transactions": txs,
            "differences": 0, "pushes": pushed, "distinct_units_unhealthy_at_some_point": ever.len(),
            "units_now": units_now, "records_published": risk.records, "market_rows": risk.market_rows,
            "rechecks": risk.rechecks, "changes": risk.changes, "max_touched_users_one_tx": risk.max_touched_users,
            "most_checked_by_one_tx": most_woken,
            "reducer_us_per_tx": apply.as_micros() as f64 / txs.max(1) as f64,
            "publish_and_shard_us_per_tx": detect.as_micros() as f64 / txs.max(1) as f64,
            "rollbacks_injected": rolled, "batch": batch, "flushes": report.flushes, "max_batch": report.max_batch,
            "txs_per_flush": txs as f64 / report.flushes.max(1) as f64,
            "batch_delay_p50_us": report.batch_delay.p50_us, "batch_delay_p99_us": report.batch_delay.p99_us, "batch_delay_max_us": report.batch_delay.max_us,
            "detect_p50_us": report.detect.p50_us, "detect_p99_us": report.detect.p99_us, "detect_p999_us": report.detect.p999_us, "detect_max_us": report.detect.max_us,
            "publish_count": report.publish.count, "publish_p50_us": report.publish.p50_us, "publish_p99_us": report.publish.p99_us,
            "check_count": report.check.count, "check_p50_us": report.check.p50_us, "check_p99_us": report.check.p99_us,
            "market_rows_compared": risk.market_rows_compared, "leg_computes": risk.leg_computes,
            "queue_overflows": report.queue_overflows, "shard_overflows": report.shard_overflows,
        })
    );
}

/// How many units the one shard has checked so far, once it has taken what was sent (a probe waits for it); 0 for
/// several shards, which are asked at the end.
fn direct_rechecks(monitor: &mut rise_engine::host::Host<Risex>, shards: usize) -> u64 {
    if shards == 1 { rechecks(monitor) } else { 0 }
}

/// The units a full pass finds in a snapshot, to set beside a run's `units_now`:
/// `RISEX_SNAPSHOT=<file> cargo test --release -p risex-indexer --test monitor_log -- --ignored --nocapture snapshot`.
#[test]
#[ignore = "needs RISEX_SNAPSHOT"]
fn the_units_of_a_snapshot() {
    let Some(path) = env("RISEX_SNAPSHOT") else {
        return;
    };
    let (header, state) = rise_store::read::<risex_state::state::State>(
        std::path::Path::new(&path),
        &risex_state::reducer_version(),
    )
    .unwrap();
    println!(
        "block {}: {} units not healthy",
        header.block,
        reference_units(&state, true).len()
    );
}
