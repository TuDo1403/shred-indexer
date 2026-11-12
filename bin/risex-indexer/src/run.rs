//! Runs the reducer live: a snapshot is loaded into a [`Follower`], the blocks since the snapshot are
//! caught up from their receipts, and from the live tip on shreds feed the pending state.
//!
//! On a reducer error the run records it and continues. That is the policy of a verification run, which
//! has to see everything that goes wrong; production stops and re-seeds.

use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    path::PathBuf,
    time::{Duration, Instant},
};

use alloy::primitives::B256;
use eyre::WrapErr;
use risex_order::{Apply, Follower, Ordered, Stats};
use risex_source::{Block, BlockSource, SourceError, TxLogs, shred::StreamItem};
use risex_state::state::State;
use serde::{Deserialize, Serialize};
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::{info, warn};

use crate::follow::drive;

/// One reducer error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorRow {
    /// Block of the transaction.
    pub block: u64,
    /// The transaction.
    pub tx: B256,
    /// The error.
    pub error: String,
}

/// One position the reducer reported as not exact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InexactRow {
    /// Block of the transaction.
    pub block: u64,
    /// The transaction.
    pub tx: B256,
    /// Market of the position.
    pub market: u16,
    /// Owner of the position.
    pub user: u32,
    /// The `Inexact` variant, by name.
    pub reason: String,
}

/// The reducer state as a followed state. Errors and inexact reports accumulate with their block and
/// transaction, and are copied with the state: a rollback also takes back what pending reported.
#[derive(Debug, Clone)]
pub struct Reducer {
    /// The reducer state.
    pub state: State,
    /// Reducer errors so far: the length of `error_rows`.
    pub errors: u64,
    /// The last block a transaction with logs was applied in. 0 before the first.
    pub last_block: u64,
    /// The errors.
    pub error_rows: Vec<ErrorRow>,
    /// The positions reported as not exact.
    pub inexact: Vec<InexactRow>,
}

impl Reducer {
    /// A reducer that continues from `state`.
    pub const fn new(state: State) -> Self {
        Self {
            state,
            errors: 0,
            last_block: 0,
            error_rows: Vec::new(),
            inexact: Vec::new(),
        }
    }
}

impl Apply for Reducer {
    fn apply(&mut self, block: u64, timestamp: u64, tx: &TxLogs) {
        // A transaction without logs changes nothing, and the sealed side may see one that pending never
        // did: shreds need not carry it.
        if tx.logs.is_empty() {
            return;
        }
        if block != self.last_block {
            self.state.begin_block(timestamp);
            self.last_block = block;
        }
        for error in self.state.apply_tx(&tx.logs) {
            self.errors += 1;
            self.error_rows.push(ErrorRow {
                block,
                tx: tx.tx_hash,
                error: error.to_string(),
            });
        }
        for (market, user, why) in self.state.take_inexact() {
            self.inexact.push(InexactRow {
                block,
                tx: tx.tx_hash,
                market,
                user,
                reason: format!("{why:?}"),
            });
        }
    }
}

/// A block source that fetches up to `depth` consecutive blocks at once while its caller is behind the
/// chain, and hands them out in order.
///
/// A run starts from a snapshot that is thousands of blocks old, and one block takes most of a second to
/// fetch: one at a time, catch-up would barely outrun the chain. The first block the inner source does
/// not have yet means the caller reached the tip; from then on blocks are fetched one at a time, so that
/// polling for the next block costs one request.
#[derive(Debug)]
pub struct Ahead<B> {
    source: B,
    depth: usize,
    /// Fetches in flight, for consecutive blocks.
    inflight: VecDeque<(u64, JoinHandle<Result<Block, SourceError>>)>,
}

impl<B> Ahead<B> {
    /// Fetches up to `depth` blocks of `source` at once.
    pub const fn new(source: B, depth: usize) -> Self {
        Self {
            source,
            depth,
            inflight: VecDeque::new(),
        }
    }

    fn cancel(&mut self) {
        for (_, task) in self.inflight.drain(..) {
            task.abort();
        }
    }
}

impl<B: BlockSource + Clone + Send + 'static> BlockSource for Ahead<B> {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        // Only a caller that asks for consecutive blocks is served from the fetches in flight.
        if self.inflight.front().is_some_and(|(n, _)| *n != number) {
            self.cancel();
        }
        let mut next = self.inflight.back().map_or(number, |(n, _)| n + 1);
        while self.inflight.len() < self.depth.max(1) {
            let mut source = self.source.clone();
            let task = tokio::spawn(async move { source.block(next).await });
            self.inflight.push_back((next, task));
            next += 1;
        }
        let Some((_, task)) = self.inflight.pop_front() else {
            unreachable!("at least one fetch was started")
        };
        let result = task
            .await
            .unwrap_or_else(|e| Err(SourceError::Transport(e.to_string())));
        if let Err(error) = &result {
            // The later blocks would be handed out after a block that was not: fetch them again.
            self.cancel();
            if matches!(error, SourceError::NotYetAvailable(_)) {
                self.depth = 1;
            }
        }
        result
    }
}

/// Where a run reads and writes.
#[derive(Debug, Clone)]
pub struct RunPaths {
    /// The snapshot to start from.
    pub snapshot: PathBuf,
    /// Where the sealed state is written as a snapshot at the end.
    pub out_snapshot: PathBuf,
    /// Directory for `errors.jsonl` and `inexact.jsonl` of the sealed side.
    pub out: PathBuf,
}

/// What a run saw.
#[derive(Debug, Default, Serialize)]
pub struct RunReport {
    /// The first block applied: the snapshot's block + 1.
    pub start_block: u64,
    /// The block the written snapshot is as of: the last sealed block applied.
    pub end_block: u64,
    /// Sealed blocks applied.
    pub blocks: u64,
    /// Blocks applied from receipts before the first block sealed from shreds. `None` if none ever was.
    pub catch_up_blocks: Option<u64>,
    /// How long that took.
    pub catch_up_seconds: Option<u64>,
    /// The orderer's counters.
    #[serde(flatten)]
    pub stats: Stats,
    /// Discontinuities the shred stream reported.
    pub stream_gaps: u64,
    /// Shreds that arrived after their block had sealed.
    pub late_shreds: u64,
    /// Reducer errors of the sealed side.
    pub reducer_errors: u64,
    /// Positions the sealed side reported as not exact, by reason.
    pub inexact: BTreeMap<String, u64>,
    /// Whether the pending state equalled the sealed state at the end, when everything pending held had
    /// sealed.
    pub states_equal: bool,
}

impl RunReport {
    /// Whether the run proved what it is for: no reducer error, pending equal to sealed at the end, and
    /// catch-up finished, so that blocks were sealed from shreds. A run stopped while still catching up
    /// applied receipts only.
    pub const fn ok(&self) -> bool {
        self.reducer_errors == 0 && self.states_equal && self.catch_up_blocks.is_some()
    }
}

fn write_jsonl<T: Serialize>(path: &std::path::Path, rows: &[T]) -> eyre::Result<()> {
    let mut text = String::new();
    for row in rows {
        text.push_str(&serde_json::to_string(row)?);
        text.push('\n');
    }
    std::fs::write(path, text).wrap_err_with(|| format!("writing {}", path.display()))
}

/// Follows the chain from the snapshot at `paths.snapshot` until `stop` resolves and the blocks pending
/// holds have sealed (see [`drive`]), then writes the sealed state as a snapshot at its last block, with
/// that block's hash and timestamp, and the sealed side's errors and inexact reports.
pub async fn run<B: BlockSource>(
    paths: &RunPaths,
    shreds: mpsc::Receiver<StreamItem>,
    sealed: B,
    poll: Duration,
    stop: impl Future<Output = ()>,
) -> eyre::Result<RunReport> {
    let (header, state) = risex_store::read(&paths.snapshot)
        .wrap_err_with(|| format!("reading {}", paths.snapshot.display()))?;
    let start = header.block + 1;
    info!(
        snapshot_block = header.block,
        start, "running from the snapshot"
    );
    let mut follower = Follower::new(Reducer::new(state));
    let mut end = (header.block, header.block_hash, header.timestamp);
    let started = Instant::now();
    let mut report = RunReport {
        start_block: start,
        ..RunReport::default()
    };
    let on_item = |item: &Ordered| {
        let reported = follower.sealed().error_rows.len();
        follower.on(item);
        let Ordered::Seal { block, from_shreds } = item else {
            return;
        };
        end = (block.number, block.hash, block.timestamp);
        // Only the sealed side's errors are the run's: pending applies the same transactions first, and
        // may apply ones a rollback takes back.
        for row in &follower.sealed().error_rows[reported..] {
            warn!(block = row.block, tx = %row.tx, error = %row.error, "reducer error");
        }
        if *from_shreds && report.catch_up_blocks.is_none() {
            let blocks = block.number - start;
            let seconds = started.elapsed().as_secs();
            info!(
                blocks,
                seconds,
                tip = block.number,
                "caught up: shreds seal blocks from here"
            );
            report.catch_up_blocks = Some(blocks);
            report.catch_up_seconds = Some(seconds);
        }
    };
    let followed = drive(start, shreds, sealed, poll, stop, on_item).await?;

    let sealed = follower.sealed();
    report.end_block = end.0;
    report.blocks = followed.blocks;
    report.stats = followed.stats;
    report.stream_gaps = followed.stream_gaps;
    report.late_shreds = followed.late_shreds;
    report.reducer_errors = sealed.errors;
    for row in &sealed.inexact {
        *report.inexact.entry(row.reason.clone()).or_default() += 1;
    }
    report.states_equal = follower.pending().state == sealed.state;

    std::fs::create_dir_all(&paths.out)
        .wrap_err_with(|| format!("creating {}", paths.out.display()))?;
    write_jsonl(&paths.out.join("errors.jsonl"), &sealed.error_rows)?;
    write_jsonl(&paths.out.join("inexact.jsonl"), &sealed.inexact)?;
    risex_store::write(
        &paths.out_snapshot,
        header.chain_id,
        end.0,
        end.1,
        end.2,
        &sealed.state,
    )?;
    Ok(report)
}
