//! The backfill: fills the event log backwards from where it starts, from an archive node.
//!
//! The fetch pass lists what the log lacks, newest first, and for each piece fetches its blocks with the
//! routine the live catch-up uses, builds each block with [`LoggedBlock::from_block`] and writes the piece as
//! one sealed segment. It never writes `open.rxl`, which belongs to the live writer, but every listing walks
//! its frames, so as not to seal over the blocks it holds; an open file that does not read ends the run with
//! that error, a standing run too. A segment is written whole (temporary file, sync, rename), so stopping or
//! killing the process at any moment leaves no partial segment and loses at most the piece in progress. A
//! piece with any block that could not be fetched is not written at all and stays listed as missing; the next
//! pass tries it again. A standing run lists the log again after every segment (refreshing the listing it
//! keeps), so that the newest gap is always the next one.

use std::{
    future::Future,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use alloy::primitives::B256;
use eyre::{WrapErr, bail};
use futures_util::{StreamExt, stream};
use rise_history::{CheckVerdict, Stop};
use rise_log::{LoggedBlock, Reader, write_segment};
use rise_source::{Block, SourceError};
use risex_dapp::Risex;
use risex_index::ranges::subtract;
use serde::Serialize;
use tracing::{info, warn};

use risex_config::{Emitters, Version, Versions};

use crate::{block_causes::of_block, glue::NodeReads, grid::confirm_grid};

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
/// a gap's high end down. A range before the first version entry is left out. `coverage` is ascending and
/// disjoint, as [`Reader::coverage`] gives it.
pub fn missing<'v>(
    coverage: &[(u64, u64)],
    floor: u64,
    ceiling: u64,
    versions: &'v Versions,
    segment_blocks: u64,
) -> Vec<(u64, u64, &'v Version)> {
    let gaps = subtract(&[(floor, ceiling)], coverage);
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

/// The blocks the log lacks in the configured span, as listed now. `kept` is the listing of the pass before, or
/// `None` at the first: a refresh of it reads the head of no segment it lists already, where a full open reads
/// every one (a standing run lists after each segment it writes, and every `idle` when it has none to write).
fn list<'c>(
    config: &'c BackfillConfig,
    kept: &mut Option<Reader>,
) -> eyre::Result<Vec<(u64, u64, &'c Version)>> {
    // A sealed segment with a damaged head, or a head that names another range, is left out of the listing, and its
    // range is a gap here, which is what a backfill is for. Every other reader keeps `open`, an error naming the file.
    // A head ruined in place after it was listed stays listed until a restart: a refresh reuses the heads it has.
    let (reader, damaged) = match kept {
        Some(previous) => previous.refresh_lenient()?,
        None => Reader::open_lenient(&config.log)?,
    };
    for (_, path) in &damaged {
        warn!(
            path = %path.display(),
            "a sealed segment has a damaged head, or a head that names another range, and is treated as a gap; if a pass leaves it listed (another segment overlaps it, or a version boundary splits it), remove it by hand and run the backfill again"
        );
    }
    let coverage = reader.coverage();
    *kept = Some(reader);
    // A segment left out as damaged still has the range its name claims, which is where a log that ends in one ends:
    // from the coverage alone the pass would find no gap above the last healthy segment. It is read from this
    // listing: a second listing could see a segment the live writer sealed since, which the coverage lacks, and the
    // pass would fetch its range again.
    let named = damaged.iter().map(|&((_, last), _)| last).max();
    let ceiling = match (
        config.ceiling,
        coverage.last().map(|&(_, last)| last).max(named),
    ) {
        (Some(ceiling), _) | (None, Some(ceiling)) => ceiling,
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
    std::fs::create_dir_all(config.log.join(rise_log::SEGMENTS_DIR))
        .wrap_err_with(|| format!("creating {}", config.log.display()))?;
    let mut report = BackfillReport::default();
    let mut kept = None;
    'passes: loop {
        let pieces = list(config, &mut kept)?;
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
            let meta = version.meta(config.chain_id);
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
            // A standing run can be busy for days on the old range, and the newest gap is the one to fill
            // first: a gap the live writer left while the indexer was stopped would otherwise wait for
            // the whole old range. A piece that failed is tried again too, once per segment written.
            if !config.once {
                continue 'passes;
            }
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
    report.remaining_blocks = count(&list(config, &mut kept)?);
    report.seconds = began.elapsed().as_secs();
    Ok(report)
}

/// What the replay pass did.
#[derive(Debug, Serialize)]
pub struct ReplayReport {
    /// History snapshots written.
    pub written: u64,
    /// Blocks applied from the log.
    pub blocks_replayed: u64,
    /// Markets opened in the replayed blocks whose grid the order book confirmed.
    pub markets_confirmed: u64,
    /// Where state ended in a range, on a cause the live run stops on too: a reducer error, an undecodable log
    /// of a contract of ours, an upgrade to an implementation the versions file does not list, or a grid the
    /// order book does not confirm. Each is recorded in `coverage.json`; nothing was written past it in its range.
    pub stops: Vec<Stop>,
    /// Wall time.
    pub seconds: u64,
}

/// The entries of `opened` (the reducer's record of the markets it created, `Risex::opened`) that `block` made: the
/// newest ones, whose transaction is in the block. A market listed again creates nothing and has no entry. The match
/// is exact because a transaction is in one block only, so no earlier block's entry has a transaction in this one; the
/// reducer of a range is new, which only bounds the list to the range's own entries.
fn opened_in<'a>(block: &Block, opened: &'a [(u16, u32, B256)]) -> &'a [(u16, u32, B256)] {
    let ours = opened
        .iter()
        .rev()
        .take_while(|(_, _, tx_hash)| block.txs.iter().any(|tx| tx.tx_hash == *tx_hash))
        .count();
    &opened[opened.len() - ours..]
}

/// Replays every state range of the log in `log`, writing a history snapshot every `every` blocks, and
/// confirms the grid of each market a replayed block opens against the order book at that block's hash. The
/// markets are those the reducer recorded for the block, which the live indexer confirms too (`confirm_grid`). It
/// also applies to each block the live run's tests of a block alone: an undecodable log of a contract of ours, and
/// an upgrade of a proxy of ours ([`Emitters::ours`]) to an implementation `versions` does not list. A reducer error
/// is the fourth cause, found by the replay itself. Every block of a range is checked, not those after the last
/// snapshot only: see `History::fill_snapshots_with`.
///
/// A stop is a result, not an error: the range ends at the block before, the fetch pass is unaffected. A grid
/// the node could not be asked for is an error, and records nothing: the next run checks it again. So is an anchor that
/// cannot be read (a range whose anchor another reducer wrote is set aside, and no error). The error names the stops
/// this run recorded before it, which no report then carries.
pub async fn replay<B>(
    log: &Path,
    every: u64,
    tracked: Emitters,
    versions: Versions,
    node: B,
) -> eyre::Result<ReplayReport>
where
    B: NodeReads + Send + 'static,
{
    let began = Instant::now();
    let handle = tokio::runtime::Handle::current();
    let log = log.to_path_buf();
    // The replay is blocking work that waits on the node now and then, so it runs off the async threads.
    let (filled, markets_confirmed) = tokio::task::spawn_blocking(move || {
        let mut confirmed = 0u64;
        let mut check = |risex: &Risex, block: &Block| -> CheckVerdict {
            // What the block shows alone, by the tests the live run applies, and of its causes the one of the earliest
            // transaction, as the live run records it.
            let (causes, _) = of_block(&tracked, &versions, block, &risex.undecodable_rows);
            if let Some(cause) = causes.into_iter().min_by_key(|c| c.tx_index) {
                return CheckVerdict::Stop(cause.cause);
            }
            // The markets the reducer created in this block, confirmed as `RisexGlue::causes` confirms them: the
            // grid the state holds against what the order book stores.
            for &(market, ..) in opened_in(block, &risex.opened) {
                let Some(grid) = risex.state.market(market) else {
                    continue;
                };
                let grid = (grid.step_size, grid.step_price);
                match handle.block_on(confirm_grid(&node, market, grid, block.hash)) {
                    CheckVerdict::Ok => confirmed += 1,
                    other => return other,
                }
            }
            CheckVerdict::Ok
        };
        risex_dapp::history::open(&log)
            .and_then(|history| history.fill_snapshots_with(every, &mut check))
            .map(|filled| (filled, confirmed))
    })
    .await
    .wrap_err("the replay task")??;
    Ok(ReplayReport {
        written: filled.written,
        blocks_replayed: filled.blocks_replayed,
        markets_confirmed,
        stops: filled.stops,
        seconds: began.elapsed().as_secs(),
    })
}
