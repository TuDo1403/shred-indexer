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

/// Sleeps `idle`, in slices short enough to see `stop`, which it returns at once when it is set. An `idle` that ends
/// past what the clock can count is an error, where `Instant + Duration` would panic, even when `stop` is set: the
/// deadline is computed first. This owns its limit, and a bound on the setting that gives `idle` is input validation.
pub(crate) fn wait(idle: Duration, stop: &AtomicBool) -> eyre::Result<()> {
    let until = Instant::now()
        .checked_add(idle)
        .ok_or_else(|| eyre::eyre!("an idle of {idle:?} ends past what the clock can count"))?;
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
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::atomic::AtomicU32;

    use rise_log::SEGMENTS_DIR;

    use super::*;

    /// A pass that panics comes back as the panic, which is what the builder says at `error`; one that fails does not.
    #[test]
    fn a_panicked_pass_is_told_from_a_failed_one() {
        let service = Service::default();
        let (mut index, mut listing) = (None, None);
        let panicked = catch_and_count(&mut index, &mut listing, &service, |_, _| {
            panic!("a defect")
        });
        let panicked = panicked.unwrap_err();
        assert!(panicked.is::<Panicked>());
        // `index --once` returns it as its own error and ends: it says what comes next in each mode.
        let said = panicked.to_string();
        assert!(
            said.contains("--once") && said.contains("next pass"),
            "{said}"
        );
        let failed = catch_and_count(&mut index, &mut listing, &service, |_, _| {
            Err(IndexError::Anchor("a failure".into()))
        });
        assert!(!failed.unwrap_err().is::<Panicked>());
        assert_eq!(service.figures().index_failures, 2);
    }

    /// An idle the clock cannot count is the wait's own error, not a panic: the standing loop ends with it after its
    /// first pass, and a wait that is told to stop returns at once whatever idle the clock can count (past it, even a
    /// stop leaves the error).
    #[test]
    fn an_idle_past_the_clock_is_an_error_and_a_stop_ends_any_wait() {
        let (stop, service) = (AtomicBool::new(false), Service::default());
        let said = wait(Duration::MAX, &stop).unwrap_err().to_string();
        assert!(said.contains("past what the clock can count"), "{said}");
        let log = a_log();
        let work = |_: &mut Option<Index>, _: &mut Option<Reader>| Ok(BuildReport::default());
        let ended = run_passes(log.path(), false, Duration::MAX, &stop, &service, work);
        assert_eq!(ended.unwrap_err().to_string(), said);
        stop.store(true, Ordering::Relaxed);
        let began = Instant::now();
        wait(Duration::from_secs(3600), &stop).unwrap();
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    /// A directory the writer has opened, as `openable` sees one.
    fn a_log() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(SEGMENTS_DIR)).unwrap();
        dir
    }

    /// Waits for `done`, for at most 20 s: a loop that never got there fails the test and does not hang it.
    fn until(done: impl Fn() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(20);
        while !done() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    /// Runs `run_passes` standing over `log` on a thread, each pass made by `work`, until `done` is true; then stops it
    /// and returns what it returned. A loop that ended early, or never got there, fails with a message.
    fn standing(
        log: &Path,
        idle: Duration,
        service: &Service,
        work: impl FnMut(&mut Option<Index>, &mut Option<Reader>) -> Result<BuildReport, IndexError>
        + Send,
        done: impl Fn() -> bool,
    ) -> eyre::Result<BuildReport> {
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let builder = scope.spawn(|| run_passes(log, false, idle, &stop, service, work));
            let reached = until(|| done() || builder.is_finished()) && done();
            stop.store(true, Ordering::Relaxed);
            let report = builder.join().unwrap();
            assert!(
                reached,
                "the standing builder did not get there, or ended early"
            );
            report
        })
    }

    /// A store that cannot be opened (here `index` is a file) fails every pass. `--once` ends with the error, counted;
    /// the standing builder counts each and tries again, so that a failure that stands is two in a row and an alert
    /// can read it, where an exit would restart the process into it with its counters gone.
    #[test]
    fn a_failing_pass_ends_a_once_run_and_is_counted_and_retried_by_a_standing_builder() {
        let log = a_log();
        std::fs::write(log.path().join("index"), b"a file").unwrap();
        let (idle, still) = (Duration::from_millis(10), AtomicBool::new(false));
        let once = Service::default();
        assert!(passes(log.path(), true, idle, &still, &once).is_err());
        assert_eq!(once.figures().index_failures, 1);

        let service = Service::default();
        let report = standing(
            log.path(),
            idle,
            &service,
            |index, listing| build_pass(log.path(), index, listing, &still, &service),
            || service.figures().index_failures >= 2,
        );
        assert!(report.is_ok());
        assert_eq!(service.figures().index_passes, 0);
    }

    /// A pass that panics is a failed pass: counted, and the loop goes on to the next, as it does for every builder
    /// (the process that exits on it restarts into the same panic with its counters gone, and nothing moves).
    #[test]
    fn a_pass_that_panics_is_counted_and_the_standing_builder_goes_on() {
        let (service, calls) = (Service::default(), AtomicU32::new(0));
        let report = standing(
            a_log().path(),
            Duration::from_millis(10),
            &service,
            |_, _| {
                if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                    panic!("an overflow in a replay");
                }
                Ok(BuildReport::default())
            },
            || calls.load(Ordering::Relaxed) >= 2,
        );
        assert!(report.is_ok());
        assert_eq!(service.figures().index_failures, 1);
    }

    /// The report's `seconds` is the wall time of the whole run, idle included: the passes here take none, and the
    /// builder waits a second between them. Adding the passes' own seconds up reads 0.
    #[test]
    fn the_report_of_a_standing_builder_says_the_wall_time_idle_included() {
        let (service, calls) = (Service::default(), AtomicU32::new(0));
        let report = standing(
            a_log().path(),
            Duration::from_secs(1),
            &service,
            |_, _| {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(BuildReport::default())
            },
            || calls.load(Ordering::Relaxed) >= 2,
        );
        assert!(report.unwrap().seconds >= 1);
    }

    /// What the log said, as the test reads it.
    #[derive(Clone, Default)]
    struct Said(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Said {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Said {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// A standing builder makes nothing until the writer has opened the log: no pass, and not the store, which a pass
    /// over a directory that is no log would make, and keep (a mistyped `--log`, or an `index` process that starts
    /// before the run has imported). It says once that it waits, and once when the log is open and it makes its first
    /// pass: a `--log` that is never a log is then in the log, and not only in a series that does not move.
    #[test]
    fn a_standing_builder_makes_no_pass_and_no_store_until_the_log_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let (service, stop, said) = (Service::default(), AtomicBool::new(false), Said::default());
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer({
                let said = said.clone();
                move || said.clone()
            })
            .finish();
        let (early, waited, passed) = std::thread::scope(|scope| {
            let (log, service, stop) = (&log, &service, &stop);
            let builder = scope.spawn(move || {
                tracing::subscriber::with_default(subscriber, || {
                    passes(log, false, Duration::from_millis(10), stop, service)
                })
            });
            // The builder says it waits whenever its thread has got there, which a loaded host may delay: wait for the
            // line, and then for some thirty idles more, with the directory not even there. Only what the loop does
            // is asserted, not when its thread started.
            let waited = until(|| {
                said.text()
                    .contains("waiting for the writer to open the log")
            });
            std::thread::sleep(Duration::from_millis(300));
            let early = (service.figures().index_passes, log.exists(), said.text());
            std::fs::create_dir_all(log.join(SEGMENTS_DIR)).unwrap();
            let passed = until(|| service.figures().index_passes >= 1);
            stop.store(true, Ordering::Relaxed);
            builder.join().unwrap().unwrap();
            (early, waited, passed)
        });
        assert!(waited, "the builder never said it was waiting");
        assert_eq!(
            (early.0, early.1),
            (0, false),
            "a pass or the directory before the log was open"
        );
        let said = said.text();
        let count = |words: &str, text: &str| text.matches(words).count();
        assert_eq!(
            count("waiting for the writer to open the log", &early.2),
            1,
            "{said}"
        );
        assert_eq!(
            count("waiting for the writer to open the log", &said),
            1,
            "{said}"
        );
        assert_eq!(
            count("the writer has opened the log", &early.2),
            0,
            "{said}"
        );
        assert_eq!(count("the writer has opened the log", &said), 1, "{said}");
        assert!(passed, "no pass was made once the log was open");
        assert!(log.join(INDEX_DIR).is_dir());
    }
}
