//! The writer: sealed blocks go from the follow loop to a thread of their own that appends them to the log.
//!
//! The loop only ever calls [`LogHandle::push`], which clones a shared pointer and tries to put it on a
//! bounded queue. It never waits. When the queue is full, or the writer has stopped, the block is not taken:
//! the log gets a gap, which a later backfill fills, and the indexer goes on. The conversion, the disk
//! writes, the syncs and the compression all happen on the writer's thread.

use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread::JoinHandle,
    time::Instant,
};

use alloy::primitives::Address;
use rise_source::Block;
use serde::Serialize;
use std::sync::mpsc::{self, Receiver, SyncSender};
use tracing::{error, info, warn};

use crate::{LogError, LoggedBlock, Meta, OpenSegment, sealed_names};

/// The zstd level of sealed segments unless told otherwise: the highest that seals 1,000 blocks in under two
/// seconds on one core (`docs/audit/2026-11-event-log.md`, section 1).
pub const DEFAULT_LEVEL: i32 = 9;

/// The zstd levels a segment can be sealed at: zstd's own range, outside which it uses the nearest level without a
/// word. A flag that takes a level refuses the rest with it.
pub fn level_range() -> std::ops::RangeInclusive<i32> {
    zstd::compression_level_range()
}

/// Blocks in a sealed segment unless the caller says otherwise.
pub const DEFAULT_SEGMENT_BLOCKS: u64 = 1_000;

/// Blocks the writer's queue holds before `push` drops one, unless the caller says otherwise.
pub const DEFAULT_QUEUE_BLOCKS: usize = 600;

/// How the writer is set up.
#[derive(Debug, Clone)]
pub struct WriterConfig {
    /// The log directory.
    pub dir: PathBuf,
    /// What the segments are written for.
    pub meta: Meta,
    /// Blocks per segment: the open segment is sealed after this many. [`DEFAULT_SEGMENT_BLOCKS`] by default.
    pub segment_blocks: u64,
    /// Blocks the queue holds before `push` drops. [`DEFAULT_QUEUE_BLOCKS`] by default.
    pub queue: usize,
    /// The zstd level of sealed segments.
    pub level: i32,
}

/// What the writer did so far.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LogStats {
    /// Blocks appended.
    pub written: u64,
    /// Blocks `push` did not take: the queue was full or the writer had stopped.
    pub dropped: u64,
    /// Blocks not written because the log already ends at or after them (a restart from an older
    /// snapshot re-applies them).
    pub skipped_known: u64,
    /// Segments sealed.
    pub segments_sealed: u64,
    /// Times a block did not continue the log, which started a new segment.
    pub gaps: u64,
    /// The writer hit an I/O error and stopped. The log ends where it was.
    pub failed: bool,
}

/// The writer thread's counters.
#[derive(Debug, Default)]
struct Shared {
    written: AtomicU64,
    skipped_known: AtomicU64,
    segments_sealed: AtomicU64,
    gaps: AtomicU64,
    failed: AtomicBool,
}

/// The loop's end of the writer: one loop, one handle.
#[derive(Debug)]
pub struct LogHandle {
    tx: Option<SyncSender<Arc<Block>>>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    dropped: AtomicU64,
    /// The current run of drops: the block it began at and its length; 0 when the last push was taken.
    run_first: AtomicU64,
    run_len: AtomicU64,
}

impl LogHandle {
    /// Never blocks. `false` when the block was not taken: the queue is full or the writer has stopped.
    ///
    /// One warning when a run of drops begins and one when blocks are taken again, so a stalled disk costs
    /// two lines and not one per block.
    pub fn push(&self, block: Arc<Block>) -> bool {
        let number = block.number;
        let taken = self
            .tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(block).is_ok());
        if taken {
            if self.run_len.load(Relaxed) > 0 {
                let blocks = self.run_len.swap(0, Relaxed);
                warn!(
                    first = self.run_first.load(Relaxed),
                    blocks, "event log takes blocks again"
                );
            }
        } else {
            self.dropped.fetch_add(1, Relaxed);
            if self.run_len.fetch_add(1, Relaxed) == 0 {
                self.run_first.store(number, Relaxed);
                warn!(
                    block = number,
                    "event log is not taking blocks: dropping until it does"
                );
            }
        }
        taken
    }

    /// The counters now.
    pub fn stats(&self) -> LogStats {
        let s = &self.shared;
        LogStats {
            written: s.written.load(Relaxed),
            dropped: self.dropped.load(Relaxed),
            skipped_known: s.skipped_known.load(Relaxed),
            segments_sealed: s.segments_sealed.load(Relaxed),
            gaps: s.gaps.load(Relaxed),
            failed: s.failed.load(Relaxed),
        }
    }

    /// Ends the queue and waits for the writer to drain and sync what it holds.
    pub fn finish(mut self) -> LogStats {
        drop(self.tx.take());
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            self.shared.failed.store(true, Relaxed);
        }
        self.stats()
    }
}

/// Starts the writer on its own OS thread (not a runtime worker: it syncs to disk).
pub fn spawn(config: WriterConfig) -> Result<LogHandle, LogError> {
    let shared = Arc::new(Shared::default());
    let mut appender = Appender::new(&config, Arc::clone(&shared))?;
    start(&config, shared, move |block| appender.take(block))
}

/// Like [`spawn`] with the disk replaced by `sink`, which is called for each block taken. For tests.
#[doc(hidden)]
pub fn spawn_with(
    config: WriterConfig,
    sink: impl FnMut(&LoggedBlock) -> Result<(), LogError> + Send + 'static,
) -> Result<LogHandle, LogError> {
    start(&config, Arc::new(Shared::default()), sink)
}

fn start(
    config: &WriterConfig,
    shared: Arc<Shared>,
    sink: impl FnMut(&LoggedBlock) -> Result<(), LogError> + Send + 'static,
) -> Result<LogHandle, LogError> {
    assert!(
        config.queue > 0,
        "the log queue must hold at least one block"
    );
    let (tx, rx) = mpsc::sync_channel(config.queue);
    let tracked = config.meta.tracked.clone();
    let thread = std::thread::Builder::new()
        .name("event-log".into())
        .spawn({
            let shared = Arc::clone(&shared);
            move || drain(rx, &tracked, sink, &shared)
        })?;
    Ok(LogHandle {
        tx: Some(tx),
        shared,
        thread: Some(thread),
        dropped: AtomicU64::new(0),
        run_first: AtomicU64::new(0),
        run_len: AtomicU64::new(0),
    })
}

/// The writer thread: takes blocks until the queue ends or the sink fails. After a failure the receiver
/// is dropped, so every later `push` finds the queue closed and returns `false`.
fn drain(
    rx: Receiver<Arc<Block>>,
    tracked: &[Address],
    mut sink: impl FnMut(&LoggedBlock) -> Result<(), LogError>,
    shared: &Shared,
) {
    while let Ok(block) = rx.recv() {
        let logged = LoggedBlock::from_block(&block, tracked);
        drop(block);
        if let Err(error) = sink(&logged) {
            error!(block = logged.number, %error, "event log write failed: the log stops here");
            shared.failed.store(true, Relaxed);
            return;
        }
    }
}

/// The real sink: appends to the open segment, rolls it, and counts what it did.
struct Appender {
    config: WriterConfig,
    open: Option<OpenSegment>,
    /// The last block the log holds, including what this run wrote.
    end: Option<u64>,
    shared: Arc<Shared>,
}

impl Appender {
    fn new(config: &WriterConfig, shared: Arc<Shared>) -> Result<Self, LogError> {
        let open = OpenSegment::open(&config.dir, &config.meta)?;
        // From the names, not the contents: one rotted old segment must not stop the indexer from starting,
        // and the start-up does not grow with the number of segments.
        let sealed = sealed_names(&config.dir)?.into_iter().map(|(_, last)| last);
        let end = sealed.chain(open.range().map(|(_, last)| last)).max();
        Ok(Self {
            config: config.clone(),
            open: Some(open),
            end,
            shared,
        })
    }

    fn take(&mut self, block: &LoggedBlock) -> Result<(), LogError> {
        // Everything up to the log's end is skipped, also a block in an older gap: appending below the
        // open segment would break the order, and filling old gaps is the backfill's work.
        if self.end.is_some_and(|end| block.number <= end) {
            self.shared.skipped_known.fetch_add(1, Relaxed);
            return Ok(());
        }
        let gap = self.end.filter(|end| block.number != end + 1);
        if let Some(end) = gap {
            warn!(
                from = end + 1,
                to = block.number - 1,
                "event log gap: these blocks are not in the log"
            );
            self.shared.gaps.fetch_add(1, Relaxed);
        }
        // The open segment can end below the log's end (a backfill wrote sealed segments above it while
        // the indexer was down): a block that continues the log may still not continue the open file.
        let breaks_open = self
            .open
            .as_ref()
            .and_then(OpenSegment::range)
            .is_some_and(|(_, last)| block.number != last + 1);
        if gap.is_some() || breaks_open {
            self.roll()?;
        }
        let open = self
            .open
            .as_mut()
            .ok_or_else(|| io::Error::other("the open segment is gone"))?;
        match open.append(block) {
            Ok(()) => {}
            // A block the format cannot hold must not stop the log for the run: it is left out, and the next
            // block is a gap that starts a segment.
            Err(LogError::Unencodable(why)) => {
                error!(block = block.number, %why, "event log cannot hold this block: left out");
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        self.end = Some(block.number);
        self.shared.written.fetch_add(1, Relaxed);
        if open
            .range()
            .is_some_and(|(first, last)| last - first + 1 >= self.config.segment_blocks)
        {
            self.roll()?;
        }
        Ok(())
    }

    /// Seals the open segment if it holds blocks, and starts the next one.
    fn roll(&mut self) -> Result<(), LogError> {
        let open = self
            .open
            .take()
            .ok_or_else(|| io::Error::other("the open segment is gone"))?;
        let Some((first, last)) = open.range() else {
            self.open = Some(open);
            return Ok(());
        };
        let started = Instant::now();
        let path = open.seal(self.config.level)?;
        let bytes = std::fs::metadata(&path)?.len();
        self.shared.segments_sealed.fetch_add(1, Relaxed);
        info!(
            first,
            last,
            bytes,
            millis = started.elapsed().as_millis(),
            "event log segment sealed"
        );
        self.open = Some(OpenSegment::open(&self.config.dir, &self.config.meta)?);
        Ok(())
    }
}
