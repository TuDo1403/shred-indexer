//! The index builder: a pass over the sealed segments the index lacks, made every so often, on a thread of its own
//! beside the run (`serve`) or by the `index` process. A pass that fails (or panics) is logged and counted and tried
//! again at the next pass: it cannot end the process.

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
    build::{BuildReport, build_index_with},
};
use tracing::{error, warn};

/// The index builder's thread, stopped by [`Builder::stop_within`].
#[derive(Debug)]
pub struct Builder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Starts the builder: every `idle`, one pass over the sealed segments of `log` that the index lacks. Until the writer
/// has opened the log ([`rise_log::is_log`]; one it cannot look at is let through, for the pass to say what the disk
/// said) there is nothing to index and the store is not opened: `Index::open` makes `<log>/index` and its parents,
/// which only `DataDir::is_empty`'s exemption tolerates in a data directory a start still calls empty.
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
            // What the passes keep: the store, and the listing of the log, which a pass refreshes and does not open
            // whole again.
            let (mut index, mut listing) = (None, None);
            while !flag.load(Ordering::Relaxed) {
                if openable(&log) {
                    pass(&log, &mut index, &mut listing, &flag, &service);
                }
                wait(idle, &flag);
            }
        })?;
    Ok(Builder {
        stop,
        thread: Some(thread),
    })
}

/// Whether the builder and the history service may open `log` now: the writer has opened it ([`rise_log::is_log`]). A
/// directory that cannot be looked at is not "no log yet", which would wait for ever without a word: it is let through,
/// and the open says what the disk said (a pass that fails is logged and counted, an open that fails is reported and
/// tried again at a growing wait).
pub(crate) fn openable(log: &Path) -> bool {
    rise_log::is_log(log).unwrap_or(true)
}

/// One pass over the sealed segments of `log` that the index lacks, counted through `service`: the pass and the block
/// the index covers, and a part of it that failed beside the event index (the inexact pass, or the newest anchor's
/// registry or its listing, since what it was to build is not built where it failed). The store and the listing are
/// what the passes keep (`None` opens them).
pub fn build_pass(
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
    // A rebuild's inexact pass can take an hour: the gauge follows it batch by batch. A coverage error here
    // is ignored, since the pass's own result reports failures.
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
    let report = build_index_with(index, log, stop, listing, &mut progress)?;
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
pub(crate) struct Panicked;

impl std::fmt::Display for Panicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the index builder panicked; `index --once` ends here, and a standing builder opens the index afresh at \
             its next pass",
        )
    }
}

impl std::error::Error for Panicked {}

/// Says that a pass failed, which both builders do with what [`catch_and_count`] returned: a panic at `error`, any
/// other failure at `warn`, and that the next pass tries again.
pub fn say_failed(error: &eyre::Report) {
    if error.is::<Panicked>() {
        error!(%error, "an index pass failed; trying again at the next one");
    } else {
        warn!(%error, "an index pass failed; trying again at the next one");
    }
}

/// Runs `work` as one pass and counts it as failed in `service` if it returns an error or panics. A panic is an error
/// of the pass too, and the store and the listing are opened afresh at the next one. What the two builders share, so
/// that neither keeps a copy of it.
pub fn catch_and_count<W>(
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

/// [`build_pass`], counted by [`catch_and_count`]: what `serve`'s builder thread and the `index` process both run, so
/// that `index_*` means the same in both.
pub fn counted_pass(
    log: &Path,
    index: &mut Option<Index>,
    listing: &mut Option<Reader>,
    stop: &AtomicBool,
    service: &Service,
) -> eyre::Result<BuildReport> {
    catch_and_count(index, listing, service, |index, listing| {
        build_pass(log, index, listing, stop, service)
    })
}

/// One pass, whatever it does: counted, said, never propagated.
fn pass(
    log: &Path,
    index: &mut Option<Index>,
    listing: &mut Option<Reader>,
    stop: &AtomicBool,
    service: &Service,
) {
    if let Err(error) = counted_pass(log, index, listing, stop, service) {
        say_failed(&error);
    }
}

/// Sleeps `idle`, in slices short enough to see `stop`.
pub fn wait(idle: Duration, stop: &AtomicBool) {
    let until = Instant::now() + idle;
    while !stop.load(Ordering::Relaxed) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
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
