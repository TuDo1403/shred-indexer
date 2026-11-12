//! The follow loop against a block source and a shred channel built from the same blocks.
#![allow(clippy::unwrap_used, missing_docs)]

use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256, Bytes, Log};
use risex_indexer::follow::{Digest, FollowReport, SealCheck, run};
use risex_order::{Apply, Cause, Follower, Ordered};
use risex_source::{
    Block, BlockSource, SourceError, TxLogs,
    shred::{self, GapReason, Receipt, Shred, ShredTx, StreamItem, Tx},
};
use tokio::sync::mpsc;

const START: u64 = 100;
const POLL: Duration = Duration::from_millis(10);

fn tx(tx_index: u32, seed: u8) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(seed),
        logs: vec![Log::new_unchecked(
            Address::repeat_byte(seed),
            vec![B256::repeat_byte(seed)],
            Bytes::from(vec![seed]),
        )],
    }
}

/// Three blocks from `START`, two transactions each.
fn blocks() -> Vec<Block> {
    (0..3u8)
        .map(|i| Block {
            number: START + u64::from(i),
            hash: B256::repeat_byte(0xb0 + i),
            timestamp: 1_000 + u64::from(i),
            txs: vec![tx(0, 2 * i + 1), tx(1, 2 * i + 2)],
        })
        .collect()
}

/// The shreds of `blocks`, one transaction per shred.
fn shreds(blocks: &[Block]) -> Vec<Shred> {
    blocks
        .iter()
        .flat_map(|block| {
            block.txs.iter().map(|tx| Shred {
                block_number: block.number,
                block_timestamp: block.timestamp,
                shred_idx: tx.tx_index,
                transactions: vec![ShredTx {
                    transaction: Tx {
                        from: None,
                        to: None,
                        input: Bytes::new(),
                        hash: tx.tx_hash,
                    },
                    receipt: Receipt {
                        status: Some(1),
                        logs: tx
                            .logs
                            .iter()
                            .map(|l| shred::Log {
                                address: l.address,
                                topics: l.data.topics().to_vec(),
                                data: l.data.data.clone(),
                            })
                            .collect(),
                    },
                }],
                state_changes: Default::default(),
            })
        })
        .collect()
}

/// Serves `blocks` after `latency`, and `NotYetAvailable` past their end.
struct VecSource {
    blocks: Vec<Block>,
    latency: Duration,
}

impl BlockSource for VecSource {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        tokio::time::sleep(self.latency).await;
        self.blocks
            .iter()
            .find(|b| b.number == number)
            .cloned()
            .ok_or(SourceError::NotYetAvailable(number))
    }
}

/// Runs the follow loop over `shreds`, all delivered before the first sealed block, stopping after
/// `stop_after` of (paused) time.
async fn follow(shreds: Vec<Shred>, latency: Duration, stop_after: Duration) -> FollowReport {
    let (tx, rx) = mpsc::channel(64);
    for shred in shreds {
        let recv = Instant::now();
        tx.send(StreamItem::Shred { shred, recv }).await.unwrap();
    }
    drop(tx);
    let source = VecSource {
        blocks: blocks(),
        latency,
    };
    run(START, rx, source, POLL, tokio::time::sleep(stop_after))
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn clean_stream_seals_every_block_from_shreds() {
    let report = follow(shreds(&blocks()), POLL, Duration::from_secs(1)).await;
    assert_eq!(report.blocks, 3);
    assert_eq!(report.stats.seals_from_shreds, 3);
    assert_eq!(report.stats.rollbacks, 0);
    assert!(report.digests_equal);
}

#[tokio::test(start_paused = true)]
async fn corrupted_shred_is_rolled_back_and_digests_still_agree() {
    let mut shreds = shreds(&blocks());
    shreds[2].transactions[0].receipt.logs[0].data = Bytes::from_static(b"corrupted");
    let report = follow(shreds, POLL, Duration::from_secs(1)).await;
    assert_eq!(report.stats.rollbacks, 1);
    assert_eq!(report.stats.seals_from_shreds, 2);
    assert_eq!(report.stats.seals_from_receipts, 1);
    assert!(report.digests_equal);
}

#[tokio::test(start_paused = true)]
async fn no_shreds_at_all_catches_up_from_receipts() {
    let report = follow(Vec::new(), POLL, Duration::from_secs(1)).await;
    assert_eq!(report.stats.seals_from_receipts, 3);
    assert_eq!(report.stats.rollbacks, 0);
    assert!(report.digests_equal);
}

/// Every sealed block arrives after the stop: the loop must still seal what pending holds, or the two
/// digests could never be compared.
#[tokio::test(start_paused = true)]
async fn stop_waits_until_the_blocks_pending_holds_are_sealed() {
    let report = follow(
        shreds(&blocks()),
        Duration::from_secs(10),
        Duration::from_secs(1),
    )
    .await;
    assert_eq!(report.blocks, 3);
    assert_eq!(report.stats.seals_from_shreds, 3);
    assert!(report.digests_equal);
}

#[test]
fn digest_ignores_logless_transactions() {
    let mut digest = Digest::default();
    digest.apply(
        START,
        1_000,
        &TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(9),
            logs: Vec::new(),
        },
    );
    assert_eq!(digest, Digest::default());
    digest.apply(START, 1_000, &tx(1, 1));
    assert_eq!(digest.txs, 1);
    assert_ne!(digest.hash, B256::ZERO);
}

#[test]
fn digest_depends_on_the_block_the_timestamp_and_the_logs() {
    let of = |block, timestamp, tx: &TxLogs| {
        let mut digest = Digest::default();
        digest.apply(block, timestamp, tx);
        digest.hash
    };
    let base = of(START, 1_000, &tx(0, 1));
    assert_ne!(base, of(START + 1, 1_000, &tx(0, 1)));
    assert_ne!(base, of(START, 1_001, &tx(0, 1)));
    let mut other_log = tx(0, 1);
    other_log.logs[0].data = alloy::primitives::LogData::new_unchecked(
        vec![B256::repeat_byte(1)],
        Bytes::from_static(b"other"),
    );
    assert_ne!(base, of(START, 1_000, &other_log));
}

#[test]
fn report_serializes_flat() {
    let v = serde_json::to_value(FollowReport::default()).unwrap();
    assert_eq!(v["rollbacks"], 0);
    assert_eq!(v["digests_equal"], false);
}

fn item(shred: Shred) -> StreamItem {
    StreamItem::Shred {
        shred,
        recv: Instant::now(),
    }
}

/// The stream lost the second shred of block 100 and said so: the block must be marked broken, not found
/// incomplete only when it seals.
#[tokio::test(start_paused = true)]
async fn stream_gap_reaches_the_orderer() {
    let shreds = shreds(&blocks());
    let (tx, rx) = mpsc::channel(64);
    tx.send(item(shreds[0].clone())).await.unwrap();
    let gap = StreamItem::Gap {
        after: Some((START, 0)),
        next: (START + 1, 0),
        reason: GapReason::Reconnect,
    };
    tx.send(gap).await.unwrap();
    for shred in &shreds[2..4] {
        tx.send(item(shred.clone())).await.unwrap();
    }
    drop(tx);
    let source = VecSource {
        blocks: blocks(),
        latency: POLL,
    };
    let report = run(
        START,
        rx,
        source,
        POLL,
        tokio::time::sleep(Duration::from_secs(1)),
    )
    .await
    .unwrap();
    assert_eq!(report.stream_gaps, 1);
    assert_eq!(report.stats.broken_blocks, 1);
    assert_eq!(report.stats.rollbacks, 1);
    assert!(report.digests_equal);
}

/// Shreds that arrive after the stop: the block pending is in is still completed, a later block is not
/// started, so the run ends at the first seal and without a rollback.
#[tokio::test(start_paused = true)]
async fn after_the_stop_only_the_block_pending_is_in_takes_shreds() {
    let shreds = shreds(&blocks());
    let (tx, rx) = mpsc::channel(64);
    tx.send(item(shreds[0].clone())).await.unwrap();
    let late = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        for shred in &shreds[1..4] {
            tx.send(item(shred.clone())).await.unwrap();
        }
        // Keep the channel open past the end of the run.
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    let source = VecSource {
        blocks: blocks(),
        latency: Duration::from_secs(5),
    };
    let report = run(
        START,
        rx,
        source,
        POLL,
        tokio::time::sleep(Duration::from_secs(1)),
    )
    .await
    .unwrap();
    late.abort();
    assert_eq!(report.blocks, 1);
    assert_eq!(report.stats.shred_txs, 2);
    assert_eq!(report.stats.seals_from_shreds, 1);
    assert_eq!(report.stats.rollbacks, 0);
    assert!(report.digests_equal);
}

/// Pending holds a block that never seals: the run must end with an error, not wait forever.
#[tokio::test(start_paused = true)]
async fn a_block_that_never_seals_ends_the_run_with_an_error() {
    let (tx, rx) = mpsc::channel(64);
    tx.send(item(shreds(&blocks())[0].clone())).await.unwrap();
    drop(tx);
    let source = VecSource {
        blocks: Vec::new(),
        latency: POLL,
    };
    let run = run(
        START,
        rx,
        source,
        POLL,
        tokio::time::sleep(Duration::from_secs(1)),
    );
    let result = tokio::time::timeout(Duration::from_secs(3600), run)
        .await
        .expect("the run must end by itself");
    let error = result.unwrap_err().to_string();
    assert!(error.contains("100"), "{error}");
}

const fn seal(block: Block, from_shreds: bool) -> Ordered {
    Ordered::Seal { block, from_shreds }
}

const fn pending_tx(block: &Block, tx: TxLogs) -> Ordered {
    Ordered::Tx {
        block: block.number,
        timestamp: block.timestamp,
        tx,
    }
}

#[test]
fn seal_from_shreds_that_pending_held_exactly_is_not_a_mismatch() {
    let block = blocks().remove(0);
    let mut follower = Follower::new(Digest::default());
    let mut check = SealCheck::default();
    for tx in &block.txs {
        check.on(&pending_tx(&block, tx.clone()), &mut follower);
    }
    check.on(&seal(block, true), &mut follower);
    assert_eq!(check.mismatches, 0);
}

/// A later rollback copies sealed over pending and hides the difference from a comparison at the end.
#[test]
fn seal_from_shreds_that_pending_did_not_hold_is_counted_even_after_a_rollback() {
    let block = blocks().remove(0);
    let mut follower = Follower::new(Digest::default());
    let mut check = SealCheck::default();
    check.on(&pending_tx(&block, tx(0, 0x77)), &mut follower);
    check.on(&seal(block, true), &mut follower);
    check.on(
        &Ordered::Rollback {
            block: START + 1,
            cause: Cause::Broken,
        },
        &mut follower,
    );
    assert_eq!(follower.pending(), follower.sealed());
    assert_eq!(check.mismatches, 1);
}

#[test]
fn seal_from_shreds_of_a_block_pending_never_saw_is_counted() {
    let mut follower = Follower::new(Digest::default());
    let mut check = SealCheck::default();
    check.on(&seal(blocks().remove(0), true), &mut follower);
    assert_eq!(check.mismatches, 1);
}

#[test]
fn seal_from_receipts_is_never_a_mismatch() {
    let mut follower = Follower::new(Digest::default());
    let mut check = SealCheck::default();
    check.on(&seal(blocks().remove(0), false), &mut follower);
    assert_eq!(check.mismatches, 0);
}
