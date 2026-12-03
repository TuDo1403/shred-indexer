//! The index builder: a pass over the sealed segments the index lacks, made every so often, on a thread of its own
//! beside the run (`serve`) or by the `index` process. A standing builder logs and counts a pass that fails (or
//! panics) and tries again at the next: a pass cannot end the process, and `index --once`, which makes the one pass,
//! ends with its error. Both run the one loop, [`passes`].

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use rise_engine::service::Service;
use rise_log::Reader;
use risex_index::{
    INDEX_DIR, Index, IndexError, Table,
    build::{BuildReport, index_pass},
};
use tracing::{error, info, warn};

pub use waiting::LONGEST_INTERVAL;
pub(crate) use waiting::openable;

/// The index builder's thread, stopped by [`Builder::stop_within`].
#[derive(Debug)]
pub struct Builder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Starts the builder on a thread of its own: [`passes`], standing, until [`Builder::stop_within`] or a drop stops it,
/// or until its idle is refused as past the clock's range (the thread then logs that and ends).
pub fn spawn_builder(
    log: PathBuf,
    idle: Duration,
    service: Arc<Service>,
) -> std::io::Result<Builder> {
    service.index_runs();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("index-builder".into())
        .spawn(move || {
            // A standing builder ends only when stopped, or when its idle is one the clock cannot count (`wait`), and
            // says each failed pass itself: what it returns is that one error.
            if let Err(error) = passes(&log, false, idle, &flag, &service) {
                error!(%error, "the index builder ended");
            }
        })?;
    Ok(Builder {
        stop,
        thread: Some(thread),
    })
}

/// The builder's loop, which `serve`'s thread and the `index` process both run: one pass with `once`, otherwise a pass
/// every `idle` until `stop`, each counted in `service` as `index_*`, a panic too. A pass that fails ends a `--once`
/// run with its error; a standing builder says it and tries again at the next pass, which is the failure an operator's
/// alert reads (an exit would restart the process into the same error with its counters gone). Returns what the
/// passes did together, with the wall time of all of them, idle included, as its `seconds`.
///
/// A standing builder makes no pass until the writer has opened the log (`openable`): there is nothing to index, and a
/// pass would only make `<log>/index` and its parents. A start that still calls the directory empty tolerates that only
/// by `DataDir::is_empty`'s exemption, and a mistyped `--log` would keep the tree. It says once that it waits, and once
/// when the log is open. `once` does not look: `index --once` has refused a directory that is no log
/// (`rise_log::require_log`) before it gets here.
pub fn passes(
    log: &Path,
    once: bool,
    idle: Duration,
    stop: &AtomicBool,
    service: &Service,
) -> eyre::Result<BuildReport> {
    run_passes(log, once, idle, stop, service, |index, listing| {
        build_pass(log, index, listing, stop, service)
    })
}

/// [`passes`] with the pass it makes given, which the tests make fail or panic.
fn run_passes<W>(
    log: &Path,
    once: bool,
    idle: Duration,
    stop: &AtomicBool,
    service: &Service,
    mut work: W,
) -> eyre::Result<BuildReport>
where
    W: FnMut(&mut Option<Index>, &mut Option<Reader>) -> Result<BuildReport, IndexError>,
{
    let started = Instant::now();
    // What the passes keep: the store, and the listing of the log, which a pass refreshes and does not open whole
    // again.
    let (mut index, mut listing, mut total) = (None, None, BuildReport::default());
    let mut waiting = false;
    while once || !stop.load(Ordering::Relaxed) {
        if !once && !openable(log) {
            // Said once: a `--log` that is never a log makes no pass, no store and no series that moves, so this
            // line is where it shows.
            if !waiting {
                info!(log = %log.display(), "the index builder is waiting for the writer to open the log");
                waiting = true;
            }
        } else {
            if waiting {
                info!(log = %log.display(), "the writer has opened the log: the index builder starts");
                waiting = false;
            }
            match catch_and_count(&mut index, &mut listing, service, &mut work) {
                Ok(report) => total.absorb(report),
                Err(error) if once => return Err(error),
                Err(error) => say_failed(&error),
            }
        }
        if once {
            break;
        }
        // Returns at once when `stop` is set, in the pass or in the wait.
        wait(idle, stop)?;
    }
    total.seconds = started.elapsed().as_secs();
    Ok(total)
}

/// One pass over the sealed segments of `log` that the index lacks, counted through `service`: the pass and the block
/// the index covers, and a part of it that failed beside the event index (the inexact pass, or the newest anchor's
/// registry or its listing, since what it was to build is not built where it failed). The store and the listing are
/// what the passes keep (`None` opens them).
fn build_pass(
    log: &Path,
    index: &mut Option<Index>,
    listing: &mut Option<Reader>,
    stop: &AtomicBool,
    service: &Service,
) -> Result<BuildReport, IndexError> {
    let index = match index {
        Some(index) => index,
        None => index.insert(Index::open(&log.join(INDEX_DIR))?),
    };
    // A rebuild can take an hour: the event pass calls this after each range it indexes and the inexact pass after
    // each batch it writes, so the gauge follows both. A coverage error here is ignored, since the pass's own result
    // reports failures.
    let mut progress = |index: &Index| {
        if let Some(&(_, last)) = index
            .coverage(Table::Txh)
            .ok()
            .as_ref()
            .and_then(|c| c.last())
        {
            service.index_progressed(last);
        }
    };
    let report = index_pass(index, log, stop, listing, &mut progress)?;
    let covered = index
        .coverage(Table::Txh)?
        .last()
        .map_or(0, |&(_, last)| last);
    service.index_passed(covered);
    if report.failed() {
        service.index_failed();
    }
    Ok(report)
}

/// A pass that panicked: [`say_failed`] says it at `error`, since a panic is a defect where a failed pass may be the
/// disk's.
#[derive(Debug)]
struct Panicked;

impl std::fmt::Display for Panicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the index builder panicked; `index --once` ends here, and a standing builder opens the index afresh at \
             its next pass",
        )
    }
}

impl std::error::Error for Panicked {}

/// Says that a pass failed, with what [`catch_and_count`] returned: a panic at `error`, any other failure at `warn`,
/// and that the next pass tries again.
fn say_failed(error: &eyre::Report) {
    if error.is::<Panicked>() {
        error!(%error, "an index pass failed; trying again at the next one");
    } else {
        warn!(%error, "an index pass failed; trying again at the next one");
    }
}

/// Runs `work` as one pass and counts it as failed in `service` if it returns an error or panics. A panic is an error
/// of the pass too, and the store and the listing are opened afresh at the next one.
fn catch_and_count<W>(
    index: &mut Option<Index>,
    listing: &mut Option<Reader>,
    service: &Service,
    work: W,
) -> eyre::Result<BuildReport>
where
    W: FnOnce(&mut Option<Index>, &mut Option<Reader>) -> Result<BuildReport, IndexError>,
{
    let result = catch_unwind(AssertUnwindSafe(|| work(&mut *index, &mut *listing)));
    let result = match result {
        Ok(result) => result.map_err(eyre::Report::new),
        Err(_) => {
            *index = None;
            *listing = None;
            Err(eyre::Report::new(Panicked))
        }
    };
    if result.is_err() {
        service.index_failed();
    }
    result
}

/// How long a standing builder waits between passes unless told otherwise: what `index --idle` and `serve`'s builder
/// both wait.
pub const IDLE: Duration = Duration::from_secs(60);

pub mod waiting {
    //! What the loops that wait share: the longest period a setting may name ([`LONGEST_INTERVAL`]), the sleep that
    //! sees a stop (`wait`) and whether the log is open to be waited for (`openable`). The builder (between passes)
    //! and the API's refresher (between reopenings) wait a period; the builder and the history service wait for the
    //! writer to open the log.

    use std::path::Path;

    /// The longest period a setting may name between two runs of its work, in seconds: a day. `index --idle`
    /// (between passes) and `api --refresh-secs` (between reopenings) both end at it: a builder or a refresher that
    /// leaves a day between runs is none anyone means, and their defaults are a minute and 2 s. It is input
    /// validation: `wait` refuses by itself a period that ends past the clock's range (`u64::MAX` seconds does;
    /// where the range ends is the platform's) as its own error, so this bound is not what keeps the process from a
    /// panic.
    pub const LONGEST_INTERVAL: u64 = 86_400;

    /// Whether the builder and the history service may open `log` now: the writer has opened it
    /// ([`rise_log::is_log`]). A directory that cannot be looked at is not "no log yet", which would wait for ever
    /// without a word: it is let through, and the open says what the disk said (a pass that fails is logged and
    /// counted, an open that fails is reported and tried again at a growing wait).
    pub(crate) fn openable(log: &Path) -> bool {
        rise_log::is_log(log).unwrap_or(true)
    }
}

/// Sleeps `period`, in slices short enough to see `stop`, which it returns at once when it is set. A `period` that ends
/// past what the clock can count is an error, where `Instant + Duration` would panic, even when `stop` is set: the
/// deadline is computed first. This owns its limit, and a bound on the setting that gives `period` is input validation.
pub(crate) fn wait(period: Duration, stop: &AtomicBool) -> eyre::Result<()> {
    let until = Instant::now()
        .checked_add(period)
        .ok_or_else(|| eyre::eyre!("a wait of {period:?} ends past what the clock can count"))?;
    while !stop.load(Ordering::Relaxed) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
    Ok(())
}

impl Builder {
    /// Asks the builder to stop (it looks between segments) and waits up to `limit` for its thread. A pass
    /// that is longer than that is left to the end of the process: the index is derived, and the next start
    /// builds what the pass did not.
    pub fn stop_within(mut self, limit: Duration) {
        self.stop.store(true, Ordering::Relaxed);
        let Some(thread) = self.thread.take() else {
            return;
        };
        let until = Instant::now() + limit;
        while !thread.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        if thread.is_finished() {
            let _ = thread.join();
        } else {
            warn!("the index builder is still in a pass: not waiting for it");
        }
    }
}

impl Drop for Builder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
