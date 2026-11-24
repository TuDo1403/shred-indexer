use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    time::Duration,
};

use alloy::primitives::{Address, B256, U256};
use eyre::WrapErr;
use risex_config::{Emitters, Versions};
use risex_log::LogStats;
use risex_order::Stats;
use serde::Serialize;

use crate::{
    drive::{FollowReport, LatencyReport, STREAM_LOST_AFTER},
    latency::Summary,
    monitor::{MonitorOptions, MonitorReport},
};

/// Where a run reads and writes.
#[derive(Debug, Clone)]
pub struct RunPaths {
    /// Where the sealed state is written as a snapshot at the end.
    pub out_snapshot: PathBuf,
    /// Directory for `errors.jsonl` and `inexact.jsonl` of the sealed side.
    pub out: PathBuf,
    /// The event log directory, when the run keeps one: history snapshots are written there, and the stop
    /// when the run ends itself.
    pub log: Option<PathBuf>,
}

impl RunPaths {
    /// Takes the locks a run writes under: the log directory's (its open segment has one writer) and the
    /// snapshot's own (its temporary file is shared). Held until the result is dropped; a second run on the
    /// same files is refused, and a lock a dead process held is not one.
    pub fn lock(&self) -> eyre::Result<Vec<risex_store::FileLock>> {
        // The monitor opens its output here before the run writes anything: a first start must not fail on it.
        std::fs::create_dir_all(&self.out)
            .wrap_err_with(|| format!("creating {}", self.out.display()))?;
        let mut held = Vec::new();
        if let Some(log) = &self.log {
            held.push(risex_store::FileLock::acquire(&log.join("LOCK"))?);
        }
        let mut snapshot = self.out_snapshot.as_os_str().to_owned();
        snapshot.push(".lock");
        held.push(risex_store::FileLock::acquire(Path::new(&snapshot))?);
        Ok(held)
    }
}

/// What a run does when the sealed state can no longer be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum OnError {
    /// End the run at once, without writing the state.
    #[default]
    Stop,
    /// Record it and go on: a verification run has to see everything that goes wrong.
    Continue,
}

/// How a run behaves.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// The chain the sealed endpoint serves. A snapshot of another chain is refused.
    pub chain_id: u64,
    /// What a reducer error, an undecodable log or an unconfirmed grid does.
    pub on_error: OnError,
    /// Sealed blocks between two writes of the sealed state to `RunPaths::out_snapshot` while the run
    /// goes on. 0 writes it at the end only.
    pub snapshot_every: u64,
    /// Sealed blocks between two history snapshots, written at every block whose number is a multiple of
    /// it, to the event log directory. 0, or no log directory, writes none.
    pub history_every: u64,
    /// With a feed (`MonitorOptions::feed`), sealed blocks between two full sets written beside its ring, for
    /// readers that start late (`risex_feed::full`). 0 writes none.
    pub feed_full_every: u64,
    /// How often the next sealed block is asked for while the node does not have it yet.
    pub poll: Duration,
    /// The tracked contracts: a log of one of them that does not decode is an error.
    pub tracked: Emitters,
    /// The contract versions file: an `Upgraded` log of a tracked proxy to an implementation it does not list
    /// for that block stops the run, since the reducer may not know the events the new code emits.
    pub versions: Versions,
    /// Keeps the set of liquidatable accounts current on the pending state, when given.
    pub monitor: Option<MonitorOptions>,
    /// Messages the pending side may send ahead of the sealed side, sealed blocks mostly; when that many
    /// wait, it waits. At least 1: a run with 0 is refused.
    pub sealed_queue: usize,
    /// Runs the pending side on a thread of its own with a runtime of its own, instead of beside the sealed
    /// side on the run's task: the sealed side's work then never runs between two shreds.
    pub pending_thread: bool,
    /// The storage layout files: with them a mark the reducer raises is set from the storage words of its
    /// shred or block (see [`crate::exact`]). Without them marks stay as the reducer leaves them.
    pub exact: Option<ExactFiles>,
}

/// The layout files a run places storage slots with.
#[derive(Debug, Clone)]
pub struct ExactFiles {
    /// The storage roots (`audit/roots.toml`).
    pub roots: PathBuf,
    /// The storage layout (`audit/layout/layout.json`).
    pub layout: PathBuf,
}

/// The one chain read a run makes besides blocks.
pub trait BookConfigs {
    /// `(step size, step price)` the order book stores for the perps `market`, at the block with hash
    /// `block` (`getBookConfig`).
    fn book_config(
        &self,
        market: u16,
        block: B256,
    ) -> impl Future<Output = eyre::Result<(u64, u64)>> + Send;

    /// The word of `slot` in `contract` at the end of the block with hash `block` (`eth_getStorageAt`). An
    /// endpoint that cannot say reads none: the marks of the sealed state are then left as they are.
    fn storage_word(
        &self,
        contract: Address,
        slot: U256,
        block: B256,
    ) -> impl Future<Output = eyre::Result<U256>> + Send {
        let _ = (contract, slot, block);
        async { Err(eyre::eyre!("this endpoint reads no storage")) }
    }
}

/// Why a run ended itself: what made the sealed state untrustworthy, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stopped {
    /// The sealed block.
    pub block: u64,
    /// Position of the transaction in it.
    pub tx_index: u32,
    /// The transaction.
    pub tx_hash: B256,
    /// The reducer error, the log that did not decode, or the grid that was not confirmed.
    pub cause: String,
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
    /// Marks of the pending state set from the storage words of their shreds, and marks that stayed.
    pub exact_patched: u64,
    /// See `exact_patched`.
    pub exact_unpatched: u64,
    /// Of `exact_patched`, the gaps restored from what the state held before the mark: the shred did not list
    /// their word.
    pub exact_from_prior: u64,
    /// The same for the sealed state, whose marks are settled from the node's storage at their block.
    pub sealed_exact_patched: u64,
    /// See `sealed_exact_patched`.
    pub sealed_exact_unpatched: u64,
    /// Logs of tracked contracts, in sealed blocks, that did not decode.
    pub undecodable: u64,
    /// Markets opened during the run whose grid the order book did not confirm.
    pub unconfirmed_grids: u64,
    /// Why the run ended itself. `None` when it ran until it was told to stop.
    pub stopped_on: Option<Stopped>,
    /// Positions the sealed side reported as not exact, by reason.
    pub inexact: BTreeMap<String, u64>,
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
    /// What the liquidatable monitor did, when the run had one.
    pub monitor: Option<MonitorReport>,
    /// The copy of the sealed state handed to a periodic snapshot write, microseconds.
    pub snapshot_copy: Summary,
    /// The most messages that waited for the sealed side when the pending side sent one more: how far
    /// behind the sealed side got, in blocks mostly.
    pub sealed_backlog_max: u64,
    /// `(block, 0)` frames the stream saw again: `StreamStats::first_copies`. Left for the caller.
    pub first_copies: u64,
    /// Of those, the ones that differed from the copy they repeat. Left for the caller.
    pub first_copies_differing: u64,
}

impl RunReport {
    /// Whether the run proved what it is for: nothing made the sealed state untrustworthy, pending equal
    /// to sealed at the end, and catch-up finished, so that blocks were sealed from shreds, still were
    /// at the end, and were for at least half of the blocks after catch-up. A run stopped while still
    /// catching up applied receipts only.
    pub const fn ok(&self) -> bool {
        let Some(catch_up) = self.catch_up_blocks else {
            return false;
        };
        self.stopped_on.is_none()
            && self.reducer_errors == 0
            && self.undecodable == 0
            && self.unconfirmed_grids == 0
            && self.unsealed.is_none()
            && self.states_equal
            && match &self.monitor {
                Some(monitor) => monitor.healthy(),
                None => true,
            }
            && self.receipts_since_shreds < STREAM_LOST_AFTER
            && self.receipts_after_catch_up * 2 <= self.blocks.saturating_sub(catch_up)
    }

    /// The process exit code: 0 when [`Self::ok`]; 2 when the run ended itself and wrote no state; 3
    /// when the drain did not finish, so the state written is of the last sealed block and pending held
    /// more; 1 otherwise.
    pub const fn exit_code(&self) -> u8 {
        if self.stopped_on.is_some() {
            2
        } else if self.unsealed.is_some() {
            3
        } else if self.ok() {
            0
        } else {
            1
        }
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
