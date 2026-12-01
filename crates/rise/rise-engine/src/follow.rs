//! Follows the chain live: shreds feed a pending state as they arrive, and every block is checked against
//! its sealed receipts.
//!
//! The state here is a [`Digest`], a running hash of what was applied. It proves the ordering mechanism in
//! two steps. At every seal, [`SealCheck`] compares what pending held at the end of that block
//! with the sealed digest. At the end, once everything pending holds has sealed, the two digests must be
//! equal. The second alone would prove little: a rollback copies sealed over pending and so hides any
//! difference before it. Neither step proves anything about blocks applied from their receipts, so a follow in
//! which no block sealed from shreds, fewer than half of the blocks from the first one on did, or the stream
//! was lost, is not [`FollowReport::ok`].

use std::{collections::BTreeMap, future::Future, ops::ControlFlow, time::Duration};

use alloy::primitives::{B256, Keccak256};
use rise_order::{Apply, Follower, Ordered};
use rise_source::{BlockSource, TxLogs, shred::StreamItem};
use tokio::sync::mpsc;
use tracing::info;

use crate::drive::{DRAIN_TIMEOUT, FollowReport, drive};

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

/// Drives a [`Follower`] and checks every seal: pending, at the end of the sealed block, must have been
/// exactly the sealed state. That holds for a block applied from its receipts too, and it is the only check
/// of a completed block, whose pending transactions came partly from shreds and partly from receipts.
#[derive(Debug, Default)]
pub struct SealCheck {
    /// The pending digest after the last transaction emitted for each unsealed block.
    pending_at: BTreeMap<u64, Digest>,
    /// Seals where pending had not held the sealed state.
    pub mismatches: u64,
}

impl SealCheck {
    /// Applies `item` to `follower` and checks it.
    pub fn on(&mut self, item: &Ordered, follower: &mut Follower<Digest>) {
        match item {
            Ordered::Tx { block, .. } => {
                follower.on(item);
                self.pending_at.insert(*block, follower.pending().clone());
            }
            Ordered::Rollback { block, .. } => {
                follower.on(item);
                self.pending_at.split_off(block);
            }
            Ordered::Seal { block, .. } => {
                // A block pending emitted nothing for left pending where the block before did, which is
                // where sealed stands now.
                let held = self
                    .pending_at
                    .remove(&block.number)
                    .unwrap_or_else(|| follower.sealed().clone());
                follower.on(item);
                self.mismatches += u64::from(held != *follower.sealed());
            }
        }
    }
}

/// Follows the chain with a [`Digest`] as the state and checks the ordering: see the module documentation
/// and [`drive`].
pub async fn run<B: BlockSource + Send + 'static>(
    start: u64,
    shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    stop: impl Future<Output = ()>,
) -> eyre::Result<FollowReport> {
    let mut follower = Follower::new(Digest::default());
    let mut check = SealCheck::default();
    let on_item = async |item: &Ordered, _: Option<std::time::Instant>, _: bool| {
        check.on(item, &mut follower);
        ControlFlow::Continue(())
    };
    let hurry = std::future::pending();
    let fetch_on = tokio::runtime::Handle::current();
    let mut report = drive(
        start,
        shreds,
        sealed,
        poll,
        &fetch_on,
        stop,
        hurry,
        String::new,
        on_item,
    )
    .await?;
    // Pending and sealed could not be compared.
    if let Some((first, _)) = report.unsealed {
        eyre::bail!(
            "block {first} did not seal within {DRAIN_TIMEOUT:?} of the stop; pending still holds it"
        );
    }
    report.seal_digest_mismatches = check.mismatches;
    report.digests_equal = follower.pending() == follower.sealed();
    info!(
        pending = ?follower.pending(),
        sealed = ?follower.sealed(),
        "digests at the end"
    );
    Ok(report)
}
