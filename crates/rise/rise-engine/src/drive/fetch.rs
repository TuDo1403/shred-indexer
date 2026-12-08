use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use rise_source::{Block, BlockSource, SourceError};
use tokio::task::{JoinError, JoinHandle};
use tracing::{info, warn};

use crate::latency::Histogram;

/// How long one request for a sealed block may take. An endpoint that accepts a request and never
/// answers would otherwise hold the sealed side forever, silently.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// The first wait after a failed fetch; doubled per failure up to [`BACKOFF_MAX`].
const BACKOFF_MIN: Duration = Duration::from_millis(200);

const BACKOFF_MAX: Duration = Duration::from_secs(5);

/// The least time between two warnings of the same kind about one block.
const WARN_EVERY: Duration = Duration::from_secs(30);

/// Counters of the sealed fetch, shared between the follow loop and the fetch in flight.
#[derive(Debug, Default)]
pub struct FetchStats {
    /// Requests given up after [`FETCH_TIMEOUT`].
    pub timeouts: AtomicU64,
    /// Failed requests, timeouts included. "Not available yet" is not a failure.
    pub errors: AtomicU64,
    /// The longest one block took from the first request for it to its arrival, whole seconds.
    pub stalled_seconds_max: AtomicU64,
    /// The newest block seen in shreds: how far the chain is known to be.
    pub tip: AtomicU64,
}

/// `source.block(number)`, given up after [`FETCH_TIMEOUT`].
pub(crate) async fn block_in_time<B: BlockSource>(
    source: &mut B,
    number: u64,
) -> Result<Block, SourceError> {
    tokio::time::timeout(FETCH_TIMEOUT, source.block(number))
        .await
        .unwrap_or(Err(SourceError::Timeout {
            block: number,
            seconds: FETCH_TIMEOUT.as_secs(),
        }))
}

/// A future that times each of its polls: how long it kept the task that polls it.
pub(super) struct Timed<F> {
    pub(super) inner: Pin<Box<F>>,
    pub(super) polls: Histogram,
    pub(super) total: Duration,
}

impl<F: Future> Future for Timed<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let began = Instant::now();
        let polled = self.inner.as_mut().poll(cx);
        let took = began.elapsed();
        self.polls.record(took);
        self.total += took;
        polled
    }
}

/// A spawned task as a future, aborted when dropped: it does not outlive whoever awaits it.
pub(super) struct Task<T>(pub(super) JoinHandle<T>);

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T> Future for Task<T> {
    type Output = Result<T, JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

/// Fetches sealed block `number`, for as long as it takes.
///
/// While the node does not have the block yet it is asked again every `poll`. A request that fails or
/// is not answered in time is retried after a backoff, so a broken endpoint is not hammered. Both say so
/// in the log, at most once per `WARN_EVERY`: a sealed side that does not advance must be visible.
///
/// Owns the source and hands it back, so the caller can keep one fetch in flight across its loop turns.
pub async fn fetch<B: BlockSource>(
    mut source: B,
    number: u64,
    poll: Duration,
    stats: Arc<FetchStats>,
) -> (B, Block) {
    let asked = tokio::time::Instant::now();
    let mut backoff = BACKOFF_MIN;
    // Failures since the last warning about them, and when that was.
    let (mut failures, mut warned) = (0u64, None::<tokio::time::Instant>);
    let mut stall_warned = asked;
    loop {
        source.chain_tip(stats.tip.load(Ordering::Relaxed));
        let wait = match block_in_time(&mut source, number).await {
            Ok(block) => {
                // A stall that was reported must be seen to end.
                if warned.is_some() || stall_warned != asked {
                    let seconds = asked.elapsed().as_secs();
                    info!(block = number, seconds, "sealed side advances again");
                }
                return (source, block);
            }
            Err(SourceError::NotYetAvailable(_)) => {
                backoff = BACKOFF_MIN;
                poll
            }
            Err(error) => {
                if matches!(error, SourceError::Timeout { .. }) {
                    stats.timeouts.fetch_add(1, Ordering::Relaxed);
                }
                stats.errors.fetch_add(1, Ordering::Relaxed);
                failures += 1;
                if warned.is_none_or(|at| at.elapsed() >= WARN_EVERY) {
                    warn!(block = number, %error, failures, retry_in = ?backoff, "sealed block fetch failed");
                    (failures, warned) = (0, Some(tokio::time::Instant::now()));
                }
                let wait = backoff;
                backoff = (backoff * 2).min(BACKOFF_MAX);
                wait
            }
        };
        tokio::time::sleep(wait).await;
        let stalled = asked.elapsed().as_secs();
        stats
            .stalled_seconds_max
            .fetch_max(stalled, Ordering::Relaxed);
        if stall_warned.elapsed() >= WARN_EVERY {
            warn!(seconds = stalled, "sealed side stalled at block {number}");
            stall_warned = tokio::time::Instant::now();
        }
    }
}
