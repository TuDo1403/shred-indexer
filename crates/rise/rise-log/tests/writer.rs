//! The writer thread: what it keeps, skips and drops.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use alloy::primitives::{Address, B256, Bytes, Log};
use common::{TRACKED, meta};
use rise_log::{
    DEFAULT_LEVEL, LogError, LoggedBlock, Reader, WriterConfig, level_range, spawn, spawn_with,
};
use rise_source::{Block, TxLogs};

fn config(dir: &std::path::Path, segment_blocks: u64, queue: usize) -> WriterConfig {
    WriterConfig {
        dir: dir.to_path_buf(),
        meta: meta(),
        segment_blocks,
        queue,
        level: 3,
    }
}

fn block(number: u64) -> Arc<Block> {
    Arc::new(Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: number,
        txs: vec![TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(1),
            from: Address::ZERO,
            first_log_index: 0,
            logs: vec![Log::new_unchecked(
                TRACKED[0],
                vec![B256::repeat_byte(2)],
                Bytes::from(vec![number as u8]),
            )],
        }],
    })
}

fn push_range(handle: &rise_log::LogHandle, from: u64, to: u64) {
    for n in from..to {
        // The queue is bounded: wait for room so that a test's blocks are all taken.
        while !handle.push(block(n)) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn pushed_blocks_are_in_the_log_after_finish() {
    let dir = tempfile::tempdir().unwrap();
    let handle = spawn(config(dir.path(), 1_000, 600)).unwrap();
    push_range(&handle, 0, 2_500);
    let stats = handle.finish();
    // `push_range` retries a full queue, so `dropped` counts its retries and is not asserted here.
    assert_eq!(
        (
            stats.written,
            stats.segments_sealed,
            stats.gaps,
            stats.failed
        ),
        (2_500, 2, 0, false)
    );
    assert!(
        dir.path().join("segments/0-999.rxl").exists()
            && dir.path().join("segments/1000-1999.rxl").exists()
    );
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(0, 2_499)]);
}

#[test]
fn blocks_the_log_already_holds_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let first = spawn(config(dir.path(), 1_000, 600)).unwrap();
    push_range(&first, 0, 10);
    first.finish();
    let second = spawn(config(dir.path(), 1_000, 600)).unwrap();
    push_range(&second, 5, 15);
    let stats = second.finish();
    assert_eq!((stats.written, stats.skipped_known, stats.gaps), (5, 5, 0));
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage(), [(0, 14)]);
    let got: Vec<LoggedBlock> = reader.blocks(0, 14).collect::<Result<_, _>>().unwrap();
    assert_eq!(
        got.iter().map(|b| b.number).collect::<Vec<_>>(),
        (0..15).collect::<Vec<_>>()
    );
}

#[test]
fn a_jump_starts_a_new_segment_and_counts_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let handle = spawn(config(dir.path(), 1_000, 600)).unwrap();
    push_range(&handle, 0, 5);
    push_range(&handle, 9, 12);
    let stats = handle.finish();
    assert_eq!(
        (stats.written, stats.gaps, stats.segments_sealed),
        (8, 1, 1)
    );
    assert!(dir.path().join("segments/0-4.rxl").exists());
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage(), [(0, 4), (9, 11)]);
}

#[test]
fn a_full_queue_drops_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let (release, gate) = mpsc::channel::<()>();
    let handle = spawn_with(
        config(dir.path(), 1_000, 2),
        move |_: &LoggedBlock| -> Result<(), LogError> {
            // Blocks until the test drops `release`, like a disk that has stalled.
            let _ = gate.recv();
            Ok(())
        },
    )
    .unwrap();
    let started = Instant::now();
    let taken = (0..100).filter(|n| handle.push(block(*n))).count();
    // A push that blocked would hang the test and not reach this, so the bound only catches one that waits a little
    // each time (5 ms of the 98 refused pushes make half a second). A loaded machine does not take that long.
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    assert!(taken < 100);
    assert_eq!(handle.stats().dropped, 100 - taken as u64);
    drop(release);
    let stats = handle.finish();
    assert_eq!(stats.dropped, 100 - taken as u64);
}

#[test]
fn a_failed_disk_stops_the_writer_and_not_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    // Two blocks to a segment: the second append seals, and sealing needs the directory.
    let handle = spawn(config(&log, 2, 600)).unwrap();
    push_range(&handle, 0, 1);
    while handle.stats().written < 1 {
        std::thread::sleep(Duration::from_millis(1));
    }
    std::fs::remove_dir_all(&log).unwrap();
    push_range(&handle, 1, 2);
    let deadline = Instant::now() + Duration::from_secs(10);
    while handle.push(block(2)) {
        assert!(Instant::now() < deadline, "the writer never stopped");
        std::thread::sleep(Duration::from_millis(1));
    }
    let stats = handle.finish();
    assert!(stats.failed);
    assert!(stats.dropped > 0);
}

#[test]
fn a_damaged_old_segment_does_not_stop_the_writer_from_starting() {
    let dir = tempfile::tempdir().unwrap();
    let first = spawn(config(dir.path(), 5, 600)).unwrap();
    push_range(&first, 0, 12);
    first.finish();
    // Rot in the head of the oldest sealed segment: reading it is an error, writing past it is not.
    let old = dir.path().join("segments/0-4.rxl");
    let mut bytes = std::fs::read(&old).unwrap();
    bytes[5] ^= 0xff;
    std::fs::write(&old, bytes).unwrap();
    let second = spawn(config(dir.path(), 5, 600)).unwrap();
    push_range(&second, 12, 14);
    let stats = second.finish();
    assert_eq!((stats.written, stats.failed), (2, false));
}

#[test]
fn a_sealed_segment_above_the_open_one_does_not_stop_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    // A backfill past the end of the log wrote 151-1150 while open.rxl holds 100..150.
    common::append(dir.path(), 100, 150);
    common::seal_to(dir.path(), 151, 1_150);
    let handle = spawn(config(dir.path(), 1_000, 600)).unwrap();
    push_range(&handle, 1_151, 1_160);
    let stats = handle.finish();
    assert_eq!((stats.written, stats.failed, stats.gaps), (9, false, 0));
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(100, 1_159)]);
}

#[test]
fn a_block_the_format_cannot_hold_is_left_out_and_the_writer_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let handle = spawn(config(dir.path(), 1_000, 600)).unwrap();
    push_range(&handle, 0, 2);
    // A transaction of 65,536 tracked logs: the log count of a transaction is a u16.
    let mut huge = block(2);
    let log = huge.txs[0].logs[0].clone();
    Arc::get_mut(&mut huge).unwrap().txs[0].logs = vec![log; 65_536];
    while !handle.push(Arc::clone(&huge)) {
        std::thread::sleep(Duration::from_millis(1));
    }
    push_range(&handle, 3, 5);
    let stats = handle.finish();
    assert_eq!((stats.written, stats.failed, stats.gaps), (4, false, 1));
    assert_eq!(
        Reader::open(dir.path()).unwrap().coverage(),
        [(0, 1), (3, 4)]
    );
}

/// The default is a level zstd takes, and the range is wider than the default: a flag that refuses a level outside
/// it still takes every sensible one.
#[test]
fn the_default_level_is_one_zstd_takes() {
    let range = level_range();
    assert!(range.contains(&DEFAULT_LEVEL));
    assert!(range.contains(&1) && range.contains(&19), "{range:?}");
}
