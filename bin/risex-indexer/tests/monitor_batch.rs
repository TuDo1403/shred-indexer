//! The monitor's batching as the follow loop drives it: noted transactions are published before the block's
//! time moves and at every flush the units equal the full pass.
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::Path;

use risex_indexer::monitor::{Monitor, MonitorOptions, Unit};
use risex_state::{margin::Health, state::State};
use risex_views::{At, Verdict, sweep, unhealthy};

fn fixture() -> (State, Vec<risex_source::Block>) {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ));
    let (_, state) = risex_store::read(&dir.join("anchors/26946852.snap")).unwrap();
    let blocks = risex_log::Reader::open(dir)
        .unwrap()
        .blocks(26_946_853, 26_946_952)
        .map(|block| block.unwrap().to_block())
        .collect();
    (state, blocks)
}

/// The units a full pass finds, in the monitor's terms.
fn reference(state: &State) -> Vec<Unit> {
    let bookless = state.markets().any(|(id, _)| state.book(id).is_none());
    let mut units: Vec<Unit> = unhealthy(&sweep(state))
        .into_iter()
        .filter(|(_, market, _)| !(bookless && market.is_none()))
        .map(|(user, market, health)| {
            let verdict = match health {
                Health::Healthy => Verdict::Healthy,
                Health::Liquidatable => Verdict::Liquidatable,
                Health::Closeout => Verdict::Closeout,
            };
            (user, market, verdict)
        })
        .collect();
    units.sort_unstable_by_key(|&(user, market, _)| (user, market));
    units
}

const fn options(batch: usize) -> MonitorOptions {
    MonitorOptions {
        shards: 1,
        wake: true,
        queue: 1_024,
        shard_queue: 65_536,
        batch,
        out: None,
        hold: None,
        shard_hold: None,
    }
}

/// Drives the monitor over `blocks` blocks of the fixture as the follow loop does, except that nothing flushes
/// at the end of a block: only `batch` and the first transaction of the next block do. At each of those
/// boundaries the monitor's units must equal a full pass of the state as it stands, which is before the new
/// block's time. Returns the transactions and the flushes.
fn drive(batch: usize, blocks: usize) -> (u64, u64) {
    let (mut state, all) = fixture();
    let mut monitor = Monitor::start(&options(batch), &mut state).unwrap();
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
                    monitor.units(),
                    reference(&state),
                    "before the time moves to block {}",
                    block.number
                );
                checked += 1;
            }
            if n == 0 {
                state.begin_block(block.timestamp);
            }
            let report = state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            let before = monitor.pending_notes();
            monitor.note_tx(
                &mut state,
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
                assert_eq!(monitor.units(), reference(&state), "at a full batch");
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
            );
        }
        monitor.sealed(block.number);
    }
    monitor.flush(&state);
    assert_eq!(monitor.units(), reference(&state), "at the end");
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
