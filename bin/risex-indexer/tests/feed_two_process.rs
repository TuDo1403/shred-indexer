//! The feed between processes for real: this test is the writer's process (the monitor over a stretch of a
//! recorded event log, each block's transactions spread over the block's own second, a feed on), and two
//! `feed-watch` processes read the ring beside it, one spinning and one polling every 200 µs. Their verdict
//! lines must equal the monitor's own output file, and their `lag_us` is the first look at the reader's lag. It
//! is not the latency acceptance: the writer here is the monitor alone, not the whole `run` loop, and the
//! machine is whatever it was. Needs a log and the built `feed-watch`; ignored otherwise.
//!
//! `RISEX_MONITOR_LOG=<copy of data/mainnet> RISEX_MONITOR_FROM=<anchor block> RISEX_MONITOR_BLOCKS=<how many>
//! FEED_WATCH=<target/release/feed-watch> [RISEX_PACE_PERCENT=100: the chain's own pace]
//! [RISEX_PUSH_EVERY=<blocks>: every this many blocks the marks of every market are moved to 90, 70, 50, 100 %
//! of their start, so that verdict lines exist to compare: on a quiet chain there are none]
//! cargo test --release -p risex-indexer --test feed_two_process -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{after_tx, env, monitor_options, start_monitor};
use rise_plugin::At;
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_testkit::child::Reaped;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

/// A `feed-watch`, killed if the test fails before it waits for it.
fn watch(binary: &str, ring: &Path, out: &Path, mode: &[&str]) -> Reaped {
    Reaped::new(
        Command::new(binary)
            .stderr(std::fs::File::create(out.with_extension("err")).unwrap())
            .args([
                "--feed",
                ring.to_str().unwrap(),
                "--until-idle-ms",
                "3000",
                "--out",
            ])
            .arg(out)
            .args(mode)
            .spawn()
            .unwrap(),
    )
}

/// Waits until `at`: asleep for most of it, then spinning, so that the spacing is not the scheduler's.
fn wait_until(at: Instant) {
    while let Some(left) = at.checked_duration_since(Instant::now()) {
        if left > Duration::from_micros(200) {
            std::thread::sleep(left - Duration::from_micros(150));
        } else {
            std::hint::spin_loop();
        }
    }
}

fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The verdict changes of a watcher's output, as (block, tx, user, market, verdict, balance, margin), without
/// the opening commit (the start's own state, which the monitor reports as a full set, not as changes).
fn watcher_changes(path: &Path) -> (Vec<String>, Vec<u64>) {
    let (mut changes, mut lags) = (Vec::new(), Vec::new());
    for line in lines(path) {
        if line.get("verdict").is_none() || line["at"]["block"] == 0 {
            continue;
        }
        lags.push(line["lag_us"].as_u64().unwrap());
        changes.push(format!(
            "{} {} {} {} {} {} {}",
            line["at"]["block"],
            line["at"]["tx"],
            line["user"],
            line["market"],
            line["verdict"],
            line["balance"],
            line["margin"]
        ));
    }
    (changes, lags)
}

fn monitor_changes(path: &Path) -> Vec<String> {
    lines(path)
        .into_iter()
        .filter(|line| line.get("verdict").is_some() && line.get("full").is_none())
        .map(|line| {
            format!(
                "{} {} {} {} {} {} {}",
                line["block"],
                line["tx"],
                line["user"],
                line["market"],
                line["verdict"],
                line["balance"],
                line["margin"]
            )
        })
        .collect()
}

fn percentile(sorted: &[u64], per_mille: usize) -> u64 {
    sorted
        .get((sorted.len().saturating_sub(1) * per_mille) / 1000)
        .copied()
        .unwrap_or(0)
}

#[test]
#[ignore = "needs RISEX_MONITOR_LOG, FEED_WATCH and minutes"]
#[expect(clippy::too_many_lines, reason = "one run, start to report")]
fn two_watchers_beside_the_monitor_see_what_it_reports() {
    let (Some(dir), Some(from), Some(count), Some(binary)) = (
        env("RISEX_MONITOR_LOG"),
        env("RISEX_MONITOR_FROM"),
        env("RISEX_MONITOR_BLOCKS"),
        env("FEED_WATCH"),
    ) else {
        eprintln!("RISEX_MONITOR_LOG, _FROM, _BLOCKS and FEED_WATCH are not set: nothing run");
        return;
    };
    let (dir, from, count) = (
        PathBuf::from(dir),
        from.parse::<u64>().unwrap(),
        count.parse::<u64>().unwrap(),
    );
    let pace = env("RISEX_PACE_PERCENT").map_or(100, |n| n.parse::<u64>().unwrap());
    let push_every = env("RISEX_PUSH_EVERY").map(|n| n.parse::<u64>().unwrap());
    let work = tempfile::tempdir().unwrap();
    let (ring, monitor_out) = (
        work.path().join("updates.ring"),
        work.path().join("monitor.jsonl"),
    );
    let history = risex_dapp::history::open(&dir).unwrap();
    let mut state = Risex::new(history.state_at(from, None).unwrap().state);
    let mut monitor = start_monitor(
        &MonitorOptions {
            out: Some(monitor_out.clone()),
            feed: Some((ring.clone(), 256 << 20)),
            // A flush after every transaction: the loop flushes whenever no more transactions are ready, and
            // at the chain's own spacing none are.
            batch: 1,
            ..monitor_options()
        },
        &mut state,
    )
    .unwrap();
    let (spin_out, poll_out) = (
        work.path().join("spin.jsonl"),
        work.path().join("poll.jsonl"),
    );
    let mut spinning = watch(&binary, &ring, &spin_out, &["--spin"]);
    let mut polling = watch(&binary, &ring, &poll_out, &["--poll-us", "200"]);
    // Both attach to the opening set before the first block.
    std::thread::sleep(Duration::from_secs(2));
    let reader = rise_log::Reader::open(&dir).unwrap();
    let markets: Vec<u16> = state.state.markets().map(|(id, _)| id).collect();
    let (mut blocks, mut txs, mut percent, mut pushed) = (0u64, 0u64, 100u64, 0usize);
    let began = Instant::now();
    for block in reader.blocks(from + 1, from + count) {
        let block = block.unwrap().into_block();
        let block_start = Instant::now();
        state.state.begin_block(block.timestamp);
        let n = block.txs.len().max(1) as u64;
        for (i, tx) in block.txs.iter().enumerate() {
            wait_until(
                block_start + Duration::from_micros(i as u64 * 1_000_000 * 100 / (n * pace)),
            );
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
        if let Some(every) = push_every.filter(|every| blocks % every == 0 && pushed < 4) {
            let _ = every;
            let target = [90, 70, 50, 100][pushed];
            for &id in &markets {
                risex_testkit::scale_mark(&mut state.state, id, target, percent);
            }
            (percent, pushed) = (target, pushed + 1);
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
        wait_until(block_start + Duration::from_micros(1_000_000 * 100 / pace));
    }
    let seconds = began.elapsed().as_secs_f64();
    let report = monitor.finish();
    assert_eq!(
        spinning.wait().unwrap().code(),
        Some(0),
        "the spinning watcher ended clean"
    );
    assert_eq!(
        polling.wait().unwrap().code(),
        Some(0),
        "the polling watcher ended clean"
    );
    let want = monitor_changes(&monitor_out);
    let mut summary = serde_json::json!({
        "blocks": blocks, "transactions": txs, "run_seconds": seconds, "pace_percent": pace, "pushes": pushed,
        "monitor_verdict_changes": want.len(), "feed_frames": report.feed_frames, "feed_words": report.feed_words,
        "feed_lost": report.feed_lost,
    });
    for (name, out) in [("spin", &spin_out), ("poll_200us", &poll_out)] {
        let (got, mut lags) = watcher_changes(out);
        lags.sort_unstable();
        // The lag of every commit the watcher read, from its own summary at the clean end.
        let own: Value = std::fs::read_to_string(out.with_extension("err"))
            .unwrap()
            .lines()
            .last()
            .map(|line| serde_json::from_str(line).unwrap())
            .unwrap();
        summary[name] = serde_json::json!({
            "verdict_changes": got.len(), "equal_to_monitor_out": got == want,
            "every_commit": own,
            "lines_lag_us_p50": percentile(&lags, 500), "lines_lag_us_max": lags.last().copied().unwrap_or(0),
        });
        assert_eq!(
            got, want,
            "the {name} watcher's verdict lines are the monitor's"
        );
    }
    println!("{summary}");
}
