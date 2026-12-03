//! The service loop of a long-running process: decide how to begin, import or run, and after a stop on a cause
//! decide again. It never ends the process because of a cause: it parks (stays up, says why, waits to be told to
//! stop) or, when the setting and the budget allow, imports the chain's state again and goes on.
//!
//! The loop knows nothing of networks. What it needs from the outside is an [`Engine`]: import the chain's state,
//! and run from a state. The binary's engine does both against the endpoints; the tests' does both against the
//! run tests' fixtures. The signals are a counter that `main` raises at every SIGTERM or Ctrl-C (see
//! [`counted`]): the first asks for an end, in whatever phase.

use std::{
    fmt,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::SystemTime,
};

use crate::{
    glue::Sound,
    start::{Located, Start, Unusable, locate},
    stopped::Stopped,
};
use eyre::WrapErr;
use rise_history::{Coverage, Stop};
use rise_plugin::Dapp;
use tokio::sync::watch;
use tracing::{error, info, warn};

use crate::{
    options::RunReport,
    recovery::{Begin, Budget, Policy, begin},
    status::{ServiceFigures, Status},
};

/// Resolves once `signals` has counted `n` reasons to stop.
pub async fn counted(mut signals: watch::Receiver<u32>, n: u32) {
    // The counting task never ends; if it did, stopping is the safe answer.
    let _ = signals.wait_for(|count| *count >= n).await;
}

/// The data directory's layout: everything a run writes, under one path.
#[derive(Debug, Clone)]
pub struct DataDir(pub PathBuf);

impl DataDir {
    /// The event log: its segments, anchors, history snapshots, stops (`coverage.json`) and index.
    pub fn log(&self) -> PathBuf {
        self.0.join("log")
    }

    /// The indexer's own snapshot: read at the start, written every few minutes and at the end.
    pub fn snapshot(&self) -> PathBuf {
        self.0.join("state.snap")
    }

    /// The reports: the dapp's rows and the plugins' outputs. `serve` writes no run report: its figures are in the
    /// log and `/metrics`.
    pub fn out(&self) -> PathBuf {
        self.0.join("out")
    }

    /// The imports after a stop, counted ([`Budget`]).
    pub fn recovery(&self) -> PathBuf {
        self.0.join("recovery.json")
    }

    /// Whether the directory is truly empty as far as a start is concerned: no snapshot and nothing in the log
    /// directory but the lock this process holds and `derived`, the directory of what an index builder derives
    /// from the segments. A builder makes it only once the writer has opened the log, so a fresh directory has none:
    /// one that is there was left by an earlier run or release, and holds no state. Anything unreadable counts as
    /// something there: an import must never be the answer to a directory that could not be looked at.
    pub fn is_empty(&self, derived: &str) -> bool {
        if self.snapshot().try_exists().unwrap_or(true) {
            return false;
        }
        match std::fs::read_dir(self.log()) {
            Ok(mut entries) => entries.all(|entry| {
                entry.is_ok_and(|e| e.file_name() == rise_log::LOCK || e.file_name() == derived)
            }),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    }

    /// Keeps the snapshot of a state that stopped as `state.snap.stopped-<block>`, as a link (a copy where a link
    /// cannot be made), before an import replaces it. One already kept for that stop stays.
    fn keep_aside(&self, stop: &Stop) -> std::io::Result<()> {
        self.keep_aside_as(&format!("stopped-{}", stop.block))
    }

    /// Keeps the snapshot as `state.snap.<name>`, as [`Self::keep_aside`] does. A snapshot or a kept copy that cannot
    /// be looked at is the disk's error, not "nothing to keep" or "not kept yet": an import must not replace a state
    /// that was not kept, and a copy that stands must not be written over.
    fn keep_aside_as(&self, name: &str) -> std::io::Result<()> {
        let (from, mut to) = (self.snapshot(), self.snapshot().into_os_string());
        to.push(format!(".{name}"));
        let to = PathBuf::from(to);
        if !present(&from)? || present(&to)? {
            return Ok(());
        }
        // The link shares a file that is only ever replaced by a rename, never rewritten, so it is whole. The copy goes
        // through `write_atomic`, whole or not at all and on disk before the rename: a file left at `to` by a death or
        // a power loss mid-copy would be taken for the state kept (the look at `to` above) and never replaced.
        std::fs::hard_link(&from, &to)
            .or_else(|_| rise_store::write_atomic(&to, &std::fs::read(&from)?))
    }
}

/// Whether `path` is there, by one stat. Nothing found is `Ok(false)`; any other error of looking is the disk's, naming
/// the path.
fn present(path: &Path) -> std::io::Result<bool> {
    path.try_exists()
        .map_err(|error| std::io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

/// What the process is doing, as `/healthz` and the metrics say it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum ServicePhase {
    /// Deciding how to begin.
    #[default]
    Starting,
    /// Importing the chain's state.
    Importing {
        /// Why this import repeats one: after a stop on a cause, or the state on disk is no use to this run.
        /// `None` for the first.
        reimport: Option<String>,
    },
    /// The run is going (catching up or following; `/healthz` judges that from the run's own figures).
    Running,
    /// Not running, and why: a stop on a cause, or a start that needs a person. The process waits to be told to
    /// stop.
    Parked(String),
}

/// What the loop and its companion threads tell the listener: the phase, the run's status (the last one, kept
/// while parked: its figures say where the run stopped), and counts of what this process did.
#[derive(Debug, Default)]
pub struct Service {
    /// Which contracts the reducer implements: the build-info label before a run has a status of its own.
    contracts_label: Arc<str>,
    phase: Mutex<ServicePhase>,
    status: Mutex<Option<Arc<Status>>>,
    reimports: AtomicU64,
    index_runs: AtomicBool,
    index_passes: AtomicU64,
    index_failures: AtomicU64,
    index_covered: AtomicU64,
    history_waits: AtomicBool,
    history_serving: AtomicBool,
    history_refresh_failures: AtomicU64,
}

impl Service {
    /// A service whose reducer implements `contracts_label`.
    pub fn new(contracts_label: &str) -> Self {
        Self {
            contracts_label: Arc::from(contracts_label),
            ..Self::default()
        }
    }

    /// The label of the contracts the reducer implements.
    pub fn contracts_label(&self) -> Arc<str> {
        Arc::clone(&self.contracts_label)
    }

    /// The phase now.
    pub fn phase(&self) -> ServicePhase {
        self.phase.lock().map(|p| p.clone()).unwrap_or_default()
    }

    /// Re-imports begun by this process.
    pub fn reimports(&self) -> u64 {
        self.reimports.load(Ordering::Relaxed)
    }

    /// The run now going (or the last one that went): its figures answer `/healthz` and `/metrics`.
    pub fn attach(&self, status: Arc<Status>) {
        if let Ok(mut slot) = self.status.lock() {
            *slot = Some(status);
        }
    }

    /// The run's figures, or none before the first run.
    pub fn status(&self) -> Option<Arc<Status>> {
        self.status.lock().ok().and_then(|slot| slot.clone())
    }

    /// An index builder runs in this process: `/metrics` publishes the `index_*` figures, from the first scrape. A
    /// process with no builder publishes none, so that the process that builds is their only source (a permanent 0
    /// beside it would read as a builder that does nothing).
    pub fn index_runs(&self) {
        self.index_runs.store(true, Ordering::Relaxed);
    }

    /// The index builder finished a pass: the index covers up to `covered`.
    pub fn index_passed(&self, covered: u64) {
        self.index_passes.fetch_add(1, Ordering::Relaxed);
        self.index_covered.store(covered, Ordering::Relaxed);
    }

    /// The index builder is part-way through a pass (the event pass after each range it indexes, the inexact pass after
    /// each batch it writes): the index covers up to `covered`. Counts no pass, and never lowers the figure, which the
    /// pass's end sets.
    pub fn index_progressed(&self, covered: u64) {
        self.index_covered.fetch_max(covered, Ordering::Relaxed);
    }

    /// The index builder's pass failed: it returned an error or panicked, or it finished with a part of it failed (the
    /// builder's log says which).
    pub fn index_failed(&self) {
        self.index_failures.fetch_add(1, Ordering::Relaxed);
    }

    /// The history service is on and has not yet opened what it reads: `/metrics` publishes `history_serving` at 0
    /// from the first scrape, so that a service that never opens is seen. A process with no history service
    /// publishes neither history figure.
    pub fn history_waits(&self) {
        self.history_waits.store(true, Ordering::Relaxed);
    }

    /// The history service has opened what it reads and answers requests.
    pub fn history_opened(&self) {
        self.history_serving.store(true, Ordering::Relaxed);
    }

    /// The history service's refresh of what it reads failed: it goes on answering from the set of the last good one.
    pub fn history_refresh_failed(&self) {
        self.history_refresh_failures
            .fetch_add(1, Ordering::Relaxed);
    }

    /// What `/metrics` adds to the run's figures.
    pub fn figures(&self) -> ServiceFigures {
        let phase = self.phase();
        ServiceFigures {
            importing: u64::from(matches!(phase, ServicePhase::Importing { .. })),
            parked: u64::from(matches!(phase, ServicePhase::Parked(_))),
            reimports: self.reimports(),
            index_runs: self.index_runs.load(Ordering::Relaxed),
            index_passes: self.index_passes.load(Ordering::Relaxed),
            index_failures: self.index_failures.load(Ordering::Relaxed),
            index_covered_block: self.index_covered.load(Ordering::Relaxed),
            history_serving: self
                .history_waits
                .load(Ordering::Relaxed)
                .then(|| u64::from(self.history_serving.load(Ordering::Relaxed))),
            history_refresh_failures: self.history_refresh_failures.load(Ordering::Relaxed),
        }
    }

    /// Says what the process is doing now.
    pub fn set_phase(&self, phase: ServicePhase) {
        if let Ok(mut slot) = self.phase.lock() {
            *slot = phase;
        }
    }
}

/// What the loop needs to know of a run that ended.
pub trait Ended {
    /// The cause the run ended itself on, if it did.
    fn stopped_on(&self) -> Option<&Stopped>;
    /// Sealed blocks the run applied.
    fn blocks(&self) -> u64;
    /// The block the run's state is as of.
    fn end_block(&self) -> u64;
    /// The exit code the run asks for.
    fn exit_code(&self) -> u8;
}

impl<R: Sound> Ended for RunReport<R> {
    fn stopped_on(&self) -> Option<&Stopped> {
        self.stopped_on.as_ref()
    }

    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn end_block(&self) -> u64 {
        self.end_block
    }

    fn exit_code(&self) -> u8 {
        Self::exit_code(self)
    }
}

/// The context of an error of [`Engine::run`] that comes before the run has begun, from a cause a restart meets again:
/// the event log's writer cannot open its files (a damaged `open.rxl`, or one written for another tracked list).
/// [`serve`] parks with it as the reason, as it parks for a start it cannot decide, and does not end the process into a
/// restart loop; `run` exits with the error as it is. Its text is the error's first words.
#[derive(Debug)]
pub struct CannotBegin(pub &'static str);

impl fmt::Display for CannotBegin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// What the loop needs from outside.
pub trait Engine {
    /// The dapp the engine runs.
    type Dapp: Dapp;
    /// What one run reports.
    type Report: Ended;

    /// The contracts labels of the event log's segments that carry state for the dapp.
    fn history_labels(&self) -> &'static [&'static str];

    /// What a person does when a start has no state to use (none on disk, one refused, or damage the message names), as
    /// the end of the message that says so. It is a reason `serve` parks, so it is worded for the engine's own process.
    fn remedy(&self) -> &'static str {
        "import the chain's state"
    }

    /// The check of a state a start found on disk: whether it is one this process can run from under its
    /// configuration, or what differs. A state that is not is imported again, as another reducer's is. It is a value
    /// the start takes to the blocking thread that reads the disk, and not a method of the engine, which does not go
    /// there. A dapp with no configuration to compare accepts every state.
    fn fits(&self) -> impl Fn(&<Self::Dapp as Dapp>::State) -> Result<(), String> + Send + 'static {
        |_| Ok(())
    }

    /// The directory in the log directory that is derived data, not state (see [`DataDir::is_empty`]).
    fn derived_dir(&self) -> &str;

    /// Imports the chain's state at its newest block into the data directory's snapshot and starts from it. A
    /// future that is dropped (the process was told to stop) leaves the snapshot as it was.
    fn import(&mut self) -> impl Future<Output = eyre::Result<Start<<Self::Dapp as Dapp>::State>>>;

    /// Runs from `start` until `signals` count a reason to stop, or until the run ends itself. An error that holds
    /// [`CannotBegin`] parks the service; any other ends it.
    fn run(
        &mut self,
        start: Start<<Self::Dapp as Dapp>::State>,
        signals: watch::Receiver<u32>,
    ) -> impl Future<Output = eyre::Result<Self::Report>>;
}

/// The state on disk, what the start table makes of it, and the budget it was made with.
async fn decide<E: Engine>(
    engine: &E,
    data: &DataDir,
    policy: Policy,
) -> eyre::Result<(Option<Start<<E::Dapp as Dapp>::State>>, Begin)> {
    let (own, log) = (data.snapshot(), data.log());
    let (labels, remedy) = (engine.history_labels(), engine.remedy());
    let fits = engine.fits();
    let Located { found, refused, .. } = {
        let (own, log) = (own.clone(), log.clone());
        tokio::task::spawn_blocking(move || {
            locate::<E::Dapp>(Some(&own), Some(&log), labels, |_| remedy.to_owned(), fits)
        })
        .await
        .wrap_err("choosing the starting state")??
    };
    let stops = Coverage::load(&log)
        .wrap_err("reading the recorded stops")?
        .stops()
        .to_vec();
    let budget = Budget::load(&data.recovery())?;
    let how = begin(
        found.as_ref().map(|start| start.header.block),
        data.is_empty(engine.derived_dir()),
        &stops,
        policy,
        &budget,
        SystemTime::now(),
    );
    // Whole files this run cannot use (another reducer's, or imported under another config) and nothing else wrong,
    // so what `begin` would refuse to import over is imported again.
    let how = match (how, refused) {
        (Begin::Refuse, Some(why)) => Begin::Reimport { why },
        (how, _) => how,
    };
    Ok((found, how))
}

/// Stays up, saying `why`, until told to stop.
async fn park(service: &Service, signals: &watch::Receiver<u32>, why: String) -> u8 {
    error!(%why, "parked: the service stays up and runs nothing");
    service.set_phase(ServicePhase::Parked(why));
    counted(signals.clone(), 1).await;
    info!("told to stop while parked");
    0
}

/// How an import ended.
enum Imported<S> {
    Start(Box<Start<S>>),
    /// The process was told to stop while it ran.
    Signalled,
    Failed(String),
}

/// Imports through `engine`, ending early if the process is told to stop. A failed import is returned, not
/// retried: it is the most expensive thing the service does, and may fail for a cause (a node that cannot
/// answer) that a retry meets again.
async fn import<E: Engine>(
    engine: &mut E,
    service: &Service,
    signals: &watch::Receiver<u32>,
    reimport: Option<String>,
) -> Imported<<E::Dapp as Dapp>::State> {
    service.set_phase(ServicePhase::Importing { reimport });
    tokio::select! {
        result = engine.import() => match result {
            Ok(start) => Imported::Start(Box::new(start)),
            Err(error) => Imported::Failed(format!("the import failed: {error:#}")),
        },
        () = counted(signals.clone(), 1) => Imported::Signalled,
    }
}

/// `Stopped` as the sentence `/healthz` and the log give.
fn describe(stop: &Stop) -> String {
    format!("stopped on a cause at block {}: {}", stop.block, stop.cause)
}

/// Runs the service: the exit code of the process when it ends. Ends with 0 when told to stop (in any phase),
/// and otherwise only when the run ended itself without a cause (a lost source, an error): the code is then
/// the run's own, and the next start resumes from what the run left.
pub async fn serve<E: Engine>(
    engine: &mut E,
    data: &DataDir,
    policy: Policy,
    service: &Service,
    signals: watch::Receiver<u32>,
) -> eyre::Result<u8> {
    // The cause the last run ended on, so that a decision to resume right after it is not trusted: it would
    // run into the same cause at once, for ever.
    let mut caused: Option<Stopped> = None;
    loop {
        if *signals.borrow() > 0 {
            return Ok(0);
        }
        service.set_phase(ServicePhase::Starting);
        // The decision may replay a long log on a blocking thread: a signal does not wait for it. The thread is
        // left behind; `main` ends the process.
        let decided = tokio::select! {
            decided = decide(engine, data, policy) => decided,
            () = counted(signals.clone(), 1) => return Ok(0),
        };
        let (found, how) = match decided {
            Ok(decided) => decided,
            Err(error) => {
                let why = format!("the start cannot be decided: {error:#}");
                return Ok(park(service, &signals, why).await);
            }
        };
        let start = match (how, found) {
            (Begin::Resume, Some(start)) => {
                if let Some(cause) = &caused {
                    let why = format!(
                        "stopped on a cause at block {}: {}; the state on disk is not below it, \
                         so a run would only meet it again",
                        cause.block, cause.cause
                    );
                    return Ok(park(service, &signals, why).await);
                }
                start
            }
            (Begin::Import, _) => match import(engine, service, &signals, None).await {
                Imported::Start(start) => *start,
                Imported::Signalled => return Ok(0),
                Imported::Failed(why) => return Ok(park(service, &signals, why).await),
            },
            (Begin::ReimportAfter { stop }, _) => {
                match reimport(engine, data, service, &signals, &stop).await {
                    Ok(Imported::Start(start)) => *start,
                    Ok(Imported::Signalled) => return Ok(0),
                    Ok(Imported::Failed(why)) => return Ok(park(service, &signals, why).await),
                    Err(error) => {
                        let why = format!(
                            "{}; the re-import could not begin: {error:#}",
                            describe(&stop)
                        );
                        return Ok(park(service, &signals, why).await);
                    }
                }
            }
            (Begin::Reimport { why: unusable }, _) => {
                match reimport_state_of(engine, data, service, &signals, &unusable).await {
                    Ok(Imported::Start(start)) => *start,
                    Ok(Imported::Signalled) => return Ok(0),
                    Ok(Imported::Failed(why)) => return Ok(park(service, &signals, why).await),
                    Err(error) => {
                        let why = format!(
                            "the state on disk cannot be used ({unusable}); the import could not begin: {error:#}"
                        );
                        return Ok(park(service, &signals, why).await);
                    }
                }
            }
            (Begin::Park { stop }, _) => return Ok(park(service, &signals, describe(&stop)).await),
            (Begin::Refuse, _) | (Begin::Resume, None) => {
                let why = "the data directory holds a log or other files and no state to start from; \
                           not importing over them";
                return Ok(park(service, &signals, why.into()).await);
            }
        };
        service.set_phase(ServicePhase::Running);
        let report = match engine.run(start, signals.clone()).await {
            Err(error) if error.downcast_ref::<CannotBegin>().is_some() => {
                let why = format!("the run cannot begin: {error:#}");
                return Ok(park(service, &signals, why).await);
            }
            ran => ran?,
        };
        if let Some(stopped) = report.stopped_on() {
            error!(block = stopped.block, tx = %stopped.tx_hash, cause = %stopped.cause, "the run stopped on a cause");
            caused = Some(stopped.clone());
            continue;
        }
        if *signals.borrow() > 0 {
            info!(
                blocks = report.blocks(),
                end_block = report.end_block(),
                "stopped"
            );
            return Ok(0);
        }
        // Ended by itself, not on a cause: not the loop's to repair. The state it left resumes at the next start.
        warn!(
            code = report.exit_code(),
            "the run ended without being told to and without a cause"
        );
        return Ok(report.exit_code().max(1));
    }
}

/// `text` as a part of a file name: the reducer string comes from a file's header, and a `/` in it or a length past
/// the file system's would stop the repair. What is not a letter, a digit, `.`, `+` or `-` becomes `_`; at most 64.
fn file_safe(text: &str) -> String {
    text.chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The repair of a state this run cannot use (another reducer wrote it, or it was imported under another config):
/// keeps its snapshot aside, imports. Not counted in the budget: the import is of this build's state under this
/// config, which no later start refuses. The kept copy's name says why and, for a config, holds the block of the first
/// state refused, so that a second change keeps a copy of its own: the own snapshot's when it was refused, else the
/// log's. The file kept is `state.snap` as it was (nothing when absent).
async fn reimport_state_of<E: Engine>(
    engine: &mut E,
    data: &DataDir,
    service: &Service,
    signals: &watch::Receiver<u32>,
    why: &Unusable,
) -> eyre::Result<Imported<<E::Dapp as Dapp>::State>> {
    let name = match why {
        Unusable::Reducer { found, .. } => format!("written-by-{}", file_safe(found)),
        Unusable::Config { block, .. } => format!("config-changed-{block}"),
    };
    data.keep_aside_as(&name)
        .wrap_err("keeping the refused state aside")?;
    error!(%why, "the state on disk cannot be used: importing the chain's state again");
    Ok(import(engine, service, signals, Some(why.to_string())).await)
}

/// The repair of a stop: counts the import in the budget, keeps the stopped state aside, imports. The
/// budget is written first, so that an import that never ends is spent all the same.
async fn reimport<E: Engine>(
    engine: &mut E,
    data: &DataDir,
    service: &Service,
    signals: &watch::Receiver<u32>,
    stop: &Stop,
) -> eyre::Result<Imported<<E::Dapp as Dapp>::State>> {
    // Aside first: a state that cannot be kept must not cost a unit of the budget.
    data.keep_aside(stop)
        .wrap_err("keeping the stopped state aside")?;
    let mut budget = Budget::load(&data.recovery())?;
    budget.record(&data.recovery(), SystemTime::now())?;
    service.reimports.fetch_add(1, Ordering::Relaxed);
    error!(
        block = stop.block,
        cause = %stop.cause,
        imports_in_the_last_day = budget.len(),
        "importing the chain's state again after a stop on a cause"
    );
    Ok(import(
        engine,
        service,
        signals,
        Some("after a stop on a cause".into()),
    )
    .await)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn index_progress_moves_the_covered_block_and_counts_no_pass() {
        let service = Service::default();
        service.index_progressed(42);
        service.index_progressed(41);
        let f = service.figures();
        assert_eq!((f.index_covered_block, f.index_passes), (42, 0));
    }

    #[test]
    fn a_reducer_string_makes_a_file_name_that_holds() {
        assert_eq!(
            file_safe("0.1.0+contracts-v0.1.31+state-5"),
            "0.1.0+contracts-v0.1.31+state-5"
        );
        assert_eq!(file_safe("../a/b c"), ".._a_b_c");
        assert_eq!(file_safe(&"x".repeat(300)).len(), 64);
    }

    /// A snapshot or a kept copy that cannot be looked at is the disk's error: the snapshot is not taken for "nothing
    /// to keep" before an import replaces it, and a kept copy is not taken for "not kept yet" and written over.
    #[cfg(unix)]
    #[test]
    fn a_path_that_cannot_be_looked_at_is_an_error_and_not_nothing_to_keep() {
        let dir = tempfile::tempdir().unwrap();
        let data = DataDir(dir.path().to_path_buf());
        // A link to itself: looking at it fails with ELOOP, which is not "not found".
        std::os::unix::fs::symlink(data.snapshot(), data.snapshot()).unwrap();
        let error = data.keep_aside_as("kept").unwrap_err();
        assert_ne!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(error.to_string().contains("state.snap"), "{error}");
        std::fs::remove_file(data.snapshot()).unwrap();
        std::fs::write(data.snapshot(), b"state").unwrap();
        let to = dir.path().join("state.snap.kept");
        std::os::unix::fs::symlink(&to, &to).unwrap();
        data.keep_aside_as("kept").unwrap_err();
        assert!(
            to.symlink_metadata().unwrap().is_symlink(),
            "left as it was"
        );
    }

    /// A dangling symlink at the kept name is not there (`try_exists` follows it) and `hard_link` fails, so the copy
    /// runs.
    #[cfg(unix)]
    #[test]
    fn a_snapshot_is_copied_whole_where_a_link_cannot_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let data = DataDir(dir.path().to_path_buf());
        std::fs::write(data.snapshot(), b"state").unwrap();
        let to = dir.path().join("state.snap.kept");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &to).unwrap();
        data.keep_aside_as("kept").unwrap();
        assert!(!to.symlink_metadata().unwrap().is_symlink());
        assert_eq!(std::fs::read(&to).unwrap(), b"state");
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["state.snap", "state.snap.kept"]);
    }
}
