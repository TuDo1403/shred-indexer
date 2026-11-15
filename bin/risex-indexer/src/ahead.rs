//! A block source that reads ahead: fetches the next blocks while the caller applies the current one.

use std::collections::VecDeque;

use risex_source::{Block, BlockSource, SourceError};
use tokio::task::JoinHandle;

use crate::drive::block_in_time;

/// A block source that fetches up to `depth` consecutive blocks at once while its caller is behind the
/// chain, and hands them out in order.
///
/// A run starts from a snapshot that is thousands of blocks old, and one block takes most of a second to
/// fetch: one at a time, catch-up would barely outrun the chain. A block the inner source does not have
/// yet means the caller reached the tip; from then on blocks are fetched one at a time, so that polling
/// for the next block costs one request. When the chain is seen to be [`BEHIND`] blocks ahead again (the
/// endpoint stalled, say) the full depth returns: one at a time would never close the distance.
#[derive(Debug)]
pub struct Ahead<B> {
    source: B,
    /// Fetches at once while behind.
    full_depth: usize,
    /// Fetches at once now: `full_depth`, or 1 at the tip.
    depth: usize,
    /// The newest block the caller has seen the chain produce. 0 until it says.
    tip: u64,
    /// Fetches in flight, for consecutive blocks.
    inflight: VecDeque<(u64, JoinHandle<Result<Block, SourceError>>)>,
}

impl<B> Ahead<B> {
    /// Fetches up to `depth` blocks of `source` at once.
    pub const fn new(source: B, depth: usize) -> Self {
        Self {
            source,
            full_depth: depth,
            depth,
            tip: 0,
            inflight: VecDeque::new(),
        }
    }

    fn cancel(&mut self) {
        for (_, task) in self.inflight.drain(..) {
            task.abort();
        }
    }
}

/// How far the chain must be ahead of the block asked for before [`Ahead`] counts as behind.
const BEHIND: u64 = 8;

impl<B: BlockSource + Clone + Send + 'static> BlockSource for Ahead<B> {
    fn chain_tip(&mut self, newest: u64) {
        self.tip = newest;
    }

    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        // Only a caller that asks for consecutive blocks is served from the fetches in flight.
        if self.inflight.front().is_some_and(|(n, _)| *n != number) {
            self.cancel();
        }
        let mut next = self.inflight.back().map_or(number, |(n, _)| n + 1);
        while self.inflight.len() < self.depth.max(1) {
            let mut source = self.source.clone();
            // Bounded here too: a fetch whose handle is dropped must not wait for ever.
            let task = tokio::spawn(async move { block_in_time(&mut source, next).await });
            self.inflight.push_back((next, task));
            next += 1;
        }
        let Some((_, task)) = self.inflight.pop_front() else {
            unreachable!("at least one fetch was started")
        };
        let result = task
            .await
            .unwrap_or_else(|e| Err(SourceError::Transport(e.to_string())));
        match &result {
            // The source has blocks and the chain is far ahead: read ahead again.
            Ok(_) if self.tip >= number + BEHIND => self.depth = self.full_depth,
            Ok(_) => {}
            Err(error) => {
                // The later blocks would be handed out after a block that was not: fetch them again.
                self.cancel();
                // Also when the chain is known to be ahead: a source that lags it and says so is asked
                // for one block per poll, not for sixteen it cannot have.
                if matches!(error, SourceError::NotYetAvailable(_)) {
                    self.depth = 1;
                }
            }
        }
        result
    }
}
