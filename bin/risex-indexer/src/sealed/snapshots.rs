use std::{path::PathBuf, time::Instant};

use alloy::primitives::B256;
use risex_source::Block;
use risex_state::state::State;
use tokio::task::JoinHandle;
use tracing::{error, info};

use super::SealedSide;
use crate::options::{BookConfigs, RunReport};

impl<'a, G: BookConfigs> SealedSide<'a, G> {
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

/// Writes the sealed state as of `block` to `path`. Whether it was written.
fn write_snapshot(
    path: PathBuf,
    chain_id: u64,
    (block, hash, timestamp): (u64, B256, u64),
    state: State,
) -> JoinHandle<bool> {
    spawn_write("snapshot", block, move || {
        risex_store::write(&path, chain_id, block, hash, timestamp, &state).map(|_| ())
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
        risex_history::write_snapshot(&dir, chain_id, point, &state).map(|_| ())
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
