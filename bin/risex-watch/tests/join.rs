//! `feed-watch` joining and rejoining: the program started after the ring's opening set was overwritten joins from
//! the full set and reports what a watcher that started with the ring reports from the cut on; one slowed
//! until the writer laps it rejoins, says so, and goes on, or, with `--no-rejoin`, exits 1 as before.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{after_tx, push_frame, start, wait_until_open, write_full};
use rise_feed::{Mirror, ReadError, Reader, Writer, frame::Frame, full::full_path};
use rise_plugin::{At, Frame as Plugged};
use risex_risk::Shard;
use risex_risk::{RING_ID, RiskItem, mirror_worker};
use risex_testkit::child::Reaped;
use risex_watch::watch::{Line, Watcher};
use std::{
    cell::Cell,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::Duration,
};

fn strip_lag(mut line: serde_json::Value) -> serde_json::Value {
    line.as_object_mut().unwrap().remove("lag_us");
    line
}

/// As `write_ring` of `watch.rs`: a publisher over the replay fixture feeding an in-process shard and a ring
/// of `bytes`, marks pushed down and up every five blocks; and, as the monitor and the sealed side do, a block
/// start in the ring's index for every block and a full set of the state at the end of block index `join_at`.
/// Returns the lines the pure watcher gives for each commit, and how many commits came before the first block
/// above the full set's.
fn write_joinable_ring(
    path: &Path,
    bytes: u64,
    blocks: usize,
    join_at: usize,
) -> (Vec<(At, Vec<Line>)>, usize) {
    let (mut state, all) = risex_testkit::replay_fixture(100);
    state.report_touched(true);
    state.take_touched();
    let ids: Vec<u16> = state.markets().map(|(id, _)| id).collect();
    let mut writer = Writer::create(path, bytes, RING_ID).unwrap();
    let (mut publisher, opening) = start(&state);
    let mut shard = Shard::with_wake(true).keep_rechecked();
    let mut watcher = Watcher::default();
    let mut commits: Vec<(At, Vec<Line>)> = Vec::new();
    let counted = Cell::new(0usize);
    let mut clock = 1_000_000_000u64;
    let mut emit = |frame: Plugged<RiskItem>, shard: &mut Shard, writer: &mut Writer| {
        let mut changes = Vec::new();
        if let Plugged::Commit(at) = frame {
            clock += 1_000;
            writer.push_commit(at, clock);
            shard.apply(frame, &mut changes);
            let lines = watcher.commit(shard, &changes, at);
            commits.push((at, lines));
            counted.set(commits.len());
        } else {
            push_frame(writer, &frame);
            shard.apply(frame, &mut changes);
        }
    };
    for frame in opening {
        emit(frame, &mut shard, &mut writer);
    }
    let (mut percent, mut pushed, mut cut) = (100, 0usize, 0);
    for (b, block) in all.iter().take(blocks).enumerate() {
        if b == join_at + 1 {
            cut = counted.get();
        }
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            writer.block_starts(block.number, None);
            let report = state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            let at = At {
                block: block.number,
                tx: tx.tx_index,
            };
            for frame in after_tx(&mut publisher, &mut state, !report.is_clean(), at) {
                emit(frame, &mut shard, &mut writer);
            }
        }
        publisher.sealed(block.number);
        if b % 5 == 4 && pushed < 5 {
            let target = [90, 70, 50, 30, 100][pushed];
            for &id in &ids {
                risex_testkit::scale_mark(&mut state, id, target, percent);
            }
            (percent, pushed) = (target, pushed + 1);
            let at = At {
                block: block.number,
                tx: u32::MAX,
            };
            for frame in after_tx(&mut publisher, &mut state, false, at) {
                emit(frame, &mut shard, &mut writer);
            }
        }
        if b == join_at {
            write_full(&full_path(path), writer.run_id(), block.number, &state).unwrap();
        }
    }
    (commits, cut)
}

fn feed_watch(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_feed-watch"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn a_watcher_started_after_the_opening_set_was_overwritten_joins_and_reports_what_a_full_one_does_from_the_cut()
 {
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("updates.ring");
    let (commits, cut) = write_joinable_ring(&ring, 32 << 20, 25, 19);
    assert!(
        matches!(Reader::open(&ring, RING_ID), Err(ReadError::TooLate)),
        "the test needs the opening set gone"
    );
    let joined = Mirror::join(&ring, RING_ID, Duration::ZERO, mirror_worker(true));
    assert!(
        joined.is_ok(),
        "and the cut still there: {:?}",
        joined.err()
    );
    let out = dir.path().join("lines.jsonl");
    let ran = feed_watch(&[
        "--feed",
        ring.to_str().unwrap(),
        "--poll-us",
        "100",
        "--until-idle-ms",
        "400",
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(
        ran.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let got: Vec<serde_json::Value> = std::fs::read_to_string(&out)
        .unwrap()
        .lines()
        .map(|line| strip_lag(serde_json::from_str(line).unwrap()))
        .collect();
    let want: Vec<serde_json::Value> = commits[cut..]
        .iter()
        .flat_map(|(_, lines)| lines)
        .map(|line| strip_lag(serde_json::from_str(&line.json(0)).unwrap()))
        .collect();
    println!(
        "{} commits in all, {} after the cut: {} lines",
        commits.len(),
        commits.len() - cut,
        want.len()
    );
    assert!(
        want.iter().any(|line| line.get("verdict").is_some()),
        "no verdict changed after the cut: the test proves little"
    );
    assert!(
        want.iter().any(|line| line.get("below_zero").is_some()),
        "no balance crossed zero after the cut: the test proves little"
    );
    assert_eq!(got, want);
    // The commits read while catching up to the head are old when read: none is a lag sample.
    let summary: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&ran.stderr).lines().last().unwrap()).unwrap();
    assert_eq!(summary["commits"], 0, "{summary}");
}

/// A ring with the opening set only, and the program reading it at a slow poll: it reads the set and sleeps.
/// Returns the writer, to lap the program while it sleeps.
fn opening_set_only(ring: &Path) -> Writer {
    let state = risex_testkit::replay_state();
    let mut writer = Writer::create(ring, 4 << 20, RING_ID).unwrap();
    for frame in start(&state).1 {
        match frame {
            Plugged::Commit(at) => {
                writer.push_commit(at, 1);
            }
            frame => {
                push_frame(&mut writer, &frame);
            }
        }
    }
    writer
}

/// The writer goes round the ring (one-word frames) while the program sleeps, and leaves a block start and a
/// full set of block 100 behind.
fn lap_it(writer: &mut Writer, ring: &Path) {
    let state = risex_testkit::replay_state();
    for _ in 0..(4 << 20) / 8 + 1_000 {
        writer.push(&Frame::<RiskItem>::Settled);
    }
    writer.block_starts(101, None);
    writer.push_commit(At { block: 101, tx: 0 }, 2);
    write_full(&full_path(ring), writer.run_id(), 100, &state).unwrap();
}

/// A `feed-watch` that polls slowly, killed if the test fails before it waits: the child holds the test's output.
fn slow(ring: &Path, out: &Path, extra: &[&str]) -> Reaped {
    let mut args = vec![
        "--feed",
        ring.to_str().unwrap(),
        "--poll-us",
        "1500000",
        "--until-idle-ms",
        "4000",
        "--out",
        out.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    Reaped::new(
        Command::new(env!("CARGO_BIN_EXE_feed-watch"))
            .args(args)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    )
}

#[test]
fn a_watcher_slowed_until_lapped_rejoins_says_so_and_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("updates.ring");
    let out = dir.path().join("lines.jsonl");
    let mut writer = opening_set_only(&ring);
    let child = slow(&ring, &out, &[]);
    wait_until_open(&out);
    thread::sleep(Duration::from_millis(500));
    lap_it(&mut writer, &ring);
    let ran = child.wait_with_output().unwrap();
    assert_eq!(
        ran.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let rejoined = lines
        .iter()
        .find(|line| line.get("rejoined").is_some())
        .unwrap_or_else(|| panic!("no rejoined line in {lines:?}"));
    assert_eq!(rejoined["rejoined"]["block"], 100);
    assert_eq!(rejoined["rejoined"]["missed_blocks"], 100);
    // Nothing below zero changed between the set it had and the one it rejoined from.
    assert_eq!(lines.len(), 1, "{lines:?}");
}

#[test]
fn with_no_rejoin_a_lapped_watcher_exits_1_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("updates.ring");
    let out = dir.path().join("lines.jsonl");
    let mut writer = opening_set_only(&ring);
    let child = slow(&ring, &out, &["--no-rejoin"]);
    wait_until_open(&out);
    thread::sleep(Duration::from_millis(500));
    lap_it(&mut writer, &ring);
    let ran = child.wait_with_output().unwrap();
    assert_eq!(ran.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&ran.stderr).contains("lapped"),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
}
