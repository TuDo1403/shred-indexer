//! The monitor with a feed: a mirror stepped to idle after every block holds what the full pass finds, at 1, 2
//! and 4 shards, with the wake filter on and off, with rollbacks, and with a shard forced behind and rebuilt:
//! the ring carries the publisher's emissions once each, and what a shard does for itself never reaches it.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{after_tx, risk, start_monitor, units, write_full};
use rise_engine::host::HostReport;
use rise_feed::{Mirror, ReadError, Reader, Step, frame::Frame, full::full_path};
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_risk::{RING_ID, Risk, RiskItem, RiskReport, RiskWorker, mirror_worker};
use risex_testkit::{reference_units, replay_fixture, scale_mark};
use risex_views::At;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn options(path: &Path, shards: usize, wake: bool) -> MonitorOptions {
    MonitorOptions {
        shards,
        wake,
        queue: 1_024,
        shard_queue: 65_536,
        batch: 1,
        out: None,
        hold: None,
        shard_hold: None,
        feed: Some((path.to_path_buf(), 256 << 20)),
    }
}

/// What the ring held after a run, counted from the first frame.
#[derive(Debug, Default, PartialEq, Eq)]
struct Kinds {
    records: u64,
    markets: u64,
    resets: u64,
    commits: u64,
    other: u64,
}

fn kinds(path: &Path) -> Kinds {
    let mut reader = Reader::open(path, RING_ID).unwrap();
    let mut scratch = Vec::new();
    let mut kinds = Kinds::default();
    while let Some(frame) = reader.next::<RiskItem>(&mut scratch).unwrap() {
        match frame {
            Frame::Record(RiskItem::Record(_)) => kinds.records += 1,
            Frame::Record(RiskItem::Market(_)) => kinds.markets += 1,
            Frame::Reset => kinds.resets += 1,
            Frame::Commit { .. } => kinds.commits += 1,
            _ => kinds.other += 1,
        }
    }
    kinds
}

fn drain(mirror: &mut Mirror<RiskWorker>) {
    while !matches!(mirror.step().unwrap(), Step::Idle) {}
}

/// How a run is driven.
struct Run {
    shards: usize,
    wake: bool,
    /// Every this many blocks half the block is applied, pending is replaced by sealed, and the block is
    /// applied whole.
    rollback_every: Option<usize>,
    /// A shard held while its queue (of 8) overflows, freed after some blocks.
    hold_shard: Option<usize>,
}

/// Replays the fixture's first `blocks` blocks through a monitor with a feed; after every block the mirror
/// equals the full pass. Returns the monitor's report and the ring's frames by kind, at the end and just
/// after the start (the opening set, which the report does not count).
#[expect(clippy::too_many_lines, reason = "one replay, start to report")]
fn replay(run: &Run, blocks: usize) -> (HostReport, RiskReport, Kinds, Kinds) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    let (state, all) = replay_fixture(100);
    let mut state = Risex::new(state);
    let ids: Vec<u16> = state.state.markets().map(|(id, _)| id).collect();
    let lock = Arc::new(Mutex::new(()));
    let mut opts = options(&path, run.shards, run.wake);
    if let Some(shard) = run.hold_shard {
        opts.shard_queue = 8;
        opts.shard_hold = Some((Arc::clone(&lock), Some(shard)));
    }
    let mut monitor = start_monitor(&opts, &mut state).unwrap();
    let mut mirror = Mirror::open(&path, RING_ID, mirror_worker(run.wake)).unwrap();
    let opening = kinds(&path);
    drain(&mut mirror);
    assert_eq!(
        mirror.worker().shard().units(),
        reference_units(&state.state, true),
        "the opening set"
    );
    let mut held = run.hold_shard.map(|_| lock.lock().unwrap());
    let (mut percent, mut pushed, mut rolled) = (100, 0usize, 0usize);
    for (b, block) in all.iter().take(blocks).enumerate() {
        monitor.flush(&state);
        if run.rollback_every.is_some_and(|every| (b + 1) % every == 0) && block.txs.len() > 1 {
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
            // Every other time what was noted is published first, the rest leave it unpublished.
            if rolled % 2 == 0 {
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
                reference_units(&state.state, true),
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
        // Every fifth block the marks are pushed down and up, so that units cross the line.
        if b % 5 == 4 && pushed < 4 {
            let target = [90, 70, 50, 100][pushed];
            for &id in &ids {
                scale_mark(&mut state.state, id, target, percent);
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
        drain(&mut mirror);
        assert_eq!(
            mirror.worker().shard().units(),
            reference_units(&state.state, true),
            "after block {}",
            block.number
        );
        // A held shard is freed after a few blocks and driven until its rebuild is done.
        if b == 15 && held.is_some() {
            drop(held.take());
        }
    }
    drop(held);
    if run.hold_shard.is_some() {
        // Give the freed shard thread time to take what it was sent and be rebuilt.
        let began = Instant::now();
        while Instant::now() - began < Duration::from_millis(300) {
            units(&mut monitor);
        }
    }
    let report = monitor.finish();
    let risk = risk(&report);
    (report, risk, opening, kinds(&path))
}

#[test]
fn a_mirror_equals_the_full_pass_at_one_two_and_four_shards() {
    for (shards, wake) in [(1, false), (2, true), (4, false), (4, true)] {
        let run = Run {
            shards,
            wake,
            rollback_every: None,
            hold_shard: None,
        };
        let (report, risk, opening, kinds) = replay(&run, 20);
        // Each emission once, whatever the number of shards: the ring's frames are the publisher's.
        assert_eq!(
            kinds.records,
            opening.records + risk.records,
            "{shards} shards, wake {wake}"
        );
        assert_eq!(
            kinds.markets,
            opening.markets + risk.market_rows,
            "{shards} shards, wake {wake}"
        );
        assert_eq!(kinds.resets, 1, "the start's, and no other");
        assert_eq!(
            report.feed_frames,
            kinds.records + kinds.markets + kinds.resets + kinds.commits + kinds.other
        );
        assert_eq!(report.feed_lost, 0);
        assert!(report.feed_words > 0);
    }
}

#[test]
fn a_mirror_equals_the_full_pass_through_rollbacks() {
    for (shards, wake) in [(1, true), (4, true)] {
        let run = Run {
            shards,
            wake,
            rollback_every: Some(3),
            hold_shard: None,
        };
        let (report, risk, opening, kinds) = replay(&run, 20);
        assert!(report.rollbacks_republished >= 5, "{report:?}");
        assert_eq!(kinds.records, opening.records + risk.records);
        assert_eq!(kinds.markets, opening.markets + risk.market_rows);
        assert_eq!(kinds.resets, 1, "a rollback republishes, it does not reset");
    }
}

/// Review Focus 5: a shard that fell behind is reset and rebuilt with its own `Reset` and `republish`; the ring
/// is the publisher's emission stream and must not carry them (each broadcast would be seen once per shard, and
/// the reset would wipe the mirror).
#[test]
fn a_shard_that_is_reset_and_rebuilt_leaves_the_ring_alone() {
    let run = Run {
        shards: 4,
        wake: true,
        rollback_every: Some(7),
        hold_shard: Some(1),
    };
    let (report, risk, opening, kinds) = replay(&run, 20);
    assert!(
        report.shard_overflows > 0,
        "the held shard was behind: the test proves little: {report:?}"
    );
    assert!(report.shard_resets > 0, "and it was rebuilt: {report:?}");
    assert_eq!(kinds.resets, 1, "only the start's Reset is in the ring");
    assert_eq!(
        kinds.records,
        opening.records + risk.records,
        "each record once, the rebuild's republish not among them"
    );
    assert_eq!(kinds.markets, opening.markets + risk.market_rows);
}

#[test]
fn a_feed_that_cannot_be_created_is_an_error_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = Risex::new(replay_fixture(1).0);
    let missing = dir.path().join("no/such/dir/updates.ring");
    let error = start_monitor(&options(&missing, 1, true), &mut state)
        .err()
        .unwrap();
    assert!(error.to_string().contains("feed"), "{error}");
}

#[test]
fn a_ring_of_another_run_is_refused_by_an_old_mirror() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    let mut state = Risex::new(replay_fixture(1).0);
    let first = start_monitor(&options(&path, 1, true), &mut state).unwrap();
    let mut mirror = Mirror::open(&path, RING_ID, mirror_worker(true)).unwrap();
    first.finish();
    let mut state = Risex::new(replay_fixture(1).0);
    let second = start_monitor(&options(&path, 1, true), &mut state).unwrap();
    assert!(matches!(mirror.step(), Err(ReadError::OtherRun)));
    second.finish();
}

/// The doubt a run that went on past a cause is in after a rollback begins at the cause, and every reader holds
/// it where it reads one: the workers, the consumer (its doubt lines and its commits), a follower of the ring at
/// the end of what is written, and a reader that joins after the rollback, though each held the doubt of the
/// earlier failure before.
#[test]
fn a_rollback_in_a_condemned_run_leaves_the_workers_a_follower_a_joiner_and_the_consumer_at_the_cause()
 {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    let out = dir.path().join("out.jsonl");
    let (state, _) = replay_fixture(100);
    let mut state = Risex::new(state);
    let mut opts = options(&path, 1, true);
    opts.out = Some(out.clone());
    let mut monitor = start_monitor(&opts, &mut state).unwrap();
    let mut mirror = Mirror::open(&path, RING_ID, mirror_worker(true)).unwrap();
    drain(&mut mirror);
    // A reducer error at one transaction opens a doubt; the run then goes on past a cause at another.
    let (failed, cause) = (At { block: 5, tx: 1 }, At { block: 5, tx: 9 });
    after_tx(&mut monitor, &mut state, true, failed, None);
    monitor.condemned(&state, cause);
    drain(&mut mirror);
    assert_eq!(mirror.worker().shard().suspect(), Some(failed));
    monitor.rolled_back(&state, At { block: 6, tx: 0 });
    drain(&mut mirror);
    let held = monitor.probe::<Risk, _>(|worker: &RiskWorker| worker.shard().suspect());
    assert_eq!(held, [Some(cause)], "the workers");
    assert_eq!(
        mirror.worker().shard().suspect(),
        Some(cause),
        "the follower"
    );
    // A joiner after the rollback starts from a block start, which records the doubt in force.
    monitor.before_tx(&state, 7);
    after_tx(
        &mut monitor,
        &mut state,
        false,
        At { block: 7, tx: 0 },
        None,
    );
    let run = mirror.reader().run_id();
    write_full(&full_path(&path), run, 6, &state.state).unwrap();
    let joined = Mirror::join(&path, RING_ID, Duration::ZERO, mirror_worker(true)).unwrap();
    assert_eq!(joined.worker().shard().suspect(), Some(cause), "the joiner");
    monitor.finish();
    // The consumer's last word on the doubt is the cause, and it was never told the doubt was over.
    let doubts: Vec<serde_json::Value> = std::fs::read_to_string(&out)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|line| line.get("suspect").cloned())
        .collect();
    let last = doubts.last().unwrap();
    assert_eq!(
        (last["block"].as_u64(), last["tx"].as_u64()),
        (Some(5), Some(9))
    );
    assert!(doubts.iter().all(|doubt| !doubt.is_null()), "{doubts:?}");
}
