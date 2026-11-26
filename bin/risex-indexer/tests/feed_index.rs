//! The monitor's block index (`Writer::block_starts`): one entry where the pending thread starts a block above
//! the last, before that block's first frame; none for a seal, a time that moved, a settling or a rollback. The
//! real monitor is driven as the pending loop drives it (`before_tx` before each transaction), over the replay
//! fixture, with pending ahead of a seal, with a rollback, and with a reducer error that opens a doubt.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::start_monitor;
use rise_engine::host::Host;
use rise_feed::{Entry, Reader, frame::Frame};
use rise_plugin::At;
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_risk::{RING_ID, RiskItem};
use risex_testkit::replay_fixture;
use std::path::Path;

fn options(path: &Path) -> MonitorOptions {
    MonitorOptions {
        shards: 1,
        wake: true,
        queue: 1_024,
        shard_queue: 65_536,
        batch: 1,
        out: None,
        hold: None,
        shard_hold: None,
        feed: Some((path.to_path_buf(), 256 << 20)),
    }
}

/// How a run is driven.
#[derive(Default)]
struct Run {
    /// The seal of each block comes after the transactions of the next, as when pending is ahead.
    ahead: bool,
    /// Pending is replaced by sealed in the middle of this block (the index in the run), which is then applied
    /// whole.
    rollback_at: Option<usize>,
    /// A reducer error in the last transaction of this block (index), settled by the seal of that block.
    doubt_at: Option<usize>,
    /// This block (index) has no transactions in the pending stream: its seal moves the time on its own.
    empty: Option<usize>,
}

/// What a run left: the blocks that had transactions, in order, and the ring's file.
struct Left {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    /// The blocks an entry is due for: those the pending state starts with a transaction, and a block it
    /// never saw one of, when its seal moves the pending time into a block above the last entry.
    expected: Vec<u64>,
    /// The `At` of the transaction that failed.
    failed: Option<At>,
}

/// One block as the pending loop applies it: `before_tx`, the reducer, `note_tx`; flushed after the last.
fn apply_block(
    monitor: &mut Host<Risex>,
    state: &mut Risex,
    block: &rise_source::Block,
    txs: usize,
    fail_last: bool,
) -> Option<At> {
    let mut failed = None;
    state.state.begin_block(block.timestamp);
    for (i, tx) in block.txs[..txs].iter().enumerate() {
        monitor.before_tx(state, block.number);
        let report = state.state.apply_tx(&tx.logs);
        state.state.opened_markets();
        state.state.take_inexact();
        let at = At {
            block: block.number,
            tx: tx.tx_index,
        };
        let errors = !report.is_clean() || (fail_last && i + 1 == txs);
        if errors && failed.is_none() {
            failed = Some(at);
        }
        monitor.note_tx(state, tx, errors, at, None);
    }
    monitor.flush(state);
    failed
}

fn seal(monitor: &mut Host<Risex>, state: &Risex, number: u64, timestamp: u64) {
    monitor.flush(state);
    monitor.time_moved(
        state,
        At {
            block: number,
            tx: 0,
        },
        timestamp,
    );
    monitor.sealed(state, number);
}

fn drive(run: &Run, blocks: usize) -> Left {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    let (state, mut all) = replay_fixture(100);
    let mut state = Risex::new(state);
    if let Some(empty) = run.empty {
        all[empty].txs.clear();
    }
    let mut monitor = start_monitor(&options(&path), &mut state).unwrap();
    let (mut expected, mut failed, mut last_entry) = (Vec::new(), None, 0u64);
    // The block whose seal comes next, with its timestamp.
    let mut owed: Option<(u64, u64)> = None;
    for (b, block) in all.iter().take(blocks).enumerate() {
        if run.rollback_at == Some(b) && block.txs.len() > 1 {
            let sealed = state.state.clone();
            apply_block(&mut monitor, &mut state, block, block.txs.len() / 2, false);
            state.state.restore_from(&sealed);
            monitor.rolled_back(
                &state,
                At {
                    block: block.number,
                    tx: 0,
                },
            );
        }
        let fail_last = run.doubt_at == Some(b) && !block.txs.is_empty();
        if let Some(at) = apply_block(&mut monitor, &mut state, block, block.txs.len(), fail_last) {
            failed.get_or_insert(at);
        }
        if !block.txs.is_empty() && block.number > last_entry {
            expected.push(block.number);
            last_entry = block.number;
        }
        if run.ahead {
            // The seal of the block before comes now, after this block's transactions.
            if let Some((number, timestamp)) = owed.replace((block.number, block.timestamp)) {
                if number > last_entry {
                    expected.push(number);
                    last_entry = number;
                }
                seal(&mut monitor, &state, number, timestamp);
            }
        } else {
            if block.number > last_entry {
                expected.push(block.number);
                last_entry = block.number;
            }
            seal(&mut monitor, &state, block.number, block.timestamp);
        }
    }
    if let Some((number, timestamp)) = owed {
        if number > last_entry {
            expected.push(number);
        }
        seal(&mut monitor, &state, number, timestamp);
    }
    monitor.finish();
    Left {
        _dir: dir,
        path,
        expected,
        failed,
    }
}

/// Every entry of the index, by block.
fn entries(path: &Path) -> Vec<Entry> {
    let reader = Reader::attach(path, RING_ID).unwrap();
    let mut out = Vec::new();
    let mut after = 0;
    while let Some(entry) = reader.entry_after(after).unwrap() {
        after = entry.block;
        out.push(entry);
    }
    out
}

/// The frames of the ring from its first, each with the ring position after it.
fn frames(path: &Path) -> Vec<(Frame<RiskItem>, u64)> {
    let mut reader = Reader::open(path, RING_ID).unwrap();
    let mut scratch = Vec::new();
    let mut out = Vec::new();
    while let Some(frame) = reader.next::<RiskItem>(&mut scratch).unwrap() {
        out.push((frame, reader.position()));
    }
    out
}

/// The cut, in every way it can be wrong: an entry per block with transactions and no other, each at a frame
/// boundary, and no frame of the block (or a later one) before it.
fn check_cut(left: &Left) {
    let index = entries(&left.path);
    assert_eq!(
        index.iter().map(|e| e.block).collect::<Vec<_>>(),
        left.expected,
        "one entry for each block the pending state starts, in order, none for a seal behind a newer entry or a replay"
    );
    let frames = frames(&left.path);
    for entry in &index {
        assert!(
            entry.position == 0 || frames.iter().any(|(_, after)| *after == entry.position),
            "block {}: position {} is not a frame boundary",
            entry.block,
            entry.position
        );
        for (frame, after) in &frames {
            if *after > entry.position {
                break;
            }
            // Before the entry, no transaction of the block or a later one was published. A commit carries the
            // `At` of its transaction, and of a seal or a rollback, which are older blocks' or the same block's
            // earlier ones.
            if let Frame::Commit { at, .. } = frame {
                assert!(
                    at.block < entry.block,
                    "a commit of block {} before the entry of block {}",
                    at.block,
                    entry.block
                );
            }
        }
    }
}

#[test]
fn an_entry_is_made_for_each_block_the_pending_state_starts() {
    check_cut(&drive(&Run::default(), 25));
}

#[test]
fn a_seal_after_the_next_blocks_transactions_makes_no_entry_and_cuts_nothing() {
    let left = drive(
        &Run {
            ahead: true,
            ..Run::default()
        },
        25,
    );
    check_cut(&left);
    // The seal's commit, with the older block, is after the newer block's entry: it is a frame past a cut, not
    // a cut.
    let index = entries(&left.path);
    let frames = frames(&left.path);
    let later_seal = frames.iter().any(|(frame, after)| {
        matches!(frame, Frame::Commit { at, .. }
            if index.iter().any(|e| at.block < e.block && *after > e.position && at.tx == 0))
    });
    assert!(later_seal, "the run must have a seal behind a newer entry");
}

#[test]
fn a_rollback_makes_no_entry_and_the_replay_of_its_block_makes_none() {
    for ahead in [false, true] {
        let left = drive(
            &Run {
                ahead,
                rollback_at: Some(10),
                ..Run::default()
            },
            25,
        );
        check_cut(&left);
        let frames = frames(&left.path);
        assert!(
            frames
                .iter()
                .any(|(frame, _)| matches!(frame, Frame::Settled)),
            "the rollback's settling is in the ring"
        );
    }
}

#[test]
fn an_entry_made_during_a_doubt_carries_it_and_one_after_the_settling_does_not() {
    let left = drive(
        &Run {
            doubt_at: Some(8),
            ..Run::default()
        },
        25,
    );
    check_cut(&left);
    let failed = left.failed.expect("a transaction failed");
    let index = entries(&left.path);
    // The seal of the failing block settles the doubt: the entry of the block after it has none. The blocks
    // between the failure and the seal are only the block itself (no `ahead`).
    let next = index.iter().find(|e| e.block > failed.block).unwrap();
    assert_eq!(next.doubt, None, "settled by the seal of the failing block");
    // With the seals behind, the next block starts inside the doubt.
    let left = drive(
        &Run {
            ahead: true,
            doubt_at: Some(8),
            ..Run::default()
        },
        25,
    );
    check_cut(&left);
    let failed = left.failed.unwrap();
    let during = entries(&left.path)
        .into_iter()
        .find(|e| e.block > failed.block)
        .unwrap();
    assert_eq!(during.doubt, Some(failed), "the next block starts suspect");
}

/// A block pending never saw a transaction of: its seal moves the pending time on its own, and what that publishes
/// is newer than the sealed state of the block before. A reader joining from that block must find the entry
/// before it, or it would never see the move.
#[test]
fn a_block_without_transactions_sealed_before_a_newer_one_starts_makes_an_entry_before_its_time_frames()
 {
    for ahead in [false, true] {
        let left = drive(
            &Run {
                ahead,
                empty: Some(10),
                ..Run::default()
            },
            25,
        );
        check_cut(&left);
        let empty = entries(&left.path)
            .iter()
            .any(|entry| entry.block == risex_testkit::replay_blocks(100)[10].number);
        assert_eq!(
            empty, !ahead,
            "an entry for the empty block only when its seal is the first to reach it"
        );
    }
}
