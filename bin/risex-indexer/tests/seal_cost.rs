//! What a sealed block costs the follow loop: a stretch of a recorded event log replayed through `run` in real
//! time, shreds of every block delivered before its receipts, and the loop's own timings printed as JSON.
//! Without `RISEX_LOG_DIR` it returns at once.
//!
//! `RISEX_LOG_DIR=<copy of a log directory> [RISEX_BLOCKS=2000] [RISEX_OUT=<final snapshot>]
//! [RISEX_EXPECT=<snapshot the final state must equal>] [RISEX_ALTER_EVERY=<n>] [RISEX_PENDING_THREAD=1]
//! [RISEX_SNAPSHOT_EVERY=<blocks between periodic snapshots, default `run`'s `state.snap` period>]
//! cargo test --release -p risex-indexer --test seal_cost -- --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    path::Path,
    sync::atomic::AtomicU64,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use common::{GatedSource, RunReport, env, shreds};
use rise_engine::run::{OnError, RunOptions, RunPaths, run};
use rise_source::{Block, shred::StreamItem};
use rise_store::{Header, SCHEMA_VERSION};
use risex_config::Emitters;
use risex_indexer::glue::{NodeReads, RisexGlue};
use risex_indexer::start::{Start, StartFrom};
use risex_state::reducer_version;
use tokio::sync::mpsc;

/// The log holds every grid the run could ask about: nothing is confirmed against a node here.
struct NoBooks;

impl NodeReads for NoBooks {
    async fn book_config(
        &self,
        _market: u16,
        _block: alloy::primitives::B256,
    ) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("offline"))
    }
}

/// The one place the test calls `run`.
async fn run_it(
    paths: &RunPaths,
    options: &RunOptions,
    start: Start,
    shreds: mpsc::Receiver<StreamItem>,
    source: GatedSource,
    stop: impl Future<Output = ()>,
) -> eyre::Result<RunReport> {
    run(
        paths,
        options,
        start,
        shreds,
        source,
        Arc::new(RisexGlue::new(
            NoBooks,
            Emitters::empty(),
            common::no_implementations(),
        )),
        stop,
        pending(),
        None,
    )
    .await
}

/// The shreds of `block`, with the first two swapped when `alter`: the receipts then differ from them in
/// order, and the block rolls back.
fn block_shreds(block: &Block, alter: bool) -> Vec<rise_source::shred::Shred> {
    let mut shreds = shreds(std::slice::from_ref(block));
    // The log keeps only the transactions with logs, so its indexes have holes: the orderer wants the
    // shreds of a block numbered 0, 1, 2, ...
    for (idx, shred) in (0..).zip(&mut shreds) {
        shred.shred_idx = idx;
    }
    if alter {
        let (first, rest) = shreds.split_at_mut(1);
        std::mem::swap(&mut first[0].transactions, &mut rest[0].transactions);
    }
    shreds
}

/// On the engine's stack, as every test that polls `run` is: the libtest thread's 2 MiB is not enough for it.
#[test]
fn the_cost_of_a_seal_on_the_loop() {
    common::threaded_test(measure);
}

#[expect(clippy::too_many_lines, reason = "one replay, start to report")]
async fn measure() {
    let Some(dir) = env("RISEX_LOG_DIR") else {
        eprintln!("RISEX_LOG_DIR is not set: nothing measured");
        return;
    };
    let want: u64 = env("RISEX_BLOCKS").map_or(2_000, |n| n.parse().unwrap());
    let alter_every: Option<u64> = env("RISEX_ALTER_EVERY").map(|n| n.parse().unwrap());
    let dir = Path::new(&dir);

    // The newest state range this build holds with room for `want` blocks after its anchor, else the widest: a range
    // whose anchor another build wrote has no state to start from.
    let history = risex_dapp::history::open(dir).unwrap();
    let (ranges, _) = history.held_and_set_aside();
    let range = ranges
        .iter()
        .rev()
        .find(|r| r.last - r.anchor >= want)
        .or_else(|| ranges.iter().max_by_key(|r| r.last - r.anchor))
        .expect("the log directory has no state range");
    let from = range.anchor;
    let count = want.min(range.last - range.anchor);
    let at = history.state_at(from, None).unwrap();
    let start = Start {
        header: Header {
            schema: SCHEMA_VERSION,
            reducer: reducer_version(),
            chain_id: at.chain_id,
            block: at.block,
            block_hash: at.hash,
            timestamp: at.timestamp,
            checksum: Default::default(),
        },
        state: at.state,
        from: StartFrom::History,
        replayed: 0,
    };

    // The snapshot's block first: the run checks its hash against the endpoint.
    let mut blocks = vec![Block {
        parent_hash: None,
        number: from,
        hash: at.hash,
        timestamp: at.timestamp,
        txs: Vec::new(),
    }];
    let reader = rise_log::Reader::open(dir).unwrap();
    for block in reader.blocks(from + 1, from + count) {
        blocks.push(block.unwrap().into_block());
    }
    let txs: usize = blocks.iter().map(|b| b.txs.len()).sum();

    let out = tempfile::tempdir().unwrap();
    let paths = RunPaths {
        out_snapshot: out.path().join("out.snap"),
        out: out.path().join("run"),
        log: None,
    };
    let options = RunOptions {
        chain_id: at.chain_id,
        on_error: OnError::Continue,
        snapshot_every: env("RISEX_SNAPSHOT_EVERY")
            .map_or(rise_engine::options::DEFAULT_SNAPSHOT_EVERY, |n| {
                n.parse().unwrap()
            }),
        history_every: 0,
        feed_full_every: 0,
        poll: Duration::from_millis(1),
        sealed_queue: rise_engine::options::DEFAULT_SEALED_QUEUE,
        pending_thread: env("RISEX_PENDING_THREAD").is_some_and(|v| v == "1"),
    };

    // Shreds of a block go in and are taken by the loop before the block is opened to the source, so
    // pending is always ahead of the sealed side, as it is live.
    let open = Arc::new(AtomicU64::new(from));
    let source = GatedSource {
        blocks: blocks.clone(),
        open: Arc::clone(&open),
    };
    let (tx, rx) = mpsc::channel(256);
    let feeder = tokio::spawn(async move {
        let mut with_two = 0u64;
        for block in &blocks[1..] {
            let two = block.txs.len() >= 2;
            with_two += u64::from(two);
            let alter = two && alter_every.is_some_and(|n| with_two.is_multiple_of(n));
            for shred in block_shreds(block, alter) {
                let recv = Instant::now();
                tx.send(StreamItem::Shred {
                    shred,
                    recv,
                    parsed: recv,
                    storage: None,
                })
                .await
                .unwrap();
            }
            while tx.capacity() < tx.max_capacity() {
                tokio::task::yield_now().await;
            }
            open.store(block.number, Ordering::Relaxed);
        }
    });
    let stop = async {
        feeder.await.unwrap();
    };
    let report = run_it(&paths, &options, start, rx, source, stop)
        .await
        .unwrap();

    println!(
        "{}",
        serde_json::json!({
            "from": from, "blocks": report.blocks, "transactions": txs, "end_block": report.end_block,
            "stats": report.stats,
            "reducer_errors": report.reducer_errors, "pending_errors": report.pending_errors,
            "undecodable": report.undecodable, "inexact": report.inexact,
            "states_equal": report.states_equal,
            "on_tx": report.latency.on_tx, "on_seal": report.latency.on_seal,
            "on_rollback": report.latency.on_rollback, "snapshot_copy": report.snapshot_copy,
            "sealed_backlog_max": report.sealed_backlog_max, "pending_thread": options.pending_thread,
            "shred_to_applied": report.latency.shred_to_applied,
        })
    );
    assert_eq!(report.end_block, from + count);
    assert!(report.states_equal);
    if let Some(path) = env("RISEX_OUT") {
        std::fs::copy(&paths.out_snapshot, path).unwrap();
    }
    if let Some(path) = env("RISEX_EXPECT") {
        let (_, expected) = rise_store::read::<risex_state::state::State>(
            Path::new(&path),
            &risex_state::reducer_version(),
        )
        .unwrap();
        let (_, got) = rise_store::read::<risex_state::state::State>(
            &paths.out_snapshot,
            &risex_state::reducer_version(),
        )
        .unwrap();
        assert!(got == expected, "the final state differs from {path}");
    }
}
