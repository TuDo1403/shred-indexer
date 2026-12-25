use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use crate::glue::Glue;
use alloy::primitives::B256;
use rise_plugin::Dapp;
use rise_source::Block;
use tokio::task::JoinHandle;
use tracing::{error, info};

use super::SealedSide;
use crate::{
    host::FullFeed,
    status::{SealedCounters, Status},
};

/// The full set the sealed side writes beside one feed's ring: the feed, how many sealed blocks since the last
/// write began, and the write in flight (one at a time for a ring: an older set never renames over a newer).
pub(super) struct FeedFull<D: Dapp> {
    feed: FullFeed<D>,
    since: u64,
    pub(super) writing: Option<JoinHandle<bool>>,
}

impl<D: Dapp> FeedFull<D> {
    pub(super) const fn new(feed: FullFeed<D>) -> Self {
        Self {
            feed,
            since: 0,
            writing: None,
        }
    }
}

impl<D: Dapp, G: Glue<D>> SealedSide<'_, D, G> {
    /// Writes the full set of the sealed state as of `block`, when one is due: the state is copied here and the
    /// records are computed and written on a blocking thread. Not while the run is condemned, and not while the
    /// write before is still running (counted; the next block tries again).
    pub(super) async fn feed_full(&mut self, block: &Block) {
        let every = self.options.feed_full_every;
        // One copy of the sealed state for every ring written at this block, made when the first is due.
        let mut copy: Option<Arc<D::State>> = None;
        for full in &mut self.feed_full {
            full.since += 1;
            if full.since < every || self.condemned {
                continue;
            }
            if full
                .writing
                .as_ref()
                .is_some_and(|task| !task.is_finished())
            {
                if let Some(status) = &self.status {
                    status
                        .sealed
                        .feed_full_skipped
                        .fetch_add(1, Ordering::Relaxed);
                }
                continue;
            }
            if let Some(done) = full.writing.take() {
                drop(done.await);
            }
            full.since = 0;
            let number = block.number;
            let (path, run) = (full.feed.path.clone(), full.feed.run);
            let (partition, set) = (full.feed.partition, Arc::clone(&full.feed.full));
            let state =
                Arc::clone(copy.get_or_insert_with(|| Arc::new(self.reducer.state().clone())));
            let status = self.status.clone();
            full.writing = Some(write_feed_full(number, status, move || {
                set.write(&path, run, number, &state, partition)
            }));
        }
    }

    /// Counts a block just applied, and says whether the periodic snapshot is to be written at it. Not in a condemned
    /// run, and one write at a time, so that an older state never renames over a newer one: a write still running
    /// is not waited for, the next block tries again.
    pub(super) fn snapshot_due(&mut self) -> bool {
        self.since_snapshot += 1;
        self.options.snapshot_every != 0
            && self.since_snapshot >= self.options.snapshot_every
            && !self.condemned
            && self.writing.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Starts the history snapshot of the sealed state as of `block`, when due, and the periodic one when `due`, which
    /// is what [`Self::snapshot_due`] said of this block.
    pub(super) async fn snapshots(&mut self, block: &Block, due: bool) {
        if let Some(log_dir) = &self.paths.log
            && self.options.history_every != 0
            && !self.history_stopped
            && block.number.is_multiple_of(self.options.history_every)
        {
            // The writes that ended since the last interval are counted now, as `reap` does for the periodic
            // one: a service has no end at which to count them, and holds a handle per interval until then.
            for write in std::mem::take(&mut self.history_writing) {
                if write.is_finished() {
                    reap(
                        write,
                        &mut self.report.history_snapshots_written,
                        &mut self.report.history_snapshot_failures,
                    )
                    .await;
                } else {
                    self.history_writing.push(write);
                }
            }
            // The copy is this side's only cost of history, once per interval.
            self.history_writing.push(write_history_snapshot::<D>(
                log_dir.clone(),
                self.header.chain_id,
                (block.number, block.hash, block.timestamp),
                self.reducer.state().clone(),
                self.status.clone(),
            ));
        }

        // The block's own cause condemns the run after `due` was said.
        if due && !self.condemned {
            if let Some(write) = self.writing.take() {
                reap(
                    write,
                    &mut self.report.snapshots_written,
                    &mut self.report.snapshot_failures,
                )
                .await;
            }
            self.since_snapshot = 0;
            // The copy is the price of not holding the reducer while the file is written.
            let began = Instant::now();
            let copy = self.reducer.state().clone();
            self.snapshot_copy.record(began.elapsed());
            self.writing = Some(write_snapshot::<D, G>(
                self.paths.out_snapshot.clone(),
                self.header.chain_id,
                (block.number, block.hash, block.timestamp),
                copy,
                self.status
                    .clone()
                    .map(|status| (status, Arc::clone(&self.glue))),
            ));
        }
    }
}

/// Where a failed write is counted for the readers: the run's status and the counter in it. `None` without a
/// status.
type Failures = Option<(Arc<Status>, fn(&SealedCounters) -> &AtomicU64)>;

const fn periodic_failures(counters: &SealedCounters) -> &AtomicU64 {
    &counters.snapshot_failures
}

const fn history_failures(counters: &SealedCounters) -> &AtomicU64 {
    &counters.history_snapshot_failures
}

const fn feed_full_failures(counters: &SealedCounters) -> &AtomicU64 {
    &counters.feed_full_failures
}

/// Runs `write` on a blocking thread and logs the outcome when it ends, `what` naming what is written.
/// Whether it was written. A write that fails, by an error or by a panic, is counted in `failures`.
fn spawn_write<E: std::fmt::Display + Send + 'static>(
    what: &'static str,
    block: u64,
    failures: Failures,
    write: impl FnOnce() -> Result<(), E> + Send + 'static,
) -> JoinHandle<bool> {
    tokio::spawn(async move {
        let written = match tokio::task::spawn_blocking(write).await {
            Ok(Ok(())) => {
                info!(block, "{what} written");
                true
            }
            Ok(Err(error)) => {
                error!(block, %error, "{what} write failed");
                false
            }
            Err(error) => {
                error!(block, %error, "{what} write failed");
                false
            }
        };
        if let (false, Some((status, counter))) = (written, &failures) {
            counter(&status.sealed).fetch_add(1, Ordering::Relaxed);
        }
        written
    })
}

/// Runs `write`, one feed's full set of the sealed state as of `block`, on a blocking thread. Whether it was
/// written. A written set is counted in `status` with its block; a failed write, by an error or a panic, by
/// `spawn_write`.
fn write_feed_full(
    block: u64,
    status: Option<Arc<Status>>,
    write: impl FnOnce() -> io::Result<()> + Send + 'static,
) -> JoinHandle<bool> {
    let failures: Failures = status
        .clone()
        .map(|status| (status, feed_full_failures as _));
    spawn_write("feed full set", block, failures, move || {
        let written = write();
        if let (Ok(()), Some(status)) = (&written, &status) {
            status
                .sealed
                .feed_full_written
                .fetch_add(1, Ordering::Relaxed);
            status
                .sealed
                .feed_full_block
                .store(block, Ordering::Relaxed);
        }
        written
    })
}

/// Writes the sealed state as of `block` to `path`. Whether it was written. With a `status`, the copy is then
/// audited on this same blocking thread (`Glue::audit`) and a failed write is counted: the file is written
/// before the audit, so the audit delays nothing but the next write.
fn write_snapshot<D: Dapp, G: Glue<D>>(
    path: PathBuf,
    chain_id: u64,
    (block, hash, timestamp): (u64, B256, u64),
    state: D::State,
    status: Option<(Arc<Status>, Arc<G>)>,
) -> JoinHandle<bool> {
    let failures: Failures = status
        .as_ref()
        .map(|(status, _)| (Arc::clone(status), periodic_failures as _));
    spawn_write("snapshot", block, failures, move || {
        let written = rise_store::write(
            &path,
            &D::reducer_version(),
            chain_id,
            block,
            hash,
            timestamp,
            &state,
        )
        .map(|_| ());
        if let (Ok(()), Some((status, glue))) = (&written, &status) {
            status.sealed.checked(glue.audit(&state), block);
        }
        written
    })
}

/// Writes the sealed state as the history snapshot of `block` in the event log directory `dir`. Whether it
/// was written. A failed write is counted in `status`, as the periodic snapshot's is.
fn write_history_snapshot<D: Dapp>(
    dir: PathBuf,
    chain_id: u64,
    point: (u64, B256, u64),
    state: D::State,
    status: Option<Arc<Status>>,
) -> JoinHandle<bool> {
    let failures: Failures = status.map(|status| (status, history_failures as _));
    spawn_write("history snapshot", point.0, failures, move || {
        rise_history::write_snapshot(&dir, &D::reducer_version(), chain_id, point, &state)
            .map(|_| ())
    })
}

/// Takes the result of a finished snapshot write into the report's two counts. A failed write does not end the
/// run: the snapshot before it stays, and the next interval tries again.
pub(super) async fn reap(task: JoinHandle<bool>, written: &mut u64, failed: &mut u64) {
    if task.await.unwrap_or(false) {
        *written += 1;
    } else {
        *failed += 1;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Arc;

    use rise_source::shred::StreamStats;

    use super::*;

    /// A write that panics is a failure too: counted where the counter says, and not written.
    #[test]
    fn a_write_that_panics_is_counted_as_failed() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let status = Arc::new(Status::new(Arc::new(StreamStats::default()), "v0.0.0"));
        let failures: Failures = Some((Arc::clone(&status), history_failures));
        let written = runtime.block_on(async {
            spawn_write("test", 1, failures, || -> Result<(), String> {
                panic!("the write broke")
            })
            .await
            .unwrap()
        });
        assert!(!written);
        assert_eq!(status.read().history_snapshot_failures, 1);
        assert_eq!(status.read().snapshot_failures, 0);
    }

    /// What the full set's counters read after one write: `(written, block, failures)`.
    fn feed_counts(
        write: impl FnOnce() -> io::Result<()> + Send + 'static,
    ) -> (bool, (u64, u64, u64)) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let status = Arc::new(Status::new(Arc::new(StreamStats::default()), "v0.0.0"));
        let written = runtime.block_on(async {
            write_feed_full(7, Some(Arc::clone(&status)), write)
                .await
                .unwrap()
        });
        let counts = status.read();
        (
            written,
            (
                counts.feed_full_written,
                counts.feed_full_block,
                counts.feed_full_failures,
            ),
        )
    }

    /// A full set that is written is counted with its block, and no failure.
    #[test]
    fn a_feed_full_set_that_is_written_is_counted() {
        assert_eq!(feed_counts(|| Ok(())), (true, (1, 7, 0)));
    }

    /// A full set whose write fails is one failure: the closure does not count it beside `spawn_write`.
    #[test]
    fn a_feed_full_set_that_fails_is_counted_once() {
        let failed = || Err(io::Error::other("the disk is full"));
        assert_eq!(feed_counts(failed), (false, (0, 0, 1)));
    }

    /// A full set whose write panics is a failure too: the log line was all a panic left before.
    #[test]
    fn a_feed_full_set_that_panics_is_counted_as_failed() {
        let panics = || -> io::Result<()> { panic!("the records broke") };
        assert_eq!(feed_counts(panics), (false, (0, 0, 1)));
    }
}
