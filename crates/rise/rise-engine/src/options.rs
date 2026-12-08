//! The types both sides of a run share: where it reads and writes, how it behaves, and what it saw.

use std::{ops::Deref, path::PathBuf, time::Duration};

use crate::{
    glue::{Glue, Sound},
    host::HostReport,
    stopped::Stopped,
};
use eyre::WrapErr;
use rise_log::LogStats;
use rise_order::Stats;
use serde::Serialize;

use crate::{
    drive::{FollowReport, LatencyReport, stream_held},
    latency::Summary,
    phase::Exit,
};

/// Where a run reads and writes.
#[derive(Debug, Clone)]
pub struct RunPaths {
    /// Where the sealed state is written as a snapshot at the end.
    pub out_snapshot: PathBuf,
    /// Directory for the dapp's rows, the plugins' outputs and the engine's `report.json`.
    pub out: PathBuf,
    /// The event log directory, when the run keeps one: history snapshots are written there, and the stop
    /// when the run ends itself.
    pub log: Option<PathBuf>,
}

impl RunPaths {
    /// Takes the locks a run writes under: the log directory's (its open segment has one writer) and the
    /// snapshot's own (a second run would rename its states over this one's). Held until the result is dropped;
    /// a second run on the same files is refused, and a lock a dead process held is not one.
    pub fn lock(&self) -> eyre::Result<Vec<rise_store::FileLock>> {
        // The plugins' consumers open their output here before the run writes anything: a first start must not
        // fail on it.
        std::fs::create_dir_all(&self.out)
            .wrap_err_with(|| format!("creating {}", self.out.display()))?;
        let mut held = Vec::new();
        if let Some(log) = &self.log {
            held.push(rise_log::lock(log)?);
        }
        held.push(rise_store::lock_snapshot(&self.out_snapshot)?);
        Ok(held)
    }
}

/// What a run does when the sealed state can no longer be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnError {
    /// End the run at once, without writing the state.
    #[default]
    Stop,
    /// Record it and go on: a verification run has to see everything that goes wrong.
    Continue,
}

impl OnError {
    /// Whether a cause ends the run: the one place `--on-error` is read.
    pub const fn stops(self) -> bool {
        matches!(self, Self::Stop)
    }
}

/// Sealed blocks between two writes of the sealed state to `RunPaths::out_snapshot` unless the caller says otherwise.
pub const DEFAULT_SNAPSHOT_EVERY: u64 = 600;

/// Sealed blocks between two full sets written beside a feed's ring ([`RunOptions::feed_full_every`]) unless the caller
/// says otherwise: about as many seconds, on a chain that makes about a block a second.
pub const DEFAULT_FEED_FULL_EVERY: u64 = 10;

/// Messages the pending side may send ahead of the sealed side before it waits ([`RunOptions::sealed_queue`]) unless
/// the caller says otherwise: sealed blocks, mostly.
pub const DEFAULT_SEALED_QUEUE: usize = 1_024;

/// How a run behaves.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// The chain the sealed endpoint serves. A snapshot of another chain is refused.
    pub chain_id: u64,
    /// What a cause that makes the sealed state untrustworthy does.
    pub on_error: OnError,
    /// Sealed blocks between two writes of the sealed state to `RunPaths::out_snapshot` while the run
    /// goes on. 0 writes it at the end only.
    pub snapshot_every: u64,
    /// Sealed blocks between two history snapshots, written at every block whose number is a multiple of
    /// it, to the event log directory. 0, or no log directory, writes none.
    pub history_every: u64,
    /// With a feed (`Host::feed`), sealed blocks between two full sets written beside its ring, for readers
    /// that start late. 0 writes none.
    pub feed_full_every: u64,
    /// How often the next sealed block is asked for while the node does not have it yet.
    pub poll: Duration,
    /// Messages the pending side may send ahead of the sealed side, sealed blocks mostly; when that many
    /// wait, it waits. At least 1: a run with 0 is refused.
    pub sealed_queue: usize,
    /// Runs the pending side on a thread of its own with a runtime of its own, instead of beside the sealed
    /// side on the run's task: the sealed side's work then never runs between two shreds.
    pub pending_thread: bool,
}

/// What a run saw: the engine's figures, the dapp's (`R`, flattened into the same JSON object and read through
/// `Deref`, as the engine's are), and the host's.
#[derive(Debug, Default, Serialize)]
pub struct RunReport<R> {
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
    /// The orderer's counters. When the run ended itself, they may count blocks past `stopped_on`.
    #[serde(flatten)]
    pub stats: Stats,
    /// Discontinuities the shred stream reported.
    pub stream_gaps: u64,
    /// Shreds that arrived after their block had sealed.
    pub late_shreds: u64,
    /// Of those, the shreds of a block that had rolled back: pending lost the block for want of them.
    pub shreds_after_rollback: u64,
    /// Reducer errors of the sealed side.
    pub reducer_errors: u64,
    /// Reducer errors of the pending side: transactions a shred carried and pending could not apply.
    /// One that the sealed block also carries is counted in `reducer_errors` as well.
    pub pending_errors: u64,
    /// Why the run ended itself. `None` when it ran until it was told to stop.
    pub stopped_on: Option<Stopped>,
    /// The block and transaction index of the first cause the run went on past (`OnError::Continue`). The
    /// sealed state is condemned from there and no snapshot was written from it: the run is not proved.
    pub condemned: Option<(u64, u32)>,
    /// Whether the pending state equalled the sealed state at the end, when everything pending held had
    /// sealed. When the run ended itself, pending may hold what it applied past `stopped_on`.
    pub states_equal: bool,
    /// Requests for a sealed block that were not answered in time.
    pub fetch_timeouts: u64,
    /// Requests for a sealed block that failed, timeouts included.
    pub fetch_errors: u64,
    /// The longest one sealed block took to arrive after it was first asked for, seconds.
    pub stalled_seconds_max: u64,
    /// The longest time without any shred, as seen when a sealed block arrived, seconds.
    pub stream_silent_seconds_max: u64,
    /// Whether the shred channel closed: the stream task ended.
    pub stream_closed: bool,
    /// Blocks applied from their receipts since the last one that sealed from shreds.
    pub receipts_since_shreds: u64,
    /// Blocks applied from their receipts after catch-up: the part of the run in which pending was not
    /// ahead. Compare with `blocks - catch_up_blocks`.
    pub receipts_after_catch_up: u64,
    /// Snapshots written while the run went on. The one at the end is not counted.
    pub snapshots_written: u64,
    /// Snapshot writes during the run that failed.
    pub snapshot_failures: u64,
    /// History snapshots written while the run went on.
    pub history_snapshots_written: u64,
    /// History snapshot writes that failed.
    pub history_snapshot_failures: u64,
    /// The blocks, first and last, that pending held and that had not sealed when the drain ended (its
    /// timeout, or a second signal). The snapshot is then of the sealed state before them.
    pub unsealed: Option<(u64, u64)>,
    /// What the event log writer did, when the run had one. Not part of [`RunReport::ok`]: a log that
    /// dropped blocks or failed leaves a gap for the backfill, and the indexer is as correct as before.
    pub log: Option<LogStats>,
    /// Where the time of the live path went.
    pub latency: LatencyReport,
    /// What the host of the plugins did, when the run had any; `monitor` in the JSON,
    /// where the report's readers look for it.
    #[serde(rename = "monitor")]
    pub host: Option<HostReport>,
    /// The copy of the sealed state handed to a periodic snapshot write, microseconds.
    pub snapshot_copy: Summary,
    /// The most messages that waited for the sealed side when the pending side sent one more: how far
    /// behind the sealed side got, in blocks mostly.
    pub sealed_backlog_max: u64,
    /// `(block, 0)` frames the stream saw again: `StreamStats::first_copies`. Left for the caller.
    pub first_copies: u64,
    /// Of those, the ones that differed from the copy they repeat. Left for the caller.
    pub first_copies_differing: u64,
    /// The dapp's own figures.
    #[serde(flatten)]
    pub dapp: R,
}

impl<R> Deref for RunReport<R> {
    type Target = R;

    fn deref(&self) -> &R {
        &self.dapp
    }
}

/// The report of a run of `D` under `G`.
pub type ReportOf<D, G> = RunReport<<G as Glue<D>>::Report>;

impl<R: Sound> RunReport<R> {
    /// Whether the run proved what it is for: nothing made the sealed state untrustworthy (a cause that
    /// stopped the run or that it went on past, whichever cause a dapp names, or a reducer error), no block
    /// left unsealed by the drain (`unsealed`), pending equal to sealed at the end, every plugin's output
    /// reached its consumer (the host is healthy), and catch-up finished, so that blocks were sealed from
    /// shreds, still were at the end, and were for at least half of the blocks after catch-up. A run stopped
    /// while still catching up applied receipts only.
    pub fn ok(&self) -> bool {
        self.stopped_on.is_none()
            && self.condemned.is_none()
            && self.reducer_errors == 0
            && self.dapp.sound()
            && self.unsealed.is_none()
            && self.states_equal
            && self.host.as_ref().is_none_or(HostReport::healthy)
            && stream_held(
                self.catch_up_blocks
                    .map(|catch_up| self.blocks.saturating_sub(catch_up)),
                self.receipts_since_shreds,
                self.receipts_after_catch_up,
            )
    }

    /// How the run ended: on a cause, with the drain unfinished, proved, or none of those.
    pub fn exit(&self) -> Exit {
        if self.stopped_on.is_some() {
            Exit::Cause
        } else if self.unsealed.is_some() {
            Exit::Unsealed
        } else if self.ok() {
            Exit::Proved
        } else {
            Exit::Unproven
        }
    }

    /// The process exit code, from [`Exit::code`].
    pub fn exit_code(&self) -> u8 {
        self.exit().code()
    }

    /// Takes what the follow loop counted. Its count of blocks is not taken: after a stop cause it holds
    /// blocks the sealed side never applied, and this report counts the sealed side's.
    pub(crate) fn take_followed(&mut self, followed: FollowReport) {
        self.stats = followed.stats;
        self.stream_gaps = followed.stream_gaps;
        self.late_shreds = followed.late_shreds;
        self.fetch_timeouts = followed.fetch_timeouts;
        self.fetch_errors = followed.fetch_errors;
        self.stalled_seconds_max = followed.stalled_seconds_max;
        self.stream_silent_seconds_max = followed.stream_silent_seconds_max;
        self.stream_closed = followed.stream_closed;
        self.receipts_since_shreds = followed.receipts_since_shreds;
        self.receipts_after_catch_up = followed.receipts_after_catch_up;
        self.shreds_after_rollback = followed.shreds_after_rollback;
        self.unsealed = followed.unsealed;
        self.latency = followed.latency;
    }
}
