use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use crate::glue::Glue;
use alloy::primitives::B256;
use rise_plugin::Dapp;
use rise_source::Block;
use tokio::task::JoinHandle;
use tracing::{error, info};

use super::SealedSide;
use crate::{host::FullFeed, status::Status};

/// The full set the sealed side writes beside one feed's ring: the feed, how many sealed blocks since the last
/// write began, and the write in flight (one at a time for a ring: they share the temporary file).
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
            full.writing = Some(spawn_write("feed full set", number, move || {
                let written = set.write(&path, run, number, &state, partition);
                if let Some(status) = &status {
                    match &written {
                        Ok(()) => {
                            status
                                .sealed
                                .feed_full_written
                                .fetch_add(1, Ordering::Relaxed);
                            status
                                .sealed
                                .feed_full_block
                                .store(number, Ordering::Relaxed);
                        }
                        Err(_) => {
                            status
                                .sealed
                                .feed_full_failures
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                written
            }));
        }
    }

    /// Starts the history snapshot and the periodic snapshot of the sealed state as of `block`, when due.
    pub(super) async fn snapshots(&mut self, block: &Block) {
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

        self.since_snapshot += 1;
        if self.options.snapshot_every != 0
            && self.since_snapshot >= self.options.snapshot_every
            && !self.condemned
        {
            // One write at a time: they share the temporary file. A write still running is not waited
            // for, the next block tries again.
            if self
                .writing
                .as_ref()
                .is_some_and(|task| !task.is_finished())
            {
                return;
            }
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

/// Runs `write` on a blocking thread and logs the outcome when it ends, `what` naming what is written.
/// Whether it was written.
fn spawn_write<E: std::fmt::Display + Send + 'static>(
    what: &'static str,
    block: u64,
    write: impl FnOnce() -> Result<(), E> + Send + 'static,
) -> JoinHandle<bool> {
    tokio::spawn(async move {
        match tokio::task::spawn_blocking(write).await {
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
        }
    })
}

/// Writes the sealed state as of `block` to `path`. Whether it was written. With a `status`, the copy is then
/// audited on this same blocking thread (`Glue::audit`) and a failed write is counted there: the file is written
/// before the audit, so the audit delays nothing but the next write.
fn write_snapshot<D: Dapp, G: Glue<D>>(
    path: PathBuf,
    chain_id: u64,
    (block, hash, timestamp): (u64, B256, u64),
    state: D::State,
    status: Option<(Arc<Status>, Arc<G>)>,
) -> JoinHandle<bool> {
    spawn_write("snapshot", block, move || {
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
        if let Some((status, glue)) = &status {
            if written.is_ok() {
                status.sealed.checked(glue.audit(&state), block);
            } else {
                status
                    .sealed
                    .snapshot_failures
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        written
    })
}

/// Writes the sealed state as the history snapshot of `block` in the event log directory `dir`. Whether it
/// was written. A failed write is counted in `status` where it happens, as the periodic snapshot's is.
fn write_history_snapshot<D: Dapp>(
    dir: PathBuf,
    chain_id: u64,
    point: (u64, B256, u64),
    state: D::State,
    status: Option<Arc<Status>>,
) -> JoinHandle<bool> {
    spawn_write("history snapshot", point.0, move || {
        let written =
            rise_history::write_snapshot(&dir, &D::reducer_version(), chain_id, point, &state)
                .map(|_| ());
        if let (Err(_), Some(status)) = (&written, &status) {
            status
                .sealed
                .history_snapshot_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        written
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
