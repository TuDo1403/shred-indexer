//! What `serve` does at a start and after a stop on a cause: the decision table (every row, the budget at its
//! edge, a budget a previous process left in `recovery.json`), then real runs over the run tests' fixture:
//! an empty directory imports, a restart resumes, a planted cause parks and stays up, and with re-import on a
//! restart imports again and goes on.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alloy::primitives::{Address, B256};
use common::{
    POLL, RunReport, SNAPSHOT_HASH, START, VecSource, blocks, deposit, glue, imported_config,
    options, run_start, shreds, with_snapshot_block,
};
use rise_engine::{
    recovery::{Begin, Budget, Policy, begin},
    run::RunPaths,
    service::{CannotBegin, DataDir, Engine, Service, ServicePhase, counted, serve},
};
use rise_history::{Stop, record_stop};
use rise_source::{Block, BlockSource, SourceError};
use risex_dapp::{Risex, history::LABELS};
use risex_import::state::ImportReport;
use risex_index::INDEX_DIR;
use risex_indexer::glue::NodeReads;
use risex_indexer::{
    import::{ImportAt, Next, save_and_start},
    start::Start,
};
use risex_state::state::State;
use tokio::sync::Notify;
use tokio::sync::watch;

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn stop(block: u64) -> Stop {
    Stop {
        block,
        cause: "a reducer error".into(),
    }
}

const DAY: u64 = 86_400;
const OFF: Policy = Policy {
    reimport: false,
    per_day: 3,
};
const ON: Policy = Policy {
    reimport: true,
    per_day: 3,
};

/// Every row of the start table.
#[test]
fn the_start_decision_table() {
    let none = Budget::default();
    let now = at(10 * DAY);
    let s = [stop(150)];
    let many = [stop(150), stop(170), stop(180)];
    // (state found at, directory empty, stops, policy, budget) -> what begins
    #[allow(clippy::type_complexity)]
    let rows: Vec<(Option<u64>, bool, &[Stop], Policy, &Budget, Begin)> = vec![
        // Nothing on disk: import; anything on disk and no state: refuse, never import over it.
        (None, true, &[], OFF, &none, Begin::Import),
        (None, true, &[], ON, &none, Begin::Import),
        (None, false, &[], OFF, &none, Begin::Refuse),
        (None, false, &s, ON, &none, Begin::Refuse),
        // A state at or past every stop (or no stop): resume.
        (Some(100), false, &[], OFF, &none, Begin::Resume),
        (Some(149), false, &[], ON, &none, Begin::Resume),
        (Some(150), false, &s, OFF, &none, Begin::Resume),
        (Some(900), false, &s, ON, &none, Begin::Resume),
        // A state below a stop would replay into it: park, or re-import when allowed.
        (
            Some(149),
            false,
            &s,
            OFF,
            &none,
            Begin::Park { stop: stop(150) },
        ),
        (
            Some(149),
            false,
            &s,
            ON,
            &none,
            Begin::ReimportAfter { stop: stop(150) },
        ),
        // The stop that is replayed into is the first one above the state, not the last.
        (
            Some(160),
            false,
            &many,
            OFF,
            &none,
            Begin::Park { stop: stop(170) },
        ),
    ];
    for (found, empty, stops, policy, budget, want) in rows {
        assert_eq!(
            begin(found, empty, stops, policy, budget, now),
            want,
            "{found:?} {empty} {stops:?} {policy:?}"
        );
    }
}

/// The budget counts the imports of the last 24 hours: the third is allowed, the fourth is not, and the first
/// of them stops counting when it is 24 hours old.
#[test]
fn the_budget_at_its_edge() {
    let now = 10 * DAY;
    let spent = |n: usize| Budget::of((0..n).map(|i| now - 100 * i as u64).collect());
    let decide = |budget: &Budget, now: u64| begin(Some(1), false, &[stop(2)], ON, budget, at(now));
    assert_eq!(
        decide(&spent(2), now),
        Begin::ReimportAfter { stop: stop(2) }
    );
    assert_eq!(decide(&spent(3), now), Begin::Park { stop: stop(2) });
    // The oldest of three is exactly 24 hours old a day after it: it no longer counts.
    let three = Budget::of(vec![now - 300, now - 200, now - 100]);
    assert_eq!(
        decide(&three, now - 300 + DAY - 1),
        Begin::Park { stop: stop(2) }
    );
    assert_eq!(
        decide(&three, now - 300 + DAY),
        Begin::ReimportAfter { stop: stop(2) }
    );
    // A budget of none never allows one.
    let never = Policy {
        reimport: true,
        per_day: 0,
    };
    assert_eq!(
        begin(
            Some(1),
            false,
            &[stop(2)],
            never,
            &Budget::default(),
            at(now)
        ),
        Begin::Park { stop: stop(2) }
    );
}

/// The budget lives in the data directory: a process that starts after another one spent it finds it spent,
/// and a file that does not parse is an error, not an empty budget.
#[test]
fn the_budget_survives_the_process_and_a_damaged_file_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("recovery.json");
    assert_eq!(Budget::load(&file).unwrap(), Budget::default());
    let mut budget = Budget::default();
    for secs in [100, 200, 300] {
        budget.record(&file, at(secs)).unwrap();
    }
    let reloaded = Budget::load(&file).unwrap();
    assert_eq!(reloaded, Budget::of(vec![100, 200, 300]));
    assert_eq!(
        begin(Some(1), false, &[stop(2)], ON, &reloaded, at(400)),
        Begin::Park { stop: stop(2) }
    );
    std::fs::write(&file, "{ not json").unwrap();
    assert!(Budget::load(&file).is_err());
}

struct NoGrids;

impl NodeReads for NoGrids {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no market was opened"))
    }
}

/// A source that tells `past` when it is asked for a block it does not have: by then the run has sealed every block
/// before it.
struct Caught {
    inner: VecSource,
    past: Arc<Notify>,
}

impl BlockSource for Caught {
    async fn block(&mut self, number: u64) -> Result<rise_source::Block, SourceError> {
        let block = self.inner.block(number).await;
        if block.is_err() {
            self.past.notify_one();
        }
        block
    }
}

/// An engine over the run tests' fixture: the import writes a state at `import_at` as the real one writes the
/// chain's, and the run is the real `run` over `blocks`, served after [`POLL`], until the process is told to
/// stop when the run has sealed all it was given (a run that ends on a cause on its own is not told).
struct Fixture {
    data: DataDir,
    blocks: Vec<Block>,
    /// The block and hash each import in turn is at; the last one repeats.
    import_at: Vec<(u64, B256)>,
    imports: Arc<Mutex<Vec<u64>>>,
    runs: Arc<Mutex<Vec<u64>>>,
    /// What the event log's writer did in each run.
    logs: Arc<Mutex<Vec<Option<rise_log::LogStats>>>>,
    /// Told to stop after this many runs have ended: a test that parks does not send the signal itself.
    signal: watch::Sender<u32>,
    /// The service the loop reports to, and the phases it was in when each import began.
    service: Arc<Service>,
    phases: Arc<Mutex<Vec<ServicePhase>>>,
    /// Why the engine refuses every state found on disk, as an engine whose config is not the one the state was
    /// imported under does; `None` accepts them all.
    unfit: Option<&'static str>,
}

impl Engine for Fixture {
    type Dapp = Risex;
    type Report = RunReport;

    fn history_labels(&self) -> &'static [&'static str] {
        LABELS
    }

    fn derived_dir(&self) -> &str {
        INDEX_DIR
    }

    fn fits(&self) -> impl Fn(&State) -> Result<(), String> + Send + 'static {
        let unfit = self.unfit;
        move |_| unfit.map_or(Ok(()), |why| Err(why.into()))
    }

    async fn import(&mut self) -> eyre::Result<Start> {
        let (block, hash) = if self.import_at.len() > 1 {
            self.import_at.remove(0)
        } else {
            self.import_at[0]
        };
        self.imports.lock().unwrap().push(block);
        self.phases.lock().unwrap().push(self.service.phase());
        let at = ImportAt {
            chain_id: 4153,
            block,
            hash,
            timestamp: 999,
        };
        let (start, _) = save_and_start(
            common::state(),
            ImportReport::default(),
            at,
            &self.data.snapshot(),
            Some(&self.data.log()),
        )?;
        Ok(start)
    }

    async fn run(
        &mut self,
        start: Start,
        signals: watch::Receiver<u32>,
    ) -> eyre::Result<RunReport> {
        self.runs.lock().unwrap().push(start.header.block);
        let paths = RunPaths {
            out_snapshot: self.data.snapshot(),
            out: self.data.out(),
            log: Some(self.data.log()),
        };
        let after = start.header.block;
        let ahead: Vec<Block> = self
            .blocks
            .iter()
            .filter(|b| b.number > after)
            .cloned()
            .collect();
        let past = Arc::new(Notify::new());
        let source = Caught {
            inner: VecSource {
                blocks: with_snapshot_block(self.blocks.clone()),
                latency: POLL,
            },
            past: Arc::clone(&past),
        };
        // The run stops on the service's signal or when the source is asked past its blocks. It is the run's own
        // stop and not a signal: a run that ends on a cause can ask past its blocks before its sealed side ends it,
        // and a signal then would stop the next run, or the park, at once.
        let stop = async move {
            tokio::select! {
                () = counted(signals, 1) => {}
                () = past.notified() => {}
            }
        };
        // As the real engine opens it: an error here is one a restart meets again.
        let log = rise_log::spawn(common::log_config(&self.data.0)).map_err(|error| {
            eyre::Report::new(error).wrap_err(CannotBegin("starting the event log"))
        })?;
        let report = common::run_started(
            &paths,
            start,
            source,
            shreds(&ahead),
            &options(),
            glue(NoGrids),
            stop,
            pending(),
            Some(log),
        )
        .await;
        let report = report?;
        // A run that sealed everything tells the service to stop; one that ended on a cause does not.
        if report.stopped_on.is_none() {
            self.signal.send_modify(|n| *n += 1);
        }
        self.logs.lock().unwrap().push(report.log);
        Ok(report)
    }
}

struct Run {
    phases: Arc<Mutex<Vec<ServicePhase>>>,
    data: DataDir,
    service: Arc<Service>,
    imports: Arc<Mutex<Vec<u64>>>,
    runs: Arc<Mutex<Vec<u64>>>,
    logs: Arc<Mutex<Vec<Option<rise_log::LogStats>>>>,
}

/// Blocks 100..106, the second with a deposit to an account the registry does not know: a cause at 101.
fn chain_with_a_cause() -> Vec<Block> {
    let mut chain = blocks(6);
    chain[1].txs = vec![deposit(9, Address::repeat_byte(0xbb))];
    chain
}

/// How long a start of the service may take before a test calls it hung. The longest takes a few seconds.
const START_LIMIT: Duration = Duration::from_secs(60);

/// The stack of the thread that polls `serve`: 8 MiB, what the main thread has, where production polls it. A whole
/// service start polls deep in a debug build, and the 2 MiB of a test thread (`RUST_MIN_STACK` sets it for every test
/// at once) left about 180 KB: a change to `serve` could abort the binary on the limit, not on what a test checks.
const SERVE_STACK: usize = 8 << 20;

/// Runs `job` on a thread of [`SERVE_STACK`] bytes, waits for it, and gives its panic to the caller. The tests that
/// call it are `multi_thread`, so the runtime (timers, spawned tasks) goes on while the calling thread waits.
fn on_serve_stack<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .name("serve".into())
        .stack_size(SERVE_STACK)
        .spawn(job)
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// One start of the service over `data`: `serve` until the process is told to stop, once the
/// run has sealed every block, or at once when the service parks (a parked process waits for the signal: it is sent
/// when the test has looked, `look_at_park`). Returns the exit code and what happened.
async fn start_of(
    data: &Path,
    chain: Vec<Block>,
    import_at: (u64, B256),
    policy: Policy,
    look_at_park: impl FnOnce(&Service) + Send + 'static,
) -> (u8, Run) {
    start_of_many(data, chain, vec![import_at], policy, look_at_park).await
}

/// [`start_of`] with the block each import in turn is at.
async fn start_of_many(
    data: &Path,
    chain: Vec<Block>,
    import_at: Vec<(u64, B256)>,
    policy: Policy,
    look_at_park: impl FnOnce(&Service) + Send + 'static,
) -> (u8, Run) {
    start_refusing(data, chain, import_at, policy, None, look_at_park).await
}

/// [`start_of_many`] with an engine that refuses the state on disk for `unfit`, when given.
async fn start_refusing(
    data: &Path,
    chain: Vec<Block>,
    import_at: Vec<(u64, B256)>,
    policy: Policy,
    unfit: Option<&'static str>,
    look_at_park: impl FnOnce(&Service) + Send + 'static,
) -> (u8, Run) {
    let (signal, signals) = watch::channel(0u32);
    let service = Arc::new(Service::default());
    let run = Run {
        phases: Arc::default(),
        data: DataDir(data.to_owned()),
        service: Arc::clone(&service),
        imports: Arc::default(),
        runs: Arc::default(),
        logs: Arc::default(),
    };
    let mut engine = Fixture {
        data: DataDir(data.to_owned()),
        blocks: chain,
        import_at,
        imports: Arc::clone(&run.imports),
        runs: Arc::clone(&run.runs),
        logs: Arc::clone(&run.logs),
        signal: signal.clone(),
        service: Arc::clone(&service),
        phases: Arc::clone(&run.phases),
        unfit,
    };
    // A parked service is looked at, then told to stop.
    let looker = {
        let service = Arc::clone(&service);
        let look = Mutex::new(Some(look_at_park));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if matches!(service.phase(), ServicePhase::Parked(_)) {
                    if let Some(look) = look.lock().unwrap().take() {
                        look(&service);
                    }
                    signal.send_modify(|n| *n += 1);
                    return;
                }
            }
        })
    };
    // A run that never ends, or a signal the service does not see, would wait for ever: the test fails instead.
    let (handle, data) = (tokio::runtime::Handle::current(), run.data.clone());
    let served = Arc::clone(&service);
    let code = on_serve_stack(move || {
        // In an `async` block: `timeout` needs the runtime's context when it is called, which `block_on` gives.
        handle.block_on(async {
            tokio::time::timeout(
                START_LIMIT,
                serve(&mut engine, &data, policy, &served, signals),
            )
            .await
        })
    })
    .expect("the service did not end: the run never ended, or a signal was not seen")
    .unwrap();
    looker.abort();
    (code, run)
}

const fn clean_import() -> (u64, B256) {
    (START - 1, SNAPSHOT_HASH)
}

/// An empty directory imports, runs, and ends cleanly when told to; the next start finds the state the run
/// wrote and resumes from it without an import.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_directory_imports_and_a_restart_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let (code, first) = start_of(dir.path(), blocks(4), clean_import(), OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(*first.imports.lock().unwrap(), [START - 1]);
    assert_eq!(*first.runs.lock().unwrap(), [START - 1]);

    let (code, second) = start_of(dir.path(), blocks(4), clean_import(), OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert!(second.imports.lock().unwrap().is_empty(), "imported again");
    let (header, _) = rise_store::read::<risex_state::state::State>(
        &second.data.snapshot(),
        &risex_state::reducer_version(),
    )
    .unwrap();
    assert_eq!(*second.runs.lock().unwrap(), [header.block]);
    assert_eq!(
        header.block,
        START + 3,
        "the first start's run wrote its end"
    );
}

/// A run that stops on a cause does not exit: the service parks, says why, and a restart parks again without
/// running. Nothing is imported.
#[tokio::test(flavor = "multi_thread")]
async fn a_planted_cause_parks_and_stays_up() {
    let dir = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&seen);
    let (code, first) = start_of(
        dir.path(),
        chain_with_a_cause(),
        clean_import(),
        OFF,
        move |s| {
            *slot.lock().unwrap() = Some(s.phase());
        },
    )
    .await;
    assert_eq!(code, 0, "a parked service ends on the signal, cleanly");
    let Some(ServicePhase::Parked(why)) = seen.lock().unwrap().take() else {
        panic!("not parked")
    };
    assert!(why.contains("no user id") && why.contains("101"), "{why}");
    assert_eq!(first.runs.lock().unwrap().len(), 1, "no second run");
    assert_eq!(*first.imports.lock().unwrap(), [START - 1]);
    // The cause stays recorded for the history.
    let stops = rise_history::Coverage::load(&first.data.log()).unwrap();
    assert_eq!(stops.stops().len(), 1);

    // A restart: the state on disk would replay into the stop, so it parks without running.
    let (code, second) = start_of(
        dir.path(),
        chain_with_a_cause(),
        clean_import(),
        OFF,
        |_| {},
    )
    .await;
    assert_eq!(code, 0);
    assert!(
        second.runs.lock().unwrap().is_empty(),
        "ran into the cause again"
    );
    assert!(second.imports.lock().unwrap().is_empty());
}

/// With re-import on, the state that would replay into the stop is kept aside, the chain's state is imported
/// past the stop, the import is counted in `recovery.json`, and the run goes on from it. A third start finds a
/// state past the stop and resumes.
#[tokio::test(flavor = "multi_thread")]
async fn with_reimport_on_a_stop_is_repaired_once_and_the_run_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    // The cause is recorded, and the state on disk is below it.
    let (_, first) = start_of(
        dir.path(),
        chain_with_a_cause(),
        clean_import(),
        OFF,
        |_| {},
    )
    .await;
    assert_eq!(first.runs.lock().unwrap().len(), 1);

    let past = (START + 2, B256::repeat_byte(3));
    let (code, second) = start_of(dir.path(), chain_with_a_cause(), past, ON, |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(*second.imports.lock().unwrap(), [START + 2]);
    assert_eq!(second.service.reimports(), 1);
    assert_eq!(
        *second.runs.lock().unwrap(),
        [START + 2],
        "ran from the import"
    );
    assert!(
        dir.path()
            .join(format!("state.snap.stopped-{}", START + 1))
            .exists(),
        "the stopped state is kept"
    );
    // The event log's writer went on across the gap the stop and the import leave: a new segment, no failure.
    let log = second.logs.lock().unwrap()[0].unwrap();
    assert!(!log.failed && log.gaps >= 1, "{log:?}");
    let spent = Budget::load(&dir.path().join("recovery.json")).unwrap();
    assert_eq!(spent.len(), 1);

    // Past the stop now: a restart resumes, and nothing more is imported.
    let (_, third) = start_of(dir.path(), chain_with_a_cause(), past, ON, |_| {}).await;
    assert!(third.imports.lock().unwrap().is_empty());
    assert_eq!(third.runs.lock().unwrap().len(), 1);
}

/// With the budget spent, re-import on parks instead: a stop that comes back does not loop.
#[tokio::test(flavor = "multi_thread")]
async fn a_spent_budget_parks_even_with_reimport_on() {
    let dir = tempfile::tempdir().unwrap();
    let (_, _) = start_of(
        dir.path(),
        chain_with_a_cause(),
        clean_import(),
        OFF,
        |_| {},
    )
    .await;
    let now = SystemTime::now();
    let mut budget = Budget::default();
    for _ in 0..3 {
        budget
            .record(&dir.path().join("recovery.json"), now)
            .unwrap();
    }
    let (code, again) = start_of(
        dir.path(),
        chain_with_a_cause(),
        (START + 2, B256::repeat_byte(3)),
        ON,
        |_| {},
    )
    .await;
    assert_eq!(code, 0);
    assert!(again.imports.lock().unwrap().is_empty());
    assert!(again.runs.lock().unwrap().is_empty());
}

/// A directory with something in it and no state to start from is not empty: it is not imported over.
#[tokio::test(flavor = "multi_thread")]
async fn a_directory_with_a_log_and_no_state_is_not_imported_over() {
    let dir = tempfile::tempdir().unwrap();
    record_stop(&dir.path().join("log"), 5, "x").unwrap();
    let (code, run) = start_of(dir.path(), blocks(2), clean_import(), OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert!(run.imports.lock().unwrap().is_empty());
    assert!(run.runs.lock().unwrap().is_empty());
    assert!(matches!(run.service.phase(), ServicePhase::Parked(_)));
}

/// An engine whose import never finishes, for the signal that comes during one.
struct Never;

impl Engine for Never {
    type Dapp = Risex;
    type Report = RunReport;

    fn history_labels(&self) -> &'static [&'static str] {
        LABELS
    }

    fn derived_dir(&self) -> &str {
        INDEX_DIR
    }

    async fn import(&mut self) -> eyre::Result<Start> {
        pending().await
    }

    async fn run(&mut self, _: Start, _: watch::Receiver<u32>) -> eyre::Result<RunReport> {
        unreachable!("nothing was imported")
    }
}

/// SIGTERM during an import ends the service at once, with nothing written: the import is the longest thing the
/// service does and the grace period is 90 seconds.
#[tokio::test(flavor = "multi_thread")]
async fn a_signal_during_an_import_ends_the_service_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (signal, signals) = watch::channel(0u32);
    let service = Arc::new(Service::default());
    let data = DataDir(dir.path().to_owned());
    let watcher = Arc::clone(&service);
    tokio::spawn(async move {
        while watcher.phase() != (ServicePhase::Importing { reimport: None }) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        signal.send_modify(|n| *n += 1);
    });
    let (handle, served_data, served) = (
        tokio::runtime::Handle::current(),
        data.clone(),
        Arc::clone(&service),
    );
    let code = on_serve_stack(move || {
        handle.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(5),
                serve(&mut Never, &served_data, OFF, &served, signals),
            )
            .await
        })
    })
    .expect("the signal during the import was not seen")
    .unwrap();
    assert_eq!(code, 0);
    assert!(!data.snapshot().exists());
}

/// What an empty data directory is to a start: the lock this process holds, and the index store a second container
/// (`shred-indexer index`, the default way to build the index) makes in the log directory as soon as it starts,
/// possibly before this process looks. Nothing else: a snapshot, a segment, a stop or an anchor is something.
#[test]
fn only_the_lock_and_an_empty_index_make_an_empty_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    let data = DataDir(dir.path().to_owned());
    assert!(data.is_empty(INDEX_DIR));
    std::fs::create_dir_all(data.log().join("index")).unwrap();
    std::fs::write(data.log().join(rise_log::LOCK), "").unwrap();
    std::fs::write(data.log().join("index").join("CURRENT"), "x").unwrap();
    assert!(data.is_empty(INDEX_DIR));
    for something in ["coverage.json", "open.rxl"] {
        let marked = tempfile::tempdir().unwrap();
        let data = DataDir(marked.path().to_owned());
        std::fs::create_dir_all(data.log()).unwrap();
        std::fs::write(data.log().join(something), "").unwrap();
        assert!(!data.is_empty(INDEX_DIR), "{something}");
    }
    let snap = tempfile::tempdir().unwrap();
    std::fs::write(DataDir(snap.path().to_owned()).snapshot(), "").unwrap();
    assert!(!DataDir(snap.path().to_owned()).is_empty(INDEX_DIR));
}

/// A snapshot that cannot be looked at is something there: an import must never be the answer to a directory that
/// could not be looked at (`DataDir::is_empty`'s own rule). `state.snap` is a link to itself here (ELOOP, which is
/// not "not found"), beside a log holding only the lock.
#[test]
fn a_snapshot_that_cannot_be_looked_at_is_not_an_empty_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    let data = DataDir(dir.path().to_owned());
    std::fs::create_dir_all(data.log()).unwrap();
    std::fs::write(data.log().join(rise_log::LOCK), "").unwrap();
    assert!(data.is_empty(INDEX_DIR));
    std::os::unix::fs::symlink("state.snap", data.snapshot()).unwrap();
    assert!(!data.is_empty(INDEX_DIR));
}

/// The production path: re-import is on from the first start, a run stops on a cause while serving, and the one
/// process imports again within budget and runs a second time (a new log writer, a new run) without exiting.
#[tokio::test(flavor = "multi_thread")]
async fn a_cause_while_serving_is_repaired_in_the_same_process() {
    let dir = tempfile::tempdir().unwrap();
    let past = (START + 2, B256::repeat_byte(3));
    let (code, run) = start_of_many(
        dir.path(),
        chain_with_a_cause(),
        vec![clean_import(), past],
        ON,
        |_| {},
    )
    .await;
    assert_eq!(code, 0);
    assert_eq!(*run.imports.lock().unwrap(), [START - 1, START + 2]);
    assert_eq!(*run.runs.lock().unwrap(), [START - 1, START + 2]);
    assert_eq!(run.service.reimports(), 1);
    let logs = run.logs.lock().unwrap();
    assert!(logs[1].is_some_and(|log| !log.failed), "{logs:?}");
}

/// Ends a runtime with `shutdown_background`, which does not wait, in `drop`: so a panic (the signal not seen, or
/// one in `serve`) unwinds through it too. A runtime dropped by the unwinding would wait for the thread that
/// [`a_signal_while_the_start_is_decided_ends_the_service`] leaves blocked, and turn the failure into a hang.
struct Background(Option<tokio::runtime::Runtime>);

impl Drop for Background {
    fn drop(&mut self) {
        self.0.take().unwrap().shutdown_background();
    }
}

/// A signal during the decision itself (here a snapshot that is a pipe nobody writes: reading it blocks) ends
/// the service at once.
///
/// The start reads the snapshot on a blocking thread that nothing can interrupt, and which may reach the pipe's
/// `open` at any time (under load, after the test has ended): a pipe opened for reading waits for a writer, and
/// none ever comes. A `#[tokio::test]` runtime waits for that thread at its end with no limit, and no release
/// of the pipe is race-free (one made before the thread's `open` releases nothing, and the thread then waits for
/// ever). So the runtime is ended by [`Background`], and the thread is left behind, to end with the test process.
#[test]
fn a_signal_while_the_start_is_decided_ends_the_service() {
    let runtime = Background(Some(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap(),
    ));
    let dir = tempfile::tempdir().unwrap();
    let data = DataDir(dir.path().to_owned());
    assert!(
        std::process::Command::new("mkfifo")
            .arg(data.snapshot())
            .status()
            .unwrap()
            .success()
    );
    let (signal, signals) = watch::channel(0u32);
    let service = Service::default();
    let began = std::time::Instant::now();
    let handle = runtime.0.as_ref().unwrap().handle().clone();
    let ended = on_serve_stack(move || {
        handle.block_on(async {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                signal.send_modify(|n| *n += 1);
            });
            tokio::time::timeout(
                Duration::from_secs(5),
                serve(&mut Never, &data, OFF, &service, signals),
            )
            .await
        })
    });
    let code = ended.expect("the signal was not seen").unwrap();
    assert_eq!(code, 0);
    assert!(began.elapsed() < Duration::from_secs(5));
}

/// The revision the snapshots of the build before the manager's limits carry.
const REVISION_5: &str = "0.1.0+contracts-v0.1.31+state-5";

/// Every snapshot of the data directory (its own and the anchors of its log) as the build before this revision
/// wrote them: only the reducer in the header differs.
fn written_by_revision_5(data: &Path) {
    let mut files = vec![DataDir(data.to_owned()).snapshot()];
    let anchors = data.join("log").join("anchors");
    files.extend(
        std::fs::read_dir(&anchors)
            .unwrap()
            .map(|entry| entry.unwrap().path()),
    );
    for file in files {
        let (header, state) =
            rise_store::read::<risex_state::state::State>(&file, &risex_state::reducer_version())
                .unwrap();
        rise_store::write(
            &file,
            REVISION_5,
            header.chain_id,
            header.block,
            header.block_hash,
            header.timestamp,
            &state,
        )
        .unwrap();
    }
}

/// A state written before `STATE_REVISION` 6 means something else: `run` refuses it, naming both revisions, and
/// `serve` keeps its snapshot aside and imports the chain's state again, whatever the setting of the re-import
/// after a stop, where it would otherwise park on a directory it will not import over. Nothing else on disk is
/// touched.
#[tokio::test(flavor = "multi_thread")]
async fn a_revision_5_snapshot_is_refused_and_serve_reimports() {
    let dir = tempfile::tempdir().unwrap();
    let (code, first) = start_of(dir.path(), blocks(4), clean_import(), OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(first.imports.lock().unwrap().len(), 1);
    written_by_revision_5(dir.path());

    // `run`: the snapshot and the log's anchor are refused, and the error says by whom they were written.
    let data = DataDir(dir.path().to_owned());
    let error = run_start(
        Some(&data.snapshot()),
        Some(&data.log()),
        &imported_config(),
        false,
    );
    let Next::Fail(error) = error else {
        panic!("`run` starts on a snapshot of another reducer: {error:?}");
    };
    let error = format!("{error:#}");
    assert!(
        error.contains("state-5")
            && error.contains(&format!("state-{}", risex_state::STATE_REVISION)),
        "{error}"
    );

    // `serve`, with the re-import after a stop off as it is by default: the old snapshot is kept, the chain's
    // state is imported and the run goes on from it.
    // Past the log, which the first start ended at block 103: the import is the newest state there is.
    let past = (START + 4, B256::repeat_byte(5));
    let (code, second) = start_of(dir.path(), blocks(6), past, OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(*second.imports.lock().unwrap(), [START + 4]);
    assert_eq!(*second.runs.lock().unwrap(), [START + 4]);
    let kept = dir
        .path()
        .join(format!("state.snap.written-by-{REVISION_5}"));
    assert!(kept.exists(), "the refused snapshot is kept aside");
    // The budget of stops guards against a loop, and this cannot loop: it is not spent.
    assert!(!dir.path().join("recovery.json").exists());

    // The import wrote the state of this build: a restart resumes and imports nothing.
    let (_, third) = start_of(dir.path(), blocks(6), past, OFF, |_| {}).await;
    assert!(third.imports.lock().unwrap().is_empty());
    assert_eq!(third.runs.lock().unwrap().len(), 1);
}

/// A state imported under another config (the engine's check refuses it) is not run from: `serve` keeps its snapshot
/// aside under a name that says why and holds its block, imports the chain's state again, whatever the setting of the
/// re-import after a stop, and spends none of that budget; the check's reason is what the service reports while it
/// imports. A second change keeps its own copy beside the first.
#[tokio::test(flavor = "multi_thread")]
async fn a_state_of_another_config_is_kept_aside_and_serve_imports_again() {
    const WHY: &str = "token 0x7171 is in the config's [tokens] and the state does not follow it";
    let dir = tempfile::tempdir().unwrap();
    let (code, first) = start_of(dir.path(), blocks(4), clean_import(), OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(first.imports.lock().unwrap().len(), 1);

    // The state of the first start ended at block 103; the config is another since.
    let past = (START + 4, B256::repeat_byte(5));
    let (code, second) =
        start_refusing(dir.path(), blocks(6), vec![past], OFF, Some(WHY), |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(*second.imports.lock().unwrap(), [START + 4]);
    assert_eq!(*second.runs.lock().unwrap(), [START + 4]);
    // What the service said while it imported: why.
    assert_eq!(
        *second.phases.lock().unwrap(),
        [ServicePhase::Importing {
            reimport: Some(WHY.into())
        }]
    );
    let kept = |block: u64| {
        dir.path()
            .join(format!("state.snap.config-changed-{block}"))
    };
    assert!(
        kept(START + 3).exists(),
        "the refused snapshot is kept aside"
    );
    assert!(!dir.path().join("recovery.json").exists());

    // The kept copy is the state refused: block 103, not the import that replaced it.
    let read = |path: &Path| {
        rise_store::read::<risex_state::state::State>(path, &risex_state::reducer_version())
            .unwrap()
            .0
            .block
    };
    assert_eq!(read(&kept(START + 3)), START + 3);

    // A second change, at the block the second start ended at: its own copy, beside the first.
    let later = (START + 6, B256::repeat_byte(7));
    let (code, third) =
        start_refusing(dir.path(), blocks(8), vec![later], OFF, Some(WHY), |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(*third.imports.lock().unwrap(), [START + 6]);
    assert_eq!(read(&kept(START + 5)), START + 5);
    assert_eq!(read(&kept(START + 3)), START + 3);

    // Under a config the state fits, the restart resumes and imports nothing.
    let (_, fourth) = start_of(dir.path(), blocks(8), later, OFF, |_| {}).await;
    assert!(fourth.imports.lock().unwrap().is_empty());
}

/// An import the log reaches past (the node it read is behind the log) is not a start: `serve` parks with the reason,
/// having kept the refused state aside, and writes nothing over `state.snap`. The next start, against a node that has
/// caught up, finds the same refused state, keeps no second copy of it, and imports.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_behind_the_log_parks_with_that_reason_and_the_next_start_imports() {
    const WHY: &str = "token 0x7171 is in the config's [tokens] and the state does not follow it";
    let dir = tempfile::tempdir().unwrap();
    let (code, first) = start_of(dir.path(), blocks(4), clean_import(), OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(first.imports.lock().unwrap().len(), 1);
    let read = |path: &Path| {
        rise_store::read::<risex_state::state::State>(path, &risex_state::reducer_version())
            .unwrap()
            .0
            .block
    };
    let snapshot = DataDir(dir.path().to_owned()).snapshot();
    assert_eq!(read(&snapshot), START + 3);

    // The config is another since, and the node is at block 101, behind the log's end at 103.
    let behind = (START + 1, B256::repeat_byte(2));
    let seen = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&seen);
    let (code, second) = start_refusing(
        dir.path(),
        blocks(6),
        vec![behind],
        OFF,
        Some(WHY),
        move |s| *slot.lock().unwrap() = Some(s.phase()),
    )
    .await;
    assert_eq!(code, 0);
    let Some(ServicePhase::Parked(why)) = seen.lock().unwrap().take() else {
        panic!("not parked: {:?}", second.service.phase())
    };
    assert!(
        why.contains("the import failed")
            && why.contains("101")
            && why.contains("103")
            && why.contains("behind the log"),
        "{why}"
    );
    assert_eq!(*second.imports.lock().unwrap(), [START + 1]);
    assert!(
        second.runs.lock().unwrap().is_empty(),
        "ran from the import"
    );
    assert_eq!(read(&snapshot), START + 3, "state.snap is as it was");
    let kept = dir
        .path()
        .join(format!("state.snap.config-changed-{}", START + 3));
    assert!(kept.exists(), "the refused state is kept aside");

    // The node has caught up: the next start imports and runs from the import.
    let past = (START + 4, B256::repeat_byte(5));
    let (code, third) =
        start_refusing(dir.path(), blocks(6), vec![past], OFF, Some(WHY), |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(*third.imports.lock().unwrap(), [START + 4]);
    assert_eq!(*third.runs.lock().unwrap(), [START + 4]);
    assert_eq!(read(&kept), START + 3);
}

/// A log that cannot be read, beside no snapshot of the indexer's own, is a start `serve` cannot decide: it parks with
/// the reason, and what it says to do is not `run`'s flag (`--snapshot`, which `serve` has not).
#[tokio::test(flavor = "multi_thread")]
async fn a_log_that_cannot_be_read_parks_without_naming_a_flag_serve_lacks() {
    let dir = tempfile::tempdir().unwrap();
    let segments = dir.path().join("log").join("segments");
    std::fs::create_dir_all(&segments).unwrap();
    std::fs::write(segments.join("1-10.rxl"), b"damaged").unwrap();
    let seen = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&seen);
    let (code, run) = start_of(dir.path(), blocks(4), clean_import(), OFF, move |s| {
        *slot.lock().unwrap() = Some(s.phase())
    })
    .await;
    assert_eq!(code, 0);
    let Some(ServicePhase::Parked(why)) = seen.lock().unwrap().take() else {
        panic!("not parked: {:?}", run.service.phase())
    };
    assert!(why.contains("the log:"), "{why}");
    assert!(!why.contains("--snapshot"), "{why}");
    assert!(why.ends_with("import the chain's state"), "{why}");
    assert!(run.imports.lock().unwrap().is_empty());
}

/// An own snapshot that is there and cannot be read is no empty directory, and no state: `serve` does not import over
/// it. It parks, and the reason leads with the snapshot, its path and why.
#[tokio::test(flavor = "multi_thread")]
async fn an_own_snapshot_that_cannot_be_read_parks_leading_with_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("state.snap"), b"junk").unwrap();
    let seen = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&seen);
    let (code, run) = start_of(dir.path(), blocks(4), clean_import(), OFF, move |s| {
        *slot.lock().unwrap() = Some(s.phase())
    })
    .await;
    assert_eq!(code, 0);
    let Some(ServicePhase::Parked(why)) = seen.lock().unwrap().take() else {
        panic!("not parked: {:?}", run.service.phase())
    };
    let lead = format!(
        "the start cannot be decided: the indexer's own snapshot {} cannot be read (",
        dir.path().join("state.snap").display()
    );
    assert!(why.starts_with(&lead), "{why}");
    assert!(run.imports.lock().unwrap().is_empty());
}

/// An error of the writer's open (a damaged `open.rxl`) is one a restart meets again, so `serve` parks with it as the
/// reason, as for a start it cannot decide, and does not end the process with it into a restart loop.
#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_open_segment_parks_with_the_error_of_the_writers_open() {
    let dir = tempfile::tempdir().unwrap();
    let (code, first) = start_of(dir.path(), blocks(4), clean_import(), OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(first.imports.lock().unwrap().len(), 1);
    std::fs::write(dir.path().join("log").join("open.rxl"), b"damaged").unwrap();

    let seen = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&seen);
    let (code, second) = start_of(dir.path(), blocks(6), clean_import(), OFF, move |s| {
        *slot.lock().unwrap() = Some(s.phase());
    })
    .await;
    assert_eq!(code, 0);
    let Some(ServicePhase::Parked(why)) = seen.lock().unwrap().take() else {
        panic!("not parked: {:?}", second.service.phase())
    };
    assert!(
        why.starts_with("the run cannot begin: starting the event log: "),
        "{why}"
    );
    // The run was begun from the state on disk, and never imported.
    assert_eq!(*second.runs.lock().unwrap(), [START + 3]);
    assert!(second.imports.lock().unwrap().is_empty());
}

/// An own snapshot that cannot be read is not imported over when the log's state is refused either: `serve` parks
/// leading with it, imports nothing and leaves the file where it is.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_snapshot_beside_a_refused_log_parks_and_is_not_imported_over() {
    const WHY: &str = "token 0x7171 is in the config's [tokens] and the state does not follow it";
    let dir = tempfile::tempdir().unwrap();
    let (code, first) = start_of(dir.path(), blocks(4), clean_import(), OFF, |_| {}).await;
    assert_eq!(code, 0);
    assert_eq!(first.imports.lock().unwrap().len(), 1);
    let snapshot = dir.path().join("state.snap");
    std::fs::write(&snapshot, b"junk").unwrap();
    let seen = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&seen);
    let past = (START + 4, B256::repeat_byte(5));
    let (code, second) = start_refusing(
        dir.path(),
        blocks(6),
        vec![past],
        OFF,
        Some(WHY),
        move |s| {
            *slot.lock().unwrap() = Some(s.phase());
        },
    )
    .await;
    assert_eq!(code, 0);
    let Some(ServicePhase::Parked(why)) = seen.lock().unwrap().take() else {
        panic!("not parked: {:?}", second.service.phase())
    };
    let lead = format!(
        "the start cannot be decided: the indexer's own snapshot {} cannot be read (",
        snapshot.display()
    );
    assert!(why.starts_with(&lead), "{why}");
    assert!(second.imports.lock().unwrap().is_empty());
    assert_eq!(std::fs::read(&snapshot).unwrap(), b"junk");
}
