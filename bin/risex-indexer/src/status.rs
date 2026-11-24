//! What a run knows about itself, readable from another task while it goes on (see [`Status`]).
//!
//! Nothing here runs per shred, per transaction or per seal. The counters other tasks already share
//! (the stream's, the monitor's, the sealed side's progress) are read when someone asks. What only the
//! pending thread owns is copied once, at its status tick, into a [`Ticked`] that replaces the last one.

use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use rise_log::LogStats;
use rise_source::shred::StreamStats;
use risex_state::state::State;

use rise_engine::progress::Progress;

use crate::{drive::DriveTick, monitor::Live};

/// What the verdict tolerates before it says unhealthy.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// No shred for this long while sealed blocks arrive from their receipts.
    pub shred_silence: Duration,
    /// The pending thread has not made its copy for this long: it is stuck.
    pub tick_stall: Duration,
    /// The sealed side has taken no block for this long while shreds keep arriving: its node answers "not yet"
    /// or hangs.
    pub sealed_stall: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            shred_silence: Duration::from_secs(30),
            tick_stall: Duration::from_secs(30),
            sealed_stall: Duration::from_secs(60),
        }
    }
}

/// What a health check says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// Following the chain.
    Ok,
    /// Catching up from the snapshot, which is not a fault: still healthy. `behind` is how many blocks the
    /// sealed side lags pending, when that is known.
    Starting {
        /// Blocks between the sealed side and the block pending is in.
        behind: u64,
    },
    /// What is wrong, one reason per entry.
    Unhealthy(Vec<&'static str>),
}

/// What the pending thread copies at its status tick: the loop's own figures (`drive`) and what the pending
/// side owns besides.
#[derive(Debug, Clone)]
pub struct Ticked {
    /// When the copy was made.
    pub at: Instant,
    /// The loop's figures.
    pub drive: DriveTick,
    /// Messages waiting for the sealed side now, and the most that ever waited.
    pub sealed_backlog: usize,
    /// The most that ever waited.
    pub sealed_backlog_max: u64,
    /// Transactions a shred carried that pending could not apply.
    pub pending_errors: u64,
    /// Markets the state holds, and those among them with no usable mark.
    pub markets: u32,
    /// Of those, markets with no usable mark.
    pub markets_without_mark: u32,
    /// The monitor shard whose thread ended, if one did.
    pub monitor_dead: Option<usize>,
}

/// Counters the sealed side keeps for the readers: only it writes them.
#[derive(Debug, Default)]
pub struct SealedCounters {
    /// Periodic snapshot writes that ended in error.
    pub snapshot_failures: AtomicU64,
    /// Accounts whose margin balance is below zero (`below_zero`), and with a verdict that is `Unknown`, in the last state the
    /// periodic snapshot copied; and the block that state is of, 0 until the first copy is checked.
    pub negative_equity: AtomicU64,
    /// Accounts whose verdict is unknown in the last checked state.
    pub unknown: AtomicU64,
    /// The block they were counted at.
    pub checked_block: AtomicU64,
    /// Full sets written beside the feed's ring, writes skipped because the one before still ran, writes that
    /// failed, and the block of the last one written (0 before the first).
    pub feed_full_written: AtomicU64,
    /// See [`SealedCounters::feed_full_written`].
    pub feed_full_skipped: AtomicU64,
    /// See [`SealedCounters::feed_full_written`].
    pub feed_full_failures: AtomicU64,
    /// See [`SealedCounters::feed_full_written`].
    pub feed_full_block: AtomicU64,
}

/// A run's figures, readable from another task. Built from handles already shared and one copy the pending
/// thread makes at its status tick.
#[derive(Debug)]
pub struct Status {
    started: Instant,
    stream: Arc<StreamStats>,
    progress: OnceLock<Arc<Progress>>,
    live: OnceLock<Arc<Live>>,
    log: Mutex<Option<LogStats>>,
    /// Replaced at the tick. A reader holds the lock only to clone the pointer; the tick does not wait for it
    /// (see [`Status::tick`]).
    ticked: Mutex<Option<Arc<Ticked>>>,
    pub(crate) sealed: SealedCounters,
}

/// Everything [`Status::read`] returns, as plain values.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// Seconds since the status was made.
    pub uptime_secs: u64,
    /// The last copy the pending thread made, and how long ago; `None` before the first.
    pub ticked: Option<Arc<Ticked>>,
    /// How long ago the last copy was made.
    pub ticked_age: Option<Duration>,
    /// Stream frames that were not shreds.
    pub malformed: u64,
    /// Stream frames carrying a JSON-RPC error.
    pub rpc_errors: u64,
    /// Repeated first shreds.
    pub first_copies: u64,
    /// Of those, the ones that differ from their copy.
    pub first_copies_differing: u64,
    /// Bytes on the current stream connection; reset at connect.
    pub connection_bytes: u64,
    /// The last block whose causes passed.
    pub cleared: u64,
    /// Where the run was stopped on a cause, and the first cause it went on past.
    pub stopped: Option<(u64, u32)>,
    /// The first cause the run went on past.
    pub condemned: Option<(u64, u32)>,
    /// Monitor messages dropped, consumer queue full.
    pub queue_overflows: u64,
    /// Monitor updates dropped, shard queue full.
    pub shard_overflows: u64,
    /// Shards rebuilt after falling behind.
    pub shard_resets: u64,
    /// Times the monitor state became suspect.
    pub suspect_periods: u64,
    /// Frames and words written to the feed, and updates it could not carry; 0 without a feed.
    pub feed_frames: u64,
    /// See [`Snapshot::feed_frames`].
    pub feed_words: u64,
    /// See [`Snapshot::feed_frames`].
    pub feed_lost: u64,
    /// The event log's counters; `None` when the run has no log.
    pub log: Option<LogStats>,
    /// Periodic snapshot writes that failed.
    pub snapshot_failures: u64,
    /// Accounts whose margin balance is below zero in the last checked state.
    pub negative_equity: u64,
    /// Accounts whose verdict is unknown in the last checked state.
    pub unknown: u64,
    /// The block the two above were counted at; 0 while no state was checked yet.
    pub checked_block: u64,
    /// Full sets written beside the feed's ring; 0 without a feed.
    pub feed_full_written: u64,
    /// Full-set writes skipped because the one before was still running.
    pub feed_full_skipped: u64,
    /// Full-set writes that failed.
    pub feed_full_failures: u64,
    /// The block of the last full set written; 0 before the first.
    pub feed_full_block: u64,
    /// What `serve` adds; zero for a `run`.
    pub service: ServiceFigures,
}

/// What `serve`'s loop and its companion threads know, as plain values (see `service::Service`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServiceFigures {
    /// 1 while the chain's state is being imported.
    pub importing: u64,
    /// 1 while the service is parked: running nothing, waiting to be told to stop.
    pub parked: u64,
    /// Imports this process made after a stop on a cause.
    pub reimports: u64,
    /// Passes the index builder finished, and passes that failed.
    pub index_passes: u64,
    /// See [`ServiceFigures::index_passes`].
    pub index_failures: u64,
    /// The highest block the index covers; 0 before the first pass.
    pub index_covered_block: u64,
}

/// The markets `state` holds and those among them with no mark at the state's time: a feed older than its
/// maximum age, or never seeded. A loop over tens of markets, made at the tick.
pub fn marks(state: &State) -> (u32, u32) {
    let (mut markets, mut without) = (0, 0);
    for (id, _) in state.markets() {
        markets += 1;
        without += u32::from(state.prices(id).is_none());
    }
    (markets, without)
}

/// Whether the account owes more than it holds: its Cross balance, or an Isolated position's own balance, is
/// below zero. Settled collateral alone is not the test: it is below zero for a healthy account whose open
/// positions' unsettled value covers it. `None` when the balances are unknown.
pub fn below_zero(view: &risex_views::AccountView) -> Option<bool> {
    let balances = view.balances?;
    Some(
        balances.cross_balance.is_negative()
            || view
                .markets
                .iter()
                .any(|leg| leg.isolated.is_some_and(|own| own.balance.is_negative())),
    )
}

/// Accounts of `state` that are [`below_zero`], and accounts whose risk facts are unknown.
/// One pass over every account (`risex_views::sweep`): it runs where a copy of the state is already being
/// written, never on either loop.
pub fn check_accounts(state: &State) -> (u64, u64) {
    let (mut negative, mut unknown) = (0, 0);
    for view in risex_views::sweep(state) {
        match below_zero(&view) {
            Some(below) => negative += u64::from(below),
            None => unknown += 1,
        }
    }
    (negative, unknown)
}

impl SealedCounters {
    /// Leaves the result of [`check_accounts`] on `state` as of `block`.
    pub(crate) fn checked(&self, state: &State, block: u64) {
        let (negative, unknown) = check_accounts(state);
        self.negative_equity.store(negative, Relaxed);
        self.unknown.store(unknown, Relaxed);
        self.checked_block.store(block, Relaxed);
    }
}

impl Snapshot {
    /// The verdict. The reasons that hold at any time (stopped, condemned, a dead shard, a failed log) are
    /// checked always. The rest need a run that has left catch-up (its first seal from shreds): until then
    /// the run is `Starting`, which is healthy, so an old snapshot is not an alarm. A stuck pending thread is
    /// judged by its copy's age only after that: the loop may not reach its tick while every block it asks for
    /// is ready. Silence of the stream and a standing sealed side are judged from the first tick.
    pub fn health(&self, limits: &Limits) -> Health {
        let mut why = Vec::new();
        if self.stopped.is_some() {
            why.push("the run stopped on a cause");
        }
        if self.condemned.is_some() {
            why.push("the run went on past a cause: its state is condemned");
        }
        if self.log.is_some_and(|log| log.failed) {
            why.push("the event log failed");
        }
        let ticked = self.ticked.as_deref();
        if ticked.is_some_and(|t| t.monitor_dead.is_some()) {
            why.push("a monitor shard is dead");
        }
        // Shreds are taken whether or not they are of a block the run applies yet, so silence is a fault from the
        // start: a stream that never delivers must not read as a start that never ends.
        if let Some(t) = ticked {
            let silent = t.drive.seconds_since_shred;
            if silent > limits.shred_silence.as_secs() && t.drive.receipts_since_shreds > 0 {
                why.push("no shred while sealed blocks advance");
            }
            // A halted chain stops the shreds too: only a sealed side that stands still while they arrive is stuck.
            if t.drive.seconds_since_sealed > limits.sealed_stall.as_secs()
                && silent < limits.shred_silence.as_secs()
            {
                why.push("the sealed side has not advanced while shreds arrive");
            }
        }
        let live = ticked.filter(|t| t.drive.orderer.seals_from_shreds > 0);
        if live.is_some() && self.ticked_age.is_some_and(|age| age > limits.tick_stall) {
            why.push("the pending thread has not ticked: it is stuck");
        }
        if !why.is_empty() {
            Health::Unhealthy(why)
        } else if live.is_none() {
            let behind = ticked.map_or(0, |t| {
                t.drive.pending_tip.saturating_sub(t.drive.next_sealed)
            });
            Health::Starting { behind }
        } else {
            Health::Ok
        }
    }
}

impl Status {
    /// A status for a run whose stream counts into `stream`.
    pub fn new(stream: Arc<StreamStats>) -> Self {
        Self {
            started: Instant::now(),
            stream,
            progress: OnceLock::new(),
            live: OnceLock::new(),
            log: Mutex::new(None),
            ticked: Mutex::new(None),
            sealed: SealedCounters::default(),
        }
    }

    /// The handles a run creates after the status does: the sealed side's progress and the monitor's counters.
    /// The first call wins.
    pub(crate) fn attach(&self, progress: Arc<Progress>, live: Option<Arc<Live>>) {
        let _ = self.progress.set(progress);
        if let Some(live) = live {
            let _ = self.live.set(live);
        }
    }

    /// The event log's counters as they stand.
    pub(crate) fn set_log(&self, stats: LogStats) {
        if let Ok(mut log) = self.log.lock() {
            *log = Some(stats);
        }
    }

    /// Replaces the pending side's copy. Never waits: the copy is built before the lock is tried, and if a
    /// reader holds it this tick is skipped; the next one, seconds later, replaces what the reader saw.
    /// A reader holds the lock for a pointer clone, so a skip is rare, and the pending thread is never held.
    pub fn tick(&self, ticked: Ticked) {
        let ticked = Arc::new(ticked);
        if let Ok(mut slot) = self.ticked.try_lock() {
            *slot = Some(ticked);
        }
    }

    /// The figures now.
    pub fn read(&self) -> Snapshot {
        let ticked = self.ticked.lock().ok().and_then(|slot| slot.clone());
        let live = self.live.get();
        let load = |live: Option<&Arc<Live>>, field: fn(&Live) -> &AtomicU64| {
            live.map_or(0, |live| field(live).load(Relaxed))
        };
        let cause = |cause: fn(&Progress) -> Option<(u64, u32)>| {
            self.progress.get().and_then(|progress| cause(progress))
        };
        Snapshot {
            uptime_secs: self.started.elapsed().as_secs(),
            ticked_age: ticked.as_ref().map(|t| t.at.elapsed()),
            ticked,
            malformed: self.stream.malformed.load(Relaxed),
            rpc_errors: self.stream.rpc_errors.load(Relaxed),
            first_copies: self.stream.first_copies.load(Relaxed),
            first_copies_differing: self.stream.first_copies_differing.load(Relaxed),
            connection_bytes: self.stream.connection_bytes.load(Relaxed),
            cleared: self.progress.get().map_or(0, |p| p.cleared()),
            stopped: cause(Progress::stopped),
            condemned: cause(Progress::condemned),
            queue_overflows: load(live, |l| &l.queue_overflows),
            shard_overflows: load(live, |l| &l.shard_overflows),
            shard_resets: load(live, |l| &l.shard_resets),
            suspect_periods: load(live, |l| &l.suspect_periods),
            feed_frames: load(live, |l| &l.feed_frames),
            feed_words: load(live, |l| &l.feed_words),
            feed_lost: load(live, |l| &l.feed_lost),
            log: self.log.lock().ok().and_then(|log| *log),
            snapshot_failures: self.sealed.snapshot_failures.load(Relaxed),
            feed_full_written: self.sealed.feed_full_written.load(Relaxed),
            feed_full_skipped: self.sealed.feed_full_skipped.load(Relaxed),
            feed_full_failures: self.sealed.feed_full_failures.load(Relaxed),
            feed_full_block: self.sealed.feed_full_block.load(Relaxed),
            service: ServiceFigures::default(),
            negative_equity: self.sealed.negative_equity.load(Relaxed),
            unknown: self.sealed.unknown.load(Relaxed),
            checked_block: self.sealed.checked_block.load(Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::latency::Histogram;

    fn ticked(blocks: u64) -> Ticked {
        Ticked {
            at: Instant::now(),
            drive: DriveTick {
                blocks,
                pending_tip: 0,
                next_sealed: 0,
                orderer: rise_order::Stats::default(),
                stream_gaps: 0,
                seconds_since_shred: 0,
                receipts_since_shreds: 0,
                applied: Histogram::default(),
                fetch_timeouts: 0,
                fetch_errors: 0,
                stalled_seconds_max: 0,
                seconds_since_sealed: 0,
            },
            sealed_backlog: 0,
            sealed_backlog_max: 0,
            pending_errors: 0,
            markets: 0,
            markets_without_mark: 0,
            monitor_dead: None,
        }
    }

    /// Review Focus 2: a reader that holds the lock for a second does not hold the pending thread's tick.
    #[test]
    fn a_tick_does_not_wait_for_a_reader() {
        let status = Arc::new(Status::new(Arc::default()));
        status.tick(ticked(1));
        let (held, release) = std::sync::mpsc::channel();
        let reader = {
            let status = Arc::clone(&status);
            std::thread::spawn(move || {
                let _slot = status.ticked.lock().unwrap();
                held.send(()).unwrap();
                std::thread::sleep(Duration::from_secs(1));
            })
        };
        release.recv().unwrap();
        let began = Instant::now();
        status.tick(ticked(2));
        assert!(
            began.elapsed() < Duration::from_millis(50),
            "{:?}",
            began.elapsed()
        );
        reader.join().unwrap();
        // The skipped tick left the last copy standing; the next one replaces it.
        assert_eq!(status.read().ticked.unwrap().drive.blocks, 1);
        status.tick(ticked(3));
        assert_eq!(status.read().ticked.unwrap().drive.blocks, 3);
    }

    #[test]
    fn nothing_is_known_before_the_first_tick() {
        let snapshot = Status::new(Arc::default()).read();
        assert!(snapshot.ticked.is_none() && snapshot.ticked_age.is_none());
        assert_eq!(
            (snapshot.cleared, snapshot.stopped, snapshot.log),
            (0, None, None)
        );
    }
}
