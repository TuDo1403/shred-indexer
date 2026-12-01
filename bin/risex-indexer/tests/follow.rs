//! The follow loop against a block source and a shred channel built from the same blocks.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    ops::ControlFlow,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use alloy::primitives::{Address, B256, Bytes, Log};
use common::{GatedSource, VecSource, capture, shreds};
use rise_engine::{
    drive::{FollowReport, drive},
    follow::{Digest, SealCheck, run},
    latency::Summary,
};
use rise_order::{Apply, Cause, Follower, Ordered};
use rise_source::{
    Block, BlockSource, SourceError, TxLogs,
    shred::{GapReason, Shred, StreamItem},
};
use tokio::sync::mpsc;

const START: u64 = 100;
const POLL: Duration = Duration::from_millis(10);

fn tx(tx_index: u32, seed: u8) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(seed),
        from: Default::default(),
        first_log_index: 0,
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
            parent_hash: None,
            number: START + u64::from(i),
            hash: B256::repeat_byte(0xb0 + i),
            timestamp: 1_000 + u64::from(i),
            txs: vec![tx(0, 2 * i + 1), tx(1, 2 * i + 2)],
        })
        .collect()
}

/// Runs the follow loop over `shreds`, all delivered before the first sealed block, stopping after
/// `stop_after` of (paused) time.
async fn follow(shreds: Vec<Shred>, latency: Duration, stop_after: Duration) -> FollowReport {
    let (tx, rx) = mpsc::channel(64);
    for shred in shreds {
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
    assert!(report.ok());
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

/// A stream that delivers nothing: every block is applied from its receipts on both sides, so the digests are
/// equal and no seal differs, and no ordering was compared. The follow's verdict is that it proved nothing.
#[tokio::test(start_paused = true)]
async fn a_stream_that_delivers_nothing_is_not_ok() {
    let report = follow(Vec::new(), POLL, Duration::from_secs(1)).await;
    assert!(report.digests_equal);
    assert_eq!(report.seal_digest_mismatches, 0);
    assert!(!report.ok());
}

/// Follow and run read the stream by one rule: the same figures give the same answer in both reports.
#[test]
fn follow_and_run_agree_on_whether_the_stream_held() {
    // (sealed from shreds, receipts after the first of them, receipts since the last of them, held)
    let cases = [
        (0, 0, 0, false),
        (10, 0, 0, true),
        (10, 10, 0, true),
        (10, 11, 0, false),
        (10, 0, 59, true),
        (10, 0, 60, false),
    ];
    for (shreds, after, since, held) in cases {
        let followed = FollowReport {
            digests_equal: true,
            stats: rise_order::Stats {
                seals_from_shreds: shreds,
                ..Default::default()
            },
            receipts_after_catch_up: after,
            receipts_since_shreds: since,
            ..Default::default()
        };
        // Catch-up took 5 blocks, when a block sealed from shreds at all.
        let ran = risex_indexer::glue::Report {
            catch_up_blocks: (shreds != 0).then_some(5),
            blocks: 5 + shreds + after,
            states_equal: true,
            receipts_after_catch_up: after,
            receipts_since_shreds: since,
            ..Default::default()
        };
        let case = (shreds, after, since);
        assert_eq!((case, followed.ok()), (case, held));
        assert_eq!((case, ran.ok()), (case, held));
    }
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
            from: Default::default(),
            first_log_index: 0,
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
    let recv = Instant::now();
    StreamItem::Shred {
        shred,
        recv,
        parsed: recv,
        storage: None,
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

fn seal(block: Block, from_shreds: bool) -> Ordered {
    Ordered::Seal {
        block: std::sync::Arc::new(block),
        from_shreds,
    }
}

fn pending_tx(block: &Block, tx: TxLogs) -> Ordered {
    Ordered::Tx {
        block: block.number,
        timestamp: block.timestamp,
        tx: std::sync::Arc::new(tx),
        storage: None,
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

/// A block applied from its receipts: pending was given its transactions before the seal.
#[test]
fn seal_from_receipts_that_pending_was_given_is_not_a_mismatch() {
    let block = blocks().remove(0);
    let mut follower = Follower::new(Digest::default());
    let mut check = SealCheck::default();
    for tx in &block.txs {
        check.on(&pending_tx(&block, tx.clone()), &mut follower);
    }
    check.on(&seal(block, false), &mut follower);
    assert_eq!(check.mismatches, 0);
}

/// A completion that left a transaction out: the seal is from receipts, and a later rollback hides the
/// difference from a comparison at the end.
#[test]
fn seal_from_receipts_that_pending_did_not_hold_is_counted() {
    let block = blocks().remove(0);
    let mut follower = Follower::new(Digest::default());
    let mut check = SealCheck::default();
    check.on(&pending_tx(&block, block.txs[0].clone()), &mut follower);
    check.on(&seal(block, false), &mut follower);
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

// The sealed fetch: bounded, backed off, and loud when it stalls.

mod fetching {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex, atomic::Ordering},
        time::Duration,
    };

    use super::common::capture;

    use alloy::primitives::B256;
    use rise_engine::drive::{FetchStats, fetch};
    use rise_source::{Block, BlockSource, SourceError};
    use tokio::time::Instant;

    /// What a scripted source does with one call. A call past the script's end is served.
    #[derive(Clone, Copy)]
    enum Step {
        /// Accepts the request and never answers.
        Hang,
        Fail,
        NotYet,
        Serve,
    }

    /// Answers each call from a script and records when it was called.
    struct Scripted {
        script: VecDeque<Step>,
        calls: Arc<Mutex<Vec<Instant>>>,
    }

    impl Scripted {
        fn new(script: &[Step]) -> (Self, Arc<Mutex<Vec<Instant>>>) {
            let calls = Arc::default();
            let source = Self {
                script: script.iter().copied().collect(),
                calls: Arc::clone(&calls),
            };
            (source, calls)
        }
    }

    impl BlockSource for Scripted {
        async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
            self.calls.lock().unwrap().push(Instant::now());
            match self.script.pop_front().unwrap_or(Step::Serve) {
                Step::Hang => std::future::pending().await,
                Step::Fail => Err(SourceError::Transport("connection reset".to_owned())),
                Step::NotYet => Err(SourceError::NotYetAvailable(number)),
                Step::Serve => Ok(Block {
                    parent_hash: None,
                    number,
                    hash: B256::ZERO,
                    timestamp: number,
                    txs: Vec::new(),
                }),
            }
        }
    }

    /// The time between consecutive calls, milliseconds.
    fn gaps_ms(calls: &Mutex<Vec<Instant>>) -> Vec<u128> {
        let calls = calls.lock().unwrap();
        calls
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).as_millis())
            .collect()
    }

    const POLL: Duration = Duration::from_secs(1);

    #[tokio::test(start_paused = true)]
    async fn hung_fetch_times_out_and_is_retried() {
        let (source, calls) = Scripted::new(&[Step::Hang]);
        let stats = Arc::new(FetchStats::default());
        let (_, block) = fetch(source, 7, POLL, Arc::clone(&stats)).await;
        assert_eq!(block.number, 7);
        // Ten seconds for the answer that never came, then the first backoff.
        assert_eq!(gaps_ms(&calls), [10_200]);
        assert_eq!(stats.timeouts.load(Ordering::Relaxed), 1);
        assert_eq!(stats.errors.load(Ordering::Relaxed), 1);
        assert_eq!(stats.stalled_seconds_max.load(Ordering::Relaxed), 10);
    }

    #[tokio::test(start_paused = true)]
    async fn errors_back_off_and_reset_on_success() {
        use Step::{Fail, Serve};
        let (source, calls) = Scripted::new(&[Fail, Fail, Fail, Serve, Fail, Serve]);
        let stats = Arc::new(FetchStats::default());
        let (source, block) = fetch(source, 7, POLL, Arc::clone(&stats)).await;
        assert_eq!(block.number, 7);
        let (_, block) = fetch(source, 8, POLL, Arc::clone(&stats)).await;
        assert_eq!(block.number, 8);
        // 200, 400 and 800 ms; block 8 is asked for at once; its failure starts again at 200 ms.
        assert_eq!(gaps_ms(&calls), [200, 400, 800, 0, 200]);
        assert_eq!(stats.errors.load(Ordering::Relaxed), 4);
        assert_eq!(stats.timeouts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn backoff_is_capped_at_five_seconds() {
        let (source, calls) = Scripted::new(&[Step::Fail; 7]);
        fetch(source, 7, POLL, Arc::default()).await;
        assert_eq!(gaps_ms(&calls), [200, 400, 800, 1_600, 3_200, 5_000, 5_000]);
    }

    #[tokio::test(start_paused = true)]
    async fn stall_is_logged_and_counted() {
        let (captured, _guard) = capture();

        // The node does not have block 7 for 70 seconds, asked once a second.
        let (source, _) = Scripted::new(&[Step::NotYet; 70]);
        let stats = Arc::new(FetchStats::default());
        let (_, block) = fetch(source, 7, POLL, Arc::clone(&stats)).await;
        assert_eq!(block.number, 7);
        assert_eq!(stats.stalled_seconds_max.load(Ordering::Relaxed), 70);
        assert_eq!(stats.errors.load(Ordering::Relaxed), 0);
        let log = captured.log();
        // Once it has been 30 seconds, then once per 30 seconds: at 30 and at 60.
        assert_eq!(
            log.matches("sealed side stalled at block 7").count(),
            2,
            "{log}"
        );
        // And once when it ends, with how long it took.
        assert_eq!(
            log.matches("sealed side advances again block=7 seconds=70")
                .count(),
            1,
            "{log}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_block_that_arrives_without_a_warning_logs_no_recovery() {
        let (captured, _guard) = capture();
        let (source, _) = Scripted::new(&[Step::NotYet; 3]);
        fetch(source, 7, POLL, Arc::default()).await;
        assert!(!captured.log().contains("advances again"));
    }
}

/// Block 100 as its first shred alone, sealed before its second shred, which then arrives three times.
/// `corrupt` changes a log of the first shred, so pending holds something the block does not.
async fn follow_with_late_shreds(corrupt: bool) -> FollowReport {
    let mut shreds = shreds(&blocks());
    if corrupt {
        shreds[0].transactions[0].receipt.logs[0].data = Bytes::from_static(b"corrupted");
    }
    let (tx, rx) = mpsc::channel(64);
    tx.send(item(shreds[0].clone())).await.unwrap();
    let late = shreds[1].clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        for _ in 0..3 {
            tx.send(item(late.clone())).await.unwrap();
        }
    });
    let source = VecSource {
        blocks: blocks(),
        latency: POLL,
    };
    let stop = tokio::time::sleep(Duration::from_secs(1));
    run(START, rx, source, POLL, stop).await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn late_shreds_of_a_rolled_back_block_are_logged_once_and_counted() {
    let (captured, _guard) = capture();
    let report = follow_with_late_shreds(true).await;
    assert_eq!(report.stats.rollbacks, 1);
    assert_eq!(report.late_shreds, 3);
    assert_eq!(report.shreds_after_rollback, 3);
    let log = captured.log();
    assert_eq!(log.matches("arrived after its seal").count(), 1, "{log}");
}

/// The block was completed from its receipts, not rolled back: its late shreds are late and no more.
#[tokio::test(start_paused = true)]
async fn late_shreds_of_a_completed_block_are_not_of_a_rolled_back_block() {
    let (captured, _guard) = capture();
    let report = follow_with_late_shreds(false).await;
    assert_eq!(
        (report.stats.rollbacks, report.stats.completed_blocks),
        (0, 1)
    );
    assert_eq!((report.late_shreds, report.shreds_after_rollback), (3, 0));
    assert!(report.digests_equal);
    let log = captured.log();
    assert!(!log.contains("arrived after its seal"), "{log}");
    assert!(!log.contains("rollback"), "{log}");
}

#[tokio::test(start_paused = true)]
async fn report_carries_the_fetch_counters() {
    let report = follow(shreds(&blocks()), POLL, Duration::from_secs(1)).await;
    assert_eq!(
        (
            report.fetch_timeouts,
            report.fetch_errors,
            report.stalled_seconds_max
        ),
        (0, 0, 0)
    );
}

// Where the time of the live path went.

/// Block `START` without transactions, from its receipts alone; then three blocks, each as two shreds with
/// one transaction and one shred without any, each sealed from shreds before the next one's shreds arrive.
/// So catch-up ends at the seal of the first of the three. `on_tx` runs at every pending transaction.
async fn follow_live(mut on_tx: impl FnMut()) -> FollowReport {
    follow_live_items(|item| {
        if matches!(item, Ordered::Tx { .. }) {
            on_tx();
        }
    })
    .await
}

/// [`follow_live`], with `on` run at every item.
async fn follow_live_items(mut on: impl FnMut(&Ordered)) -> FollowReport {
    let mut blocks = blocks();
    for block in &mut blocks {
        block.number += 1;
    }
    blocks.insert(
        0,
        Block {
            parent_hash: None,
            number: START,
            hash: B256::repeat_byte(0xaf),
            timestamp: 999,
            txs: Vec::new(),
        },
    );
    let open = Arc::new(AtomicU64::new(0));
    let source = GatedSource {
        blocks: blocks.clone(),
        open: Arc::clone(&open),
    };
    let (tx, rx) = mpsc::channel(64);
    let script = tokio::spawn(async move {
        for block in &blocks {
            let mut shreds = shreds(std::slice::from_ref(block));
            if let Some(mut empty) = shreds.last().cloned() {
                empty.shred_idx += 1;
                empty.transactions.clear();
                shreds.push(empty);
            }
            for shred in shreds {
                tx.send(item(shred)).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            open.store(block.number, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Keep the channel open past the end of the run.
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    let on_item = async |item: &Ordered, _: Option<Instant>, _: bool| {
        on(item);
        ControlFlow::Continue(())
    };
    let stop = tokio::time::sleep(Duration::from_secs(1));
    let report = drive(
        START,
        rx,
        source,
        POLL,
        &tokio::runtime::Handle::current(),
        stop,
        pending(),
        String::new,
        on_item,
    )
    .await
    .unwrap();
    script.abort();
    assert_eq!(
        (
            report.stats.seals_from_receipts,
            report.stats.seals_from_shreds
        ),
        (1, 3)
    );
    report
}

#[tokio::test(start_paused = true)]
async fn stages_are_sampled_once_per_item_after_catch_up() {
    let report = follow_live(|| ()).await;
    let l = &report.latency;
    assert_eq!(l.shred_to_applied.count, 4); // the four sampled shreds that released a transaction
    assert_eq!(l.shred_queue.count, 6); // every shred taken after catch-up
    assert_eq!(l.shred_queue_first.count, 2); // one index-0 shred per sampled block
    assert_eq!(l.shreds_untimed, 2); // the two empty shreds
    assert_eq!(l.on_tx.count, 6); // every pending transaction, the first live block's included
    assert_eq!(l.on_seal.count, 4); // every sealed block, catch-up included
    assert_eq!(l.on_rollback.count, report.stats.rollbacks);
    assert_eq!(l.slowest.len(), 4);
    assert!(l.slowest.windows(2).all(|w| w[0].total_us >= w[1].total_us));
}

/// The block's second shred never arrives: pending is completed from the receipts, and the run stops
/// before any block seals from shreds.
#[tokio::test(start_paused = true)]
async fn shreds_taken_during_catch_up_are_not_sampled() {
    let mut blocks = blocks();
    blocks.truncate(1);
    let (tx, rx) = mpsc::channel(64);
    tx.send(item(shreds(&blocks)[0].clone())).await.unwrap();
    drop(tx);
    let source = VecSource {
        blocks,
        latency: POLL,
    };
    let stop = tokio::time::sleep(Duration::from_secs(1));
    let report = run(START, rx, source, POLL, stop).await.unwrap();
    assert_eq!(
        (report.stats.rollbacks, report.stats.completed_blocks),
        (0, 1)
    );
    assert_eq!(report.latency.on_tx.count, 2);
    assert_eq!(report.latency.shred_to_applied, Summary::default());
    assert_eq!(report.latency.shred_queue, Summary::default());
    assert_eq!(report.latency.shreds_untimed, 0);
}

#[tokio::test(start_paused = true)]
async fn a_slow_consumer_shows_in_the_shred_time() {
    let report = follow_live(|| std::thread::sleep(Duration::from_millis(5))).await;
    let l = &report.latency;
    assert!(l.on_tx.p50_us >= 5_000);
    assert!(l.shred_to_applied.p50_us >= 5_000);
    assert!(l.slowest[0].total_us >= l.slowest[0].queue_us);
}

// The queue stage split, and the sealed fetch's share of the loop.

#[tokio::test(start_paused = true)]
async fn parse_and_handover_are_sampled_after_catch_up() {
    let report = follow_live(|| ()).await;
    let l = &report.latency;
    assert_eq!(l.shred_parse.count, 6); // every shred taken after catch-up
    assert_eq!(l.shred_handover.count, 4); // those with an index other than 0
}

/// Answers like a [`VecSource`], after keeping its thread for 5 ms: a decode that does not yield.
struct BusySource(VecSource);

impl BlockSource for BusySource {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        let block = self.0.block(number).await?;
        std::thread::sleep(Duration::from_millis(5));
        Ok(block)
    }
}

/// The fetch runs on its own task, so a source that keeps its thread does not keep the loop: the loop's
/// polls are of the task's handle.
#[tokio::test(start_paused = true)]
async fn a_slow_sealed_source_does_not_keep_the_loop() {
    let (tx, rx) = mpsc::channel(64);
    drop(tx);
    let source = BusySource(VecSource {
        blocks: blocks(),
        latency: POLL,
    });
    let stop = tokio::time::sleep(Duration::from_secs(1));
    let report = run(START, rx, source, POLL, stop).await.unwrap();
    assert_eq!(report.blocks, 3);
    assert!(report.latency.fetch_poll.count >= 3);
    assert!(report.latency.fetch_poll.max_us < 5_000);
}

/// Never answers, and says when it is dropped.
struct Never(Arc<AtomicBool>);

impl Drop for Never {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl BlockSource for Never {
    async fn block(&mut self, _: u64) -> Result<Block, SourceError> {
        pending().await
    }
}

/// Pending holds a block that never seals; a stop and then a second signal end the run. The fetch task
/// must not outlive it.
#[tokio::test(start_paused = true)]
async fn the_fetch_task_ends_with_the_run() {
    let dropped = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel(64);
    tx.send(item(shreds(&blocks())[0].clone())).await.unwrap();
    let on_item = async |_: &Ordered, _: Option<Instant>, _: bool| ControlFlow::Continue(());
    let stop = tokio::time::sleep(Duration::from_secs(1));
    let hurry = tokio::time::sleep(Duration::from_secs(2));
    let source = Never(Arc::clone(&dropped));
    let report = drive(
        START,
        rx,
        source,
        POLL,
        &tokio::runtime::Handle::current(),
        stop,
        hurry,
        String::new,
        on_item,
    )
    .await
    .unwrap();
    assert_eq!(report.unsealed, Some((START, START)));
    // The aborted task is dropped the next time the runtime turns to it.
    tokio::task::yield_now().await;
    assert!(dropped.load(Ordering::Relaxed));
}

struct Panics;

impl BlockSource for Panics {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        panic!("the sealed source broke at block {number}")
    }
}

#[tokio::test(start_paused = true)]
async fn a_panic_in_the_sealed_source_is_an_error_not_a_hang() {
    let (_tx, rx) = mpsc::channel(64);
    let on_item = async |_: &Ordered, _: Option<Instant>, _: bool| ControlFlow::Continue(());
    let fetch_on = tokio::runtime::Handle::current();
    let run = drive(
        START,
        rx,
        Panics,
        POLL,
        &fetch_on,
        pending(),
        pending(),
        String::new,
        on_item,
    );
    let result = tokio::time::timeout(Duration::from_secs(60), run).await;
    assert!(result.unwrap().is_err());
}

// The slowest consumer calls, and the shreds that follow their block's receipts.

#[tokio::test(start_paused = true)]
async fn the_slowest_calls_are_named() {
    // The first transaction of the second live block, and that block's seal.
    let slow_tx = B256::repeat_byte(3);
    let report = follow_live_items(|item| {
        let slow = match item {
            Ordered::Tx { tx, .. } => tx.tx_hash == slow_tx,
            Ordered::Seal { block, .. } => block.number == START + 2,
            Ordered::Rollback { .. } => false,
        };
        if slow {
            std::thread::sleep(Duration::from_millis(5));
        }
    })
    .await;
    let l = &report.latency;
    let first = &l.slowest_tx[0];
    assert_eq!(
        (first.block, first.tx_index, first.tx_hash, first.items),
        (START + 2, Some(0), Some(slow_tx), 1)
    );
    assert!(first.micros >= 5_000 && first.at_unix_ms > 1_700_000_000_000);
    let seal = &l.slowest_seal[0];
    assert_eq!(
        (seal.block, seal.tx_index, seal.tx_hash, seal.items),
        (START + 2, None, None, 2)
    );
    assert!(seal.micros >= 5_000);
    // Six pending transactions and four seals in the script.
    assert_eq!((l.slowest_tx.len(), l.slowest_seal.len()), (6, 4));
    assert!(l.slowest_tx.windows(2).all(|w| w[0].micros >= w[1].micros));
    assert!(
        l.slowest_seal
            .windows(2)
            .all(|w| w[0].micros >= w[1].micros)
    );
}

#[tokio::test(start_paused = true)]
async fn only_the_slowest_calls_are_kept() {
    let blocks: Vec<Block> = (START..START + 20)
        .map(|number| Block {
            parent_hash: None,
            number,
            hash: B256::ZERO,
            timestamp: number,
            txs: vec![tx(0, 1), tx(1, 2)],
        })
        .collect();
    let (_tx, rx) = mpsc::channel(64);
    let source = VecSource {
        blocks,
        latency: POLL,
    };
    let on_item = async |_: &Ordered, _: Option<Instant>, _: bool| ControlFlow::Continue(());
    let stop = tokio::time::sleep(Duration::from_secs(1));
    let report = drive(
        START,
        rx,
        source,
        POLL,
        &tokio::runtime::Handle::current(),
        stop,
        pending(),
        String::new,
        on_item,
    )
    .await
    .unwrap();
    let l = &report.latency;
    assert_eq!((l.on_tx.count, l.on_seal.count), (40, 20));
    assert_eq!((l.slowest_tx.len(), l.slowest_seal.len()), (16, 8));
    assert_eq!(l.slowest_tx[0].micros, l.on_tx.max_us);
    assert_eq!(l.slowest_seal[0].micros, l.on_seal.max_us);
}

/// Block 100 seals from its shreds, which ends catch-up. Block 101 seals from its receipts with its second
/// shred missing; that shred arrives next. A repeated shred of block 100 is late too, and is not timed:
/// its block did not come from receipts.
#[tokio::test(start_paused = true)]
async fn shreds_after_a_block_sealed_from_receipts_are_timed() {
    let shreds = shreds(&blocks());
    let open = Arc::new(AtomicU64::new(0));
    let source = GatedSource {
        blocks: blocks(),
        open: Arc::clone(&open),
    };
    let (tx, rx) = mpsc::channel(64);
    let script = tokio::spawn(async move {
        let step = Duration::from_millis(100);
        for shred in &shreds[..2] {
            tx.send(item(shred.clone())).await.unwrap();
        }
        tokio::time::sleep(step).await;
        open.store(START, Ordering::Relaxed);
        tokio::time::sleep(step).await;
        tx.send(item(shreds[2].clone())).await.unwrap();
        tokio::time::sleep(step).await;
        open.store(START + 1, Ordering::Relaxed);
        tokio::time::sleep(step).await;
        tx.send(item(shreds[1].clone())).await.unwrap();
        tx.send(item(shreds[3].clone())).await.unwrap();
        // Keep the channel open past the end of the run.
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    let on_item = async |_: &Ordered, _: Option<Instant>, _: bool| ControlFlow::Continue(());
    let stop = tokio::time::sleep(Duration::from_secs(1));
    let report = drive(
        START,
        rx,
        source,
        POLL,
        &tokio::runtime::Handle::current(),
        stop,
        pending(),
        String::new,
        on_item,
    )
    .await
    .unwrap();
    script.abort();
    assert_eq!(
        (
            report.stats.seals_from_shreds,
            report.stats.completed_blocks
        ),
        (1, 1)
    );
    assert_eq!(report.late_shreds, 2);
    assert_eq!(report.latency.tail_shred_late.count, 1);
}

/// A shred channel that is never empty and a sealed block that is ready: the seal is taken within a bounded
/// number of shreds, not after the stream pauses (a biased select took the shreds first for as long as one
/// was ready).
#[tokio::test(start_paused = true)]
async fn a_stream_that_is_never_idle_does_not_starve_the_sealed_fetch() {
    const QUEUED: usize = 3_000;
    let sealed = Block {
        parent_hash: None,
        number: START,
        hash: B256::repeat_byte(1),
        timestamp: 999,
        txs: Vec::new(),
    };
    let later = Block {
        parent_hash: None,
        number: START + 1,
        hash: B256::repeat_byte(2),
        timestamp: 1_000,
        txs: (0..QUEUED as u32)
            .map(|i| tx(i, (i % 200) as u8 + 1))
            .collect(),
    };
    let (shred_tx, rx) = mpsc::channel(QUEUED);
    for shred in shreds(std::slice::from_ref(&later)) {
        shred_tx.send(item(shred)).await.unwrap();
    }
    // The shreds the loop had taken when block START was sealed: the free places of the channel.
    let taken = Arc::new(AtomicU64::new(u64::MAX));
    let (counter, sender) = (Arc::clone(&taken), shred_tx.clone());
    let on_item = async |item: &Ordered, _: Option<Instant>, _: bool| {
        if matches!(item, Ordered::Seal { .. }) {
            let _ = counter.compare_exchange(
                u64::MAX,
                sender.capacity() as u64,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        ControlFlow::Continue(())
    };
    drive(
        START,
        rx,
        // No latency: the clock is paused and does not move while the loop is busy.
        VecSource {
            blocks: vec![sealed],
            latency: Duration::ZERO,
        },
        POLL,
        &tokio::runtime::Handle::current(),
        tokio::time::sleep(Duration::from_secs(1)),
        tokio::time::sleep(Duration::from_secs(2)),
        String::new,
        on_item,
    )
    .await
    .unwrap();
    let taken = taken.load(Ordering::Relaxed);
    // The fetch is a task on this one-thread runtime: it runs when the loop yields, which tokio forces every
    // 128 operations, and the turn the fetch is given comes every 64 shreds. Without the turn, all of them.
    assert!(taken <= 256, "{taken} shreds were taken before the seal");
}
