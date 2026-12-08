//! The monitor's batching as the follow loop drives it: noted transactions are published before the block's
//! time moves and at every flush the units equal the full pass.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{monitor_options, start_monitor, units};
use rise_plugin::At;
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_testkit::reference_units;

fn fixture() -> (Risex, Vec<rise_source::Block>) {
    let (state, blocks) = risex_testkit::replay_fixture(100);
    (Risex::new(state), blocks)
}

fn options(batch: usize) -> MonitorOptions {
    MonitorOptions {
        batch,
        ..monitor_options()
    }
}

/// Drives the monitor over `blocks` blocks of the fixture as the follow loop does, except that nothing flushes
/// at the end of a block: only `batch` and the first transaction of the next block do. At each of those
/// boundaries the monitor's units must equal a full pass of the state as it stands, which is before the new
/// block's time. Returns the transactions and the flushes.
fn drive(batch: usize, blocks: usize) -> (u64, u64) {
    let (mut state, all) = fixture();
    let mut monitor = start_monitor(&options(batch), &mut state).unwrap();
    let (mut txs, mut flushes, mut checked) = (0u64, 0u64, 0u64);
    for block in all.iter().take(blocks) {
        for (n, tx) in block.txs.iter().enumerate() {
            let noted = monitor.pending_notes();
            monitor.before_tx(&state, block.number);
            if n == 0 && noted > 0 {
                assert_eq!(
                    monitor.pending_notes(),
                    0,
                    "a batch must not reach into block {}",
                    block.number
                );
                assert_eq!(
                    units(&mut monitor),
                    reference_units(&state.state, true),
                    "before the time moves to block {}",
                    block.number
                );
                checked += 1;
            }
            if n == 0 {
                state.state.begin_block(block.timestamp);
            }
            let report = state.state.apply_tx(&tx.logs);
            state.state.opened_markets();
            state.state.take_inexact();
            let before = monitor.pending_notes();
            monitor.note_tx(
                &mut state,
                tx,
                !report.is_clean(),
                At {
                    block: block.number,
                    tx: tx.tx_index,
                },
                None,
            );
            txs += 1;
            // The batch limit flushed it.
            if monitor.pending_notes() == 0 {
                assert_eq!(before + 1, batch.max(1));
                assert_eq!(
                    units(&mut monitor),
                    reference_units(&state.state, true),
                    "at a full batch"
                );
                checked += 1;
                flushes += 1;
            }
        }
        if block.txs.is_empty() {
            monitor.flush(&state);
            monitor.time_moved(
                &state,
                At {
                    block: block.number,
                    tx: 0,
                },
                block.timestamp,
            );
        }
        monitor.sealed(&state, block.number);
    }
    monitor.flush(&state);
    assert_eq!(
        units(&mut monitor),
        reference_units(&state.state, true),
        "at the end"
    );
    assert!(checked > 0, "no boundary was checked");
    let report = monitor.finish();
    assert_eq!(report.batch, batch as u64);
    (txs, report.flushes.max(flushes))
}

#[test]
fn a_batch_never_spans_a_block_and_is_published_before_the_time_moves() {
    for batch in [8, 32, 1_000] {
        let (txs, flushes) = drive(batch, 14);
        assert!(
            flushes < txs,
            "batch {batch}: {flushes} flushes for {txs} transactions"
        );
    }
}

#[test]
fn a_batch_of_one_publishes_every_transaction() {
    let (txs, flushes) = drive(1, 6);
    assert_eq!(flushes, txs);
}
