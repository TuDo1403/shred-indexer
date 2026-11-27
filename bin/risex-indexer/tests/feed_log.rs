//! The feed against the monitor over a stretch of a recorded event log: after every block a mirror over the ring
//! holds the units the monitor holds, with a feed at 1, 2 or 4 shards and rollbacks. Needs a log; ignored
//! otherwise. Prints what the ring carried: frames and bytes by block and by second, the largest frame.
//!
//! `RISEX_MONITOR_LOG=<copy of data/mainnet> RISEX_MONITOR_FROM=<anchor block> RISEX_MONITOR_TO=<last block>
//! [RISEX_MONITOR_SHARDS=1] [RISEX_MONITOR_WAKE=1] [RISEX_MONITOR_PERTURB=<every n blocks>]
//! [RISEX_MONITOR_ROLLBACKS=<every n blocks: half the block is applied, pending is replaced by sealed, the block is applied whole>]
//! [RISEX_MONITOR_BATCH=<transactions per flush, 1; 0 for a flush at the end of every block>]
//! cargo test --release -p risex-indexer --test feed_log -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{after_tx, env, monitor_options, start_monitor, units};
use rise_feed::{
    Mirror, Reader, Step,
    frame::{Frame, MAX_FRAME, encode},
};
use rise_plugin::At;
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_risk::{RING_ID, RiskItem, RiskWorker, mirror_worker};
use risex_testkit::scale_mark;
use std::{path::PathBuf, time::Instant};

/// What the ring carried, from a reader of its own.
#[derive(Default)]
struct Stats {
    frames: u64,
    bytes: u64,
    largest: usize,
    largest_legs: usize,
    records: u64,
    markets: u64,
    commits: u64,
    other: u64,
}

fn count(reader: &mut Reader, stats: &mut Stats, scratch: &mut Vec<u8>, buf: &mut [u8; MAX_FRAME]) {
    while let Some(frame) = reader.next::<RiskItem>(scratch).unwrap() {
        let bytes = encode(&frame, RING_ID, buf).unwrap();
        stats.frames += 1;
        stats.bytes += bytes as u64;
        stats.largest = stats.largest.max(bytes);
        match frame {
            Frame::Record(RiskItem::Record(record)) => {
                stats.records += 1;
                stats.largest_legs = stats.largest_legs.max(record.legs.len());
            }
            Frame::Record(RiskItem::Market(_)) => stats.markets += 1,
            Frame::Commit { .. } => stats.commits += 1,
            _ => stats.other += 1,
        }
    }
}

fn drain(mirror: &mut Mirror<RiskWorker>) {
    while !matches!(mirror.step().unwrap(), Step::Idle) {}
}

#[test]
#[ignore = "needs RISEX_MONITOR_LOG, a recorded event log"]
#[expect(clippy::too_many_lines, reason = "one replay, start to report")]
fn the_mirror_equals_the_monitor_over_the_log() {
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
    let perturb = env("RISEX_MONITOR_PERTURB").map(|n| n.parse::<u64>().unwrap());
    let rollbacks = env("RISEX_MONITOR_ROLLBACKS").map(|n| n.parse::<u64>().unwrap());
    let batch = env("RISEX_MONITOR_BATCH").map_or(1, |n| match n.parse::<usize>().unwrap() {
        0 => usize::MAX,
        n => n,
    });
    let ring_dir = tempfile::tempdir().unwrap();
    let ring = ring_dir.path().join("updates.ring");
    let history = risex_dapp::history::open(&dir).unwrap();
    let mut state = Risex::new(history.state_at(from, None).unwrap().state);
    let largest_market = state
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
            feed: Some((ring.clone(), 1 << 30)),
            ..monitor_options()
        },
        &mut state,
    )
    .unwrap();
    let mut mirror = Mirror::open(&ring, RING_ID, mirror_worker(wake)).unwrap();
    let mut counter = Reader::open(&ring, RING_ID).unwrap();
    let (mut stats, mut scratch, mut buf) =
        (Stats::default(), Vec::new(), Box::new([0u8; MAX_FRAME]));
    drain(&mut mirror);
    count(&mut counter, &mut stats, &mut scratch, &mut buf);
    let opening = (stats.frames, stats.bytes, stats.records);
    assert_eq!(
        mirror.worker().shard().units(),
        units(&mut monitor),
        "at the start"
    );
    let pushes: [(bool, u64); 5] = [
        (false, 90),
        (false, 70),
        (true, 90),
        (true, 50),
        (true, 100),
    ];
    let mut percent: std::collections::HashMap<u16, u64> =
        all.iter().map(|&id| (id, 100)).collect();
    let (mut blocks, mut txs, mut pushed, mut rolled) = (0u64, 0u64, 0usize, 0u64);
    let (mut first_ts, mut last_ts, mut max_block_bytes) = (None, 0u64, 0u64);
    let began = Instant::now();
    let reader = rise_log::Reader::open(&dir).unwrap();
    for block in reader.blocks(from + 1, to) {
        let block = block.unwrap().into_block();
        let before = stats.bytes;
        first_ts.get_or_insert(block.timestamp);
        last_ts = block.timestamp;
        monitor.flush(&state);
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
            drain(&mut mirror);
            assert_eq!(
                mirror.worker().shard().units(),
                units(&mut monitor),
                "after the rollback of block {}",
                block.number
            );
        }
        state.state.begin_block(block.timestamp);
        for tx in &block.txs {
            let report = state.state.apply_tx(&tx.logs);
            state.state.opened_markets();
            state.state.take_inexact();
            let at = At {
                block: block.number,
                tx: tx.tx_index,
            };
            monitor.note_tx(&mut state, tx, !report.is_clean(), at, None);
            txs += 1;
        }
        monitor.flush(&state);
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
        if let Some(every) = perturb.filter(|every| blocks % every == 0 && pushed < pushes.len()) {
            let _ = every;
            let (everything, target) = pushes[pushed];
            for &id in if everything {
                &all[..]
            } else {
                std::slice::from_ref(&largest_market)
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
        }
        drain(&mut mirror);
        count(&mut counter, &mut stats, &mut scratch, &mut buf);
        max_block_bytes = max_block_bytes.max(stats.bytes - before);
        assert_eq!(
            mirror.worker().shard().units(),
            units(&mut monitor),
            "after block {}",
            block.number
        );
    }
    let seconds = last_ts.saturating_sub(first_ts.unwrap_or(0)).max(1);
    let units_now = units(&mut monitor).len();
    let report = monitor.finish();
    let run_bytes = stats.bytes - opening.1;
    println!(
        "{}",
        serde_json::json!({
            "from": from, "to": to, "shards": shards, "wake": wake, "blocks": blocks, "transactions": txs,
            "batch": batch, "differences": 0, "pushes": pushed, "rollbacks_injected": rolled, "units_now": units_now,
            "wall_seconds_of_the_chain": seconds, "test_seconds": began.elapsed().as_secs(),
            "opening_frames": opening.0, "opening_bytes": opening.1, "opening_records": opening.2,
            "frames": stats.frames, "bytes": stats.bytes, "records": stats.records, "markets": stats.markets,
            "commits": stats.commits, "other_frames": stats.other,
            "largest_frame_bytes": stats.largest, "largest_record_legs": stats.largest_legs,
            "bytes_after_opening": run_bytes,
            "frames_per_block": (stats.frames - opening.0) as f64 / blocks.max(1) as f64,
            "bytes_per_block": run_bytes as f64 / blocks.max(1) as f64,
            "bytes_per_second": run_bytes as f64 / seconds as f64,
            "frames_per_second": (stats.frames - opening.0) as f64 / seconds as f64,
            "largest_block_bytes": max_block_bytes,
            "history_seconds_in_64_mib": (64u64 << 20) as f64 / (run_bytes as f64 / seconds as f64),
            "report_feed_frames": report.feed_frames, "report_feed_words": report.feed_words,
            "report_feed_lost": report.feed_lost, "shard_overflows": report.shard_overflows,
            "shard_resets": report.shard_resets,
        })
    );
    assert_eq!(
        report.feed_frames, stats.frames,
        "every frame the monitor wrote was read"
    );
    assert_eq!(report.feed_lost, 0);
}
