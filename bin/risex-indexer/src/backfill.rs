//! The backfill: fills the event log backwards from where it starts, from an archive node.
//!
//! The fetch pass lists what the log lacks, newest first, and for each piece fetches its blocks with the
//! routine the live catch-up uses, builds each block with [`LoggedBlock::from_block`] and writes the piece as
//! one sealed segment. It never opens `open.rxl`, which belongs to the live writer: a segment is written
//! whole (temporary file, sync, rename), so stopping or killing the process at any moment leaves no partial
//! segment and loses at most the piece in progress. A piece with any block that could not be fetched is not
//! written at all and stays listed as missing; the next pass tries it again.

use std::{
    future::Future,
    path::PathBuf,
    time::{Duration, Instant},
};

use eyre::{WrapErr, bail};
use futures_util::{StreamExt, stream};
use risex_log::{LoggedBlock, Reader, write_segment};
use risex_source::{Block, SourceError};
use serde::Serialize;
use tracing::{info, warn};

use crate::versions::{Version, Versions};

/// What the fetch pass is told.
#[derive(Debug, Clone)]
pub struct BackfillConfig {
    /// The log directory.
    pub log: PathBuf,
    /// The chain the segments are written for.
    pub chain_id: u64,
    /// Which contracts version, and tracked list, applies from which block.
    pub versions: Versions,
    /// The lowest block fetched. Default: the first entry of `versions`.
    pub floor: Option<u64>,
    /// The highest block fetched. Default: the last block the log holds; an empty log needs it.
    pub ceiling: Option<u64>,
    /// Blocks fetched at once within a piece.
    pub concurrency: usize,
    /// The most blocks in one segment.
    pub segment_blocks: u64,
    /// The zstd level of the segments.
    pub level: i32,
    /// One pass only. Otherwise the log is listed again, every `idle` after a pass that wrote nothing.
    pub once: bool,
    /// How long a standing backfill waits after a pass that wrote nothing.
    pub idle: Duration,
    /// Tries per block, backing off from 200 ms.
    pub attempts: u32,
}

/// What the fetch pass did.
#[derive(Debug, Default, Serialize)]
pub struct BackfillReport {
    /// Segments written.
    pub segments: u64,
    /// Blocks in them.
    pub blocks: u64,
    /// Transactions stored: those with a log of a tracked contract.
    pub txs: u64,
    /// Logs stored.
    pub logs: u64,
    /// Bytes of the segment files written.
    pub bytes: u64,
    /// Fetches repeated after a failure.
    pub retries: u64,
    /// Pieces left unwritten because a block could not be fetched.
    pub failed_segments: u64,
    /// Wall time of the run.
    pub seconds: u64,
    /// Blocks inside the floor and ceiling that the log still lacks, listed at the end.
    pub remaining_blocks: u64,
}

/// What the log lacks inside `floor..=ceiling`, newest first, split at version boundaries and into pieces of
/// at most `segment_blocks`. A piece's ends are the gap's ends, not multiples of anything: pieces are cut from
/// a gap's high end down. A range before the first version entry is left out.
pub fn missing<'v>(
    coverage: &[(u64, u64)],
    floor: u64,
    ceiling: u64,
    versions: &'v Versions,
    segment_blocks: u64,
) -> Vec<(u64, u64, &'v Version)> {
    let mut gaps = Vec::new();
    let mut next = floor;
    for &(first, last) in coverage {
        if last < next {
            continue;
        }
        if first > ceiling {
            break;
        }
        if first > next {
            gaps.push((next, first - 1));
        }
        next = last + 1;
    }
    if next <= ceiling {
        gaps.push((next, ceiling));
    }
    let mut pieces = Vec::new();
    for &(from, to) in gaps.iter().rev() {
        for (low, high, version) in versions.split(from, to).into_iter().rev() {
            let mut end = high;
            loop {
                let start = low.max(end.saturating_sub(segment_blocks.max(1) - 1));
                pieces.push((start, end, version));
                if start == low {
                    break;
                }
                end = start - 1;
            }
        }
    }
    pieces
}

/// One block, tried up to `attempts` times; `retries` counts the repeats.
async fn fetch_one<F, Fut>(
    fetch: &F,
    number: u64,
    attempts: u32,
    retries: &mut u64,
) -> Result<Block, SourceError>
where
    F: Fn(u64) -> Fut,
    Fut: Future<Output = Result<Block, SourceError>>,
{
    let mut wait = Duration::from_millis(200);
    let mut tries = 1;
    loop {
        let answer = match fetch(number).await {
            // A block that answers for another number would put the wrong block into the segment.
            Ok(block) if block.number != number => Err(SourceError::Malformed {
                block: number,
                reason: format!("the node answered with block {}", block.number),
            }),
            other => other,
        };
        match answer {
            Err(_) if tries < attempts.max(1) => {
                tries += 1;
                *retries += 1;
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
            other => return other,
        }
    }
}

/// The blocks of `first..=last` in order, or the first error. Nothing is kept of a failed piece.
async fn fetch_piece<F, Fut>(
    config: &BackfillConfig,
    fetch: &F,
    (first, last): (u64, u64),
    retries: &mut u64,
) -> Result<Vec<Block>, SourceError>
where
    F: Fn(u64) -> Fut,
    Fut: Future<Output = Result<Block, SourceError>>,
{
    // Each block counts its own retries; they are summed after, as the futures cannot share one counter.
    let mut answers = stream::iter(first..=last)
        .map(|number| async move {
            let mut repeated = 0;
            let answer = fetch_one(fetch, number, config.attempts, &mut repeated).await;
            (answer, repeated)
        })
        .buffered(config.concurrency.max(1));
    let mut blocks = Vec::with_capacity(usize::try_from(last - first + 1).unwrap_or(0));
    while let Some((answer, repeated)) = answers.next().await {
        *retries += repeated;
        blocks.push(answer?);
    }
    Ok(blocks)
}

/// The blocks the log lacks in the configured span, as listed now.
fn list(config: &BackfillConfig) -> eyre::Result<Vec<(u64, u64, &Version)>> {
    let coverage = Reader::open(&config.log)?.coverage();
    let ceiling = match (config.ceiling, coverage.last()) {
        (Some(ceiling), _) => ceiling,
        (None, Some(&(_, last))) => last,
        (None, None) => {
            bail!("the log holds nothing, so there is no block to fill below: give a ceiling")
        }
    };
    let floor = config.floor.unwrap_or_else(|| {
        config
            .versions
            .iter()
            .next()
            .map_or(0, |version| version.from)
    });
    Ok(missing(
        &coverage,
        floor,
        ceiling,
        &config.versions,
        config.segment_blocks,
    ))
}

fn count(pieces: &[(u64, u64, &Version)]) -> u64 {
    pieces.iter().map(|(first, last, _)| last - first + 1).sum()
}

/// Fills the log. Generic over the fetch so that tests run without a node. Returns when the pass is done
/// (`once`) or `stop` resolves.
pub async fn run<F, Fut>(
    config: &BackfillConfig,
    fetch: F,
    stop: impl Future<Output = ()>,
) -> eyre::Result<BackfillReport>
where
    F: Fn(u64) -> Fut,
    Fut: Future<Output = Result<Block, SourceError>>,
{
    tokio::pin!(stop);
    let began = Instant::now();
    std::fs::create_dir_all(config.log.join("segments"))
        .wrap_err_with(|| format!("creating {}", config.log.display()))?;
    let mut report = BackfillReport::default();
    'passes: loop {
        let pieces = list(config)?;
        let mut left = count(&pieces);
        let written = report.segments;
        for &(first, last, version) in &pieces {
            let piece_began = Instant::now();
            let fetched = tokio::select! {
                () = &mut stop => break 'passes,
                fetched = fetch_piece(config, &fetch, (first, last), &mut report.retries) => fetched,
            };
            let blocks = match fetched {
                Ok(blocks) => blocks,
                Err(e) => {
                    warn!(first, last, error = %e, "a block could not be fetched: the segment is left unwritten");
                    report.failed_segments += 1;
                    continue;
                }
            };
            let meta = config.versions.meta(version, config.chain_id);
            let stored: Vec<_> = blocks
                .iter()
                .map(|block| LoggedBlock::from_block(block, &meta.tracked))
                .collect();
            let path = write_segment(&config.log, &meta, &stored, config.level)?;
            report.segments += 1;
            report.blocks += stored.len() as u64;
            report.txs += stored.iter().map(|b| b.txs.len() as u64).sum::<u64>();
            report.logs += stored
                .iter()
                .flat_map(|b| &b.txs)
                .map(|t| t.logs.len() as u64)
                .sum::<u64>();
            report.bytes += std::fs::metadata(&path)?.len();
            left -= last - first + 1;
            info!(
                first,
                last,
                blocks_per_second = format_args!(
                    "{:.1}",
                    stored.len() as f64 / piece_began.elapsed().as_secs_f64().max(1e-9)
                ),
                remaining = left,
                "segment written"
            );
        }
        if config.once {
            break;
        }
        if report.segments == written {
            tokio::select! {
                () = &mut stop => break,
                () = tokio::time::sleep(config.idle) => {}
            }
        }
    }
    report.remaining_blocks = count(&list(config)?);
    report.seconds = began.elapsed().as_secs();
    Ok(report)
}
