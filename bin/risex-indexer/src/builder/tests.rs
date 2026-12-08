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
    work: impl FnMut(&mut Option<Index>, &mut Option<Reader>) -> Result<BuildReport, IndexError> + Send,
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
