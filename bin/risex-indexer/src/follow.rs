//! Follows the chain live: shreds feed a pending state as they arrive, and every block is checked against
//! its sealed receipts.
//!
//! The state here is a [`Digest`], a running hash of what was applied. It proves the ordering mechanism:
//! if the pending digest equals the sealed digest once everything pending holds has sealed, pending was
//! applied the same transactions in the same order as the sealed chain, through every rollback.

use std::{
    collections::BTreeMap,
    future::Future,
    time::{Duration, Instant},
};

use alloy::primitives::{B256, Keccak256};
use risex_order::{Apply, Follower, Ordered, Orderer, Stats};
use risex_source::{Block, BlockSource, SourceError, TxLogs, shred::StreamItem};
use serde::Serialize;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// A running hash of the log-bearing transactions applied: keccak(prev ‖ block ‖ timestamp ‖ tx hash ‖ logs).
///
/// Transactions without logs are skipped because the seal check does not compare them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Digest {
    /// Log-bearing transactions applied.
    pub txs: u64,
    /// The hash after the last of them.
    pub hash: B256,
}

impl Apply for Digest {
    fn apply(&mut self, block: u64, timestamp: u64, tx: &TxLogs) {
        if tx.logs.is_empty() {
            return;
        }
        let mut hasher = Keccak256::new();
        hasher.update(self.hash);
        hasher.update(block.to_be_bytes());
        hasher.update(timestamp.to_be_bytes());
        hasher.update(tx.tx_hash);
        for log in &tx.logs {
            // Lengths are hashed so that no two different log lists share an encoding.
            hasher.update(log.address);
            hasher.update((log.data.topics().len() as u64).to_be_bytes());
            for topic in log.data.topics() {
                hasher.update(topic);
            }
            hasher.update((log.data.data.len() as u64).to_be_bytes());
            hasher.update(&log.data.data);
        }
        self.hash = hasher.finalize();
        self.txs += 1;
    }
}

/// What a follow run saw.
#[derive(Debug, Default, Serialize)]
pub struct FollowReport {
    /// Sealed blocks applied.
    pub blocks: u64,
    /// The orderer's counters.
    #[serde(flatten)]
    pub stats: Stats,
    /// Discontinuities the shred stream reported.
    pub stream_gaps: u64,
    /// Median, over blocks sealed from shreds, of how long pending held the whole block before its sealed
    /// receipts were fetched: from the receipt of its last shred to the end of the fetch.
    pub lead_ms_p50: u64,
    /// The 99th percentile of the same.
    pub lead_ms_p99: u64,
    /// Whether the pending digest equalled the sealed digest at the end.
    pub digests_equal: bool,
}

/// Fetches sealed block `number`, waiting `poll` between attempts for as long as it takes.
///
/// Owns the source and hands it back, so the caller can keep one fetch in flight across its loop turns.
async fn fetch<B: BlockSource>(mut source: B, number: u64, poll: Duration) -> (B, Block) {
    loop {
        match source.block(number).await {
            Ok(block) => return (source, block),
            Err(SourceError::NotYetAvailable(_)) => {}
            Err(error) => warn!(block = number, %error, "sealed block fetch failed, retrying"),
        }
        tokio::time::sleep(poll).await;
    }
}

/// The `p`-th percentile of `sorted`, 0 when it is empty.
fn percentile(sorted: &[u64], p: usize) -> u64 {
    sorted
        .get((sorted.len() * p / 100).min(sorted.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0)
}

/// Follows the chain from block `start`: `shreds` feed pending, `sealed` is polled every `poll` for the next
/// sealed block.
///
/// Runs until `stop` resolves, then keeps fetching sealed blocks until every block pending holds is sealed.
/// While it waits for those it still takes the shreds of the block pending is in, and no later one, so a
/// stop does not look like a block cut short.
pub async fn run<B: BlockSource>(
    start: u64,
    mut shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    stop: impl Future<Output = ()>,
) -> eyre::Result<FollowReport> {
    let mut orderer = Orderer::new(start);
    let mut follower = Follower::new(Digest::default());
    let mut out = Vec::new();
    let mut report = FollowReport::default();
    // When the latest shred of each unsealed block arrived.
    let mut last_shred: BTreeMap<u64, Instant> = BTreeMap::new();
    let mut leads_ms = Vec::new();
    // After the stop, the last block whose shreds are still taken.
    let mut last_block = u64::MAX;
    let mut shreds_open = true;

    let fetching = fetch(sealed, start, poll);
    tokio::pin!(fetching, stop);
    let period = Duration::from_secs(60);
    let mut status = tokio::time::interval_at(tokio::time::Instant::now() + period, period);

    loop {
        tokio::select! {
            biased;
            () = &mut stop, if last_block == u64::MAX => last_block = orderer.pending_tip(),
            item = shreds.recv(), if shreds_open => match item {
                Some(StreamItem::Shred { shred, recv }) => {
                    let block = shred.block_number;
                    if (orderer.next_sealed()..=last_block).contains(&block) {
                        last_shred.insert(block, recv);
                        orderer.on_shred(&shred, &mut out);
                    }
                }
                Some(StreamItem::Gap { after, next, reason }) => {
                    report.stream_gaps += 1;
                    orderer.on_gap();
                    warn!(?after, ?next, ?reason, "shred stream gap");
                }
                Some(StreamItem::Connected) => info!("shred stream connected"),
                Some(StreamItem::Disconnected) => warn!("shred stream disconnected"),
                None => shreds_open = false,
            },
            (source, block) = &mut fetching => {
                let fetched = Instant::now();
                let number = block.number;
                let before = orderer.stats().seals_from_shreds;
                orderer.on_sealed(block, &mut out)?;
                report.blocks += 1;
                let recv = last_shred.remove(&number);
                if let Some(recv) = recv.filter(|_| orderer.stats().seals_from_shreds > before) {
                    leads_ms.push(fetched.saturating_duration_since(recv).as_millis() as u64);
                }
                fetching.set(fetch(source, number + 1, poll));
            }
            _ = status.tick() => info!(
                blocks = report.blocks,
                pending_tip = orderer.pending_tip(),
                stats = ?orderer.stats(),
                stream_gaps = report.stream_gaps,
                "following"
            ),
        }
        for item in out.drain(..) {
            if let Ordered::Rollback { block, cause } = &item {
                warn!(
                    block,
                    ?cause,
                    "rollback: pending did not match the sealed block"
                );
            }
            follower.on(&item);
        }
        if last_block != u64::MAX && !orderer.pending_ahead() {
            break;
        }
    }

    leads_ms.sort_unstable();
    report.stats = *orderer.stats();
    report.lead_ms_p50 = percentile(&leads_ms, 50);
    report.lead_ms_p99 = percentile(&leads_ms, 99);
    report.digests_equal = follower.pending() == follower.sealed();
    info!(
        pending = ?follower.pending(),
        sealed = ?follower.sealed(),
        "digests at the end"
    );
    Ok(report)
}
