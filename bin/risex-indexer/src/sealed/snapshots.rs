use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use alloy::primitives::B256;
use rise_engine::glue::Audit;
use rise_source::Block;
use risex_state::state::State;
use tokio::task::JoinHandle;
use tracing::{error, info};

use super::SealedSide;
use crate::{
    glue::check_accounts,
    options::{BookConfigs, RunReport},
    status::Status,
};

/// The full set the sealed side writes beside the feed's ring: where, for which run, how many sealed blocks
/// since the last write began, and the write in flight (one at a time: they share the temporary file).
pub(super) struct FeedFull {
    path: PathBuf,
    run: u64,
    since: u64,
    pub(super) writing: Option<JoinHandle<bool>>,
}

impl FeedFull {
    pub(super) const fn new(path: PathBuf, run: u64) -> Self {
        Self {
            path,
            run,
            since: 0,
            writing: None,
        }
    }
}

impl<'a, G: BookConfigs> SealedSide<'a, G> {
    /// Writes the full set of the sealed state as of `block`, when one is due: the state is copied here and the
    /// records are computed and written on a blocking thread. Not while the run is condemned, and not while the
    /// write before is still running (counted; the next block tries again).
    pub(super) async fn feed_full(&mut self, block: &Block) {
        let every = self.options.feed_full_every;
        let Some(full) = self.feed_full.as_mut() else {
            return;
        };
        full.since += 1;
        if full.since < every || self.condemned {
            return;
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
            return;
        }
        if let Some(done) = full.writing.take() {
            drop(done.await);
        }
        full.since = 0;
        let (path, run, number) = (full.path.clone(), full.run, block.number);
        let state = self.reducer.state.clone();
        let status = self.status.clone();
        full.writing = Some(spawn_write("feed full set", number, move || {
            let written = risex_feed::full::write_full(&path, run, number, &state);
            if let Some(status) = &status {
                match &written {
                    Ok(_) => {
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
            written.map(|_| ())
        }));
    }

    /// Starts the history snapshot and the periodic snapshot of the sealed state as of `block`, when due.
    pub(super) async fn snapshots(&mut self, block: &Block) {
        if let Some(log_dir) = &self.paths.log
            && self.options.history_every != 0
            && !self.history_stopped
            && block.number.is_multiple_of(self.options.history_every)
        {
            // The copy is this side's only cost of history, once per interval.
            self.history_writing.push(write_history_snapshot(
                log_dir.clone(),
                self.header.chain_id,
                (block.number, block.hash, block.timestamp),
                self.reducer.state.clone(),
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
                reap(write, &mut self.report).await;
            }
            self.since_snapshot = 0;
            // The copy is the price of not holding the reducer while the file is written.
            let began = Instant::now();
            let copy = self.reducer.state.clone();
            self.snapshot_copy.record(began.elapsed());
            self.writing = Some(write_snapshot(
                self.paths.out_snapshot.clone(),
                self.header.chain_id,
                (block.number, block.hash, block.timestamp),
                copy,
                self.status.clone(),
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
/// checked on this same blocking thread (see [`crate::status::check_accounts`]) and a failed write is counted
/// there: the file is written before the check, so the check delays nothing but the next write.
fn write_snapshot(
    path: PathBuf,
    chain_id: u64,
    (block, hash, timestamp): (u64, B256, u64),
    state: State,
    status: Option<Arc<Status>>,
) -> JoinHandle<bool> {
    spawn_write("snapshot", block, move || {
        let written = rise_store::write(
            &path,
            &risex_state::reducer_version(),
            chain_id,
            block,
            hash,
            timestamp,
            &state,
        )
        .map(|_| ());
        if let Some(status) = &status {
            if written.is_ok() {
                let (negative_equity, unknown) = check_accounts(&state);
                status.sealed.checked(
                    Audit {
                        negative_equity,
                        unknown,
                    },
                    block,
                );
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
/// was written.
fn write_history_snapshot(
    dir: PathBuf,
    chain_id: u64,
    point: (u64, B256, u64),
    state: State,
) -> JoinHandle<bool> {
    spawn_write("history snapshot", point.0, move || {
        rise_history::write_snapshot(
            &dir,
            &risex_state::reducer_version(),
            chain_id,
            point,
            &state,
        )
        .map(|_| ())
    })
}

/// Takes the result of a finished snapshot write into the report. A failed write does not end the run:
/// the snapshot before it stays, and the next interval tries again.
pub(super) async fn reap(task: JoinHandle<bool>, report: &mut RunReport) {
    if task.await.unwrap_or(false) {
        report.snapshots_written += 1;
    } else {
        report.snapshot_failures += 1;
    }
}
