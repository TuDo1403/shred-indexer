//! What `serve` runs beside the run: the index builder on a thread of its own and the account history service on
//! a task. Neither can end the process: a builder pass that fails (or panics) is logged and counted and tried
//! again at the next pass, and the history service answers `503 starting` until the index it reads exists.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use rise_log::{Reader, SEGMENTS_DIR};
use risex_api::{Limits, Source};
use risex_index::{INDEX_DIR, Index, IndexError, Table, build::build_index_with};
use tokio::{net::TcpListener, sync::watch};
use tracing::{error, info, warn};

use crate::api::{ApiConfig, handle, refresher};
use rise_engine::{
    serve::{Reply, serve_with},
    service::Service,
};

/// The index builder's thread, stopped by [`Builder::stop_within`].
#[derive(Debug)]
pub struct Builder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Starts the builder: every `idle`, one pass over the sealed segments of `log` that the index lacks. Until
/// the log has a sealed segment it touches nothing: opening the index makes a directory in the log, and a log
/// directory with something in it is not an empty data directory to a start.
pub fn spawn_builder(
    log: PathBuf,
    idle: Duration,
    service: Arc<Service>,
) -> std::io::Result<Builder> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("index-builder".into())
        .spawn(move || {
            // What the passes keep: the store, and the listing of the log, which a pass refreshes and does not open
            // whole again.
            let (mut index, mut listing) = (None, None);
            while !flag.load(Ordering::Relaxed) {
                if log.join(SEGMENTS_DIR).is_dir() {
                    pass(&log, &mut index, &mut listing, idle, &flag, &service);
                }
                wait(idle, &flag);
            }
        })?;
    Ok(Builder {
        stop,
        thread: Some(thread),
    })
}

/// One pass, whatever it does: counted, never propagated. A panic is a failed pass too, and the store and the
/// listing are opened afresh at the next one.
fn pass(
    log: &Path,
    index: &mut Option<Index>,
    listing: &mut Option<Reader>,
    idle: Duration,
    stop: &AtomicBool,
    service: &Service,
) {
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<u64, IndexError> {
        let index = match index {
            Some(index) => index,
            None => index.insert(Index::open(&log.join(INDEX_DIR))?),
        };
        // A rebuild's replay pass can take an hour: the gauge follows it batch by batch. A coverage error here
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
        build_index_with(index, log, true, idle, stop, listing, &mut progress)?;
        Ok(index
            .coverage(Table::Txh)?
            .last()
            .map_or(0, |&(_, last)| last))
    }));
    match result {
        Ok(Ok(covered)) => service.index_passed(covered),
        Ok(Err(error)) => {
            warn!(%error, "an index pass failed; trying again at the next one");
            service.index_failed();
        }
        Err(_) => {
            error!("the index builder panicked; opening the index afresh at the next pass");
            *index = None;
            *listing = None;
            service.index_failed();
        }
    }
}

/// Sleeps `idle`, in slices short enough to see `stop`.
fn wait(idle: Duration, stop: &AtomicBool) {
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

/// The history service, stopped by [`HistoryService::stop`].
#[derive(Debug)]
pub struct HistoryService {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

/// What the history port answers until its index exists.
fn starting() -> Reply {
    Reply {
        code: "503 Service Unavailable",
        content_type: "text/plain; charset=utf-8",
        body: "starting: waiting for the index\n".to_owned(),
        headers: vec![("Retry-After", "5".to_owned())],
    }
}

/// Starts the history service on `listener`, bound by the caller so that the port is taken at the start of the
/// process: until `<log>/index` exists every request is `503 starting`; then the service opens the log, its
/// index and its state engine read-only, as `shred-indexer api` does, and answers.
pub fn spawn_history(
    listener: TcpListener,
    log: PathBuf,
    limits: Limits,
    config: ApiConfig,
    refresh: Duration,
) -> HistoryService {
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(async move {
        let source: Arc<OnceLock<Arc<Source>>> = Arc::default();
        let timeout = limits.request_timeout;
        let serving = {
            let (source, mut stopped) = (Arc::clone(&source), stopped.clone());
            serve_with(
                listener,
                config.max_connections,
                async move {
                    let _ = stopped.wait_for(|stop| *stop).await;
                },
                move |target| {
                    let source = Arc::clone(&source);
                    async move {
                        match source.get() {
                            Some(source) => {
                                handle(Arc::clone(source), config, timeout, target).await
                            }
                            None => starting(),
                        }
                    }
                },
            )
        };
        let opening = open_when_ready(&log, limits, refresh, &source, stopped);
        let ((), refresher) = tokio::join!(serving, opening);
        if let Some((done, thread)) = refresher {
            done.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
    });
    HistoryService { stop, task }
}

/// Waits for `<log>/index`, opens the source into `slot` and starts its refresher; `None` if told to stop first.
async fn open_when_ready(
    log: &Path,
    limits: Limits,
    refresh: Duration,
    slot: &Arc<OnceLock<Arc<Source>>>,
    mut stopped: watch::Receiver<bool>,
) -> Option<(Arc<AtomicBool>, JoinHandle<()>)> {
    // Failed attempts so far: one is said at once and then one a minute (the wait below is half a second), since a log
    // that is not ready can stay that way for as long as an import takes.
    let mut failures = 0u32;
    loop {
        // The index directory can exist long before the log does (the `index` container makes it at once, an import
        // takes minutes): opening a log with no segment fails, so wait for the first as the builder does.
        if log.join(INDEX_DIR).is_dir() && log.join(SEGMENTS_DIR).is_dir() {
            let (dir, limits) = (log.to_owned(), limits.clone());
            let error = match tokio::task::spawn_blocking(move || Source::open(&dir, limits)).await
            {
                Ok(Ok(source)) => {
                    let source = Arc::new(source);
                    let done = Arc::new(AtomicBool::new(false));
                    let thread = match refresher(Arc::clone(&source), refresh, Arc::clone(&done)) {
                        Ok(thread) => thread,
                        Err(error) => {
                            error!(%error, "the history service's refresher thread did not start: it stays down");
                            return None;
                        }
                    };
                    let _ = slot.set(source);
                    info!(log = %log.display(), "the account history service is serving");
                    return Some((done, thread));
                }
                Ok(Err(error)) => error.to_string(),
                // The open panicked.
                Err(error) => error.to_string(),
            };
            if failures.is_multiple_of(120) {
                warn!(%error, failures, "the history service cannot open the log yet");
            }
            failures += 1;
        }
        tokio::select! {
            _ = stopped.wait_for(|stop| *stop) => return None,
            () = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
    }
}

impl HistoryService {
    /// Stops serving and waits up to `limit` for the task.
    pub async fn stop(self, limit: Duration) {
        let _ = self.stop.send(true);
        if tokio::time::timeout(limit, self.task).await.is_err() {
            warn!("the history service did not stop in time");
        }
    }
}
