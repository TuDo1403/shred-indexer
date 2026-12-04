//! The account history service, which `serve` runs on a task beside the run: it answers `503 starting` until it has
//! opened the log, and it cannot end the process.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use risex_api::{ApiError, Limits, Source};
use risex_index::{INDEX_DIR, Index};
use tokio::{net::TcpListener, sync::watch};
use tracing::{error, info, warn};

use crate::{
    api::{ApiConfig, handle, refresher},
    waiting::openable,
};
use rise_engine::{
    serve::{Reply, serve_with},
    service::Service,
};

/// The history service, stopped by [`HistoryService::stop`].
#[derive(Debug)]
pub struct HistoryService {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

/// What the history port answers until the log is open. The body names both things the service waits for, since it is
/// the same for every wait: the writer to open the log, an index that is a store, an open that failed and is tried
/// again, and, for good, a refresher thread that did not start after both were opened (the `error` line says so).
fn starting() -> Reply {
    Reply {
        code: "503 Service Unavailable",
        content_type: "text/plain; charset=utf-8",
        body: "starting: waiting to open the log and the index\n".to_owned(),
        headers: vec![("Retry-After", "5".to_owned())],
    }
}

/// Starts the history service on `listener`, bound by the caller so that the port is taken at the start of the
/// process: until the service has opened the log, its index and its state engine read-only, as `shred-indexer api`
/// does, every request is `503 starting`. It looks every half second for an index that is a store and a log the writer
/// has opened, and opens only then (a failed open waits longer each time). What it does is counted in `service`
/// (`shred_indexer_history_serving`, which is 0 until the open succeeds, `shred_indexer_history_refresh_failures_total`
/// and `shred_indexer_history_internal_errors_total`, read from the source's own count). `serve` says
/// [`Service::history_waits`] itself where it binds the port, so that the 0 is there through the node's wait and the
/// import; saying it again here is harmless, and a caller that did not has the figure from here.
pub fn spawn_history(
    listener: TcpListener,
    log: PathBuf,
    limits: Limits,
    config: ApiConfig,
    service: Arc<Service>,
) -> HistoryService {
    service.history_waits();
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(async move {
        let source: Arc<OnceLock<Arc<Source>>> = Arc::default();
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
                            Some(source) => handle(Arc::clone(source), config, target).await,
                            None => starting(),
                        }
                    }
                },
            )
        };
        let opening = open_when_ready(&log, limits, config.refresh, &source, &service, stopped);
        let ((), refresher) = tokio::join!(serving, opening);
        if let Some((done, thread)) = refresher {
            done.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
    });
    HistoryService { stop, task }
}

/// Waits for the log to be [`ready`], opens the source into `slot` and starts its refresher, which counts a refresh
/// that fails in `service`; `None` if told to stop first. The service is told it serves just before the slot is filled.
async fn open_when_ready(
    log: &Path,
    limits: Limits,
    refresh: Duration,
    slot: &Arc<OnceLock<Arc<Source>>>,
    service: &Arc<Service>,
    mut stopped: watch::Receiver<bool>,
) -> Option<(Arc<AtomicBool>, JoinHandle<()>)> {
    let dir = log.to_owned();
    let source = retry_open(
        || ready(log),
        move || Source::open(&dir, limits.clone()).map_err(|error| error.to_string()),
        |error| {
            warn!(
                %error,
                "the history service cannot open the log yet; retrying, up to {} s apart",
                LONGEST_RETRY_WAIT.as_secs()
            );
        },
        &mut stopped,
    )
    .await?;
    let source = Arc::new(source);
    let done = Arc::new(AtomicBool::new(false));
    let failed = Arc::clone(service);
    let thread = match refresher(Arc::clone(&source), refresh, Arc::clone(&done), move || {
        failed.history_refresh_failed();
    }) {
        Ok(thread) => thread,
        Err(error) => {
            error!(%error, "the history service's refresher thread did not start: it stays down");
            return None;
        }
    };
    // The figure first: a request answered from the filled slot must not find it at 0. The internal errors are the read
    // layer's own count, read at each scrape and not kept: weakly, so that `/metrics` does not hold the source (its
    // cache and its secondary store) once the service has stopped.
    let counted = Arc::downgrade(&source);
    service.history_counts_internal_errors(move || {
        counted
            .upgrade()
            .map_or(0, |source| source.error_count(ApiError::INTERNAL))
    });
    service.history_opened();
    let _ = slot.set(source);
    info!(log = %log.display(), "the account history service is serving");
    Some((done, thread))
}

/// Whether the log is worth opening now, by a few stats and nothing listed or read (it runs every half second until it
/// says yes). The index must be a store ([`Index::exists`]), which `Index::open_read_only`, the first thing
/// `Source::open` does, needs: a look before `RocksDB` has written `IDENTITY` finds a directory that is not one yet,
/// and one later in the creation says yes and the open fails once, which the retry handles. The writer must have opened
/// the log ([`openable`]), as the builder waits for that too: the run does it after an import that takes minutes, and a
/// service opened before it would find no log (the log it holds may still have no block). An index that cannot be
/// looked at is let through as a log is, for the open to say what the disk said.
fn ready(log: &Path) -> bool {
    Index::exists(&log.join(INDEX_DIR)).unwrap_or(true) && openable(log)
}

/// The wait after a failed open starts at this and doubles up to [`LONGEST_RETRY_WAIT`]; the wait for a log that is not
/// ready is this too.
const FIRST_WAIT: Duration = Duration::from_millis(500);

/// An open of a ready log that fails has read the segment heads up to the damaged one (a healthy open reads them all):
/// 406 to 429 ms, measured on a log of 19,000 one-block segments beside an index built in a second. The open of the
/// index adds its own cost. What a builder's pass adds to it is measured, and its log is capped (`risex-index`'s reader
/// module); what grows with the size of the index is not measured here (no large store exists to measure). The failure
/// can stand for as long as the process runs (a damaged sealed head), so the wait stops growing here whatever that cost
/// is: on the measured figures one try per 60 s is about 0.7 % of a core. The start does not pay for it: a log that is
/// not ready is looked at every [`FIRST_WAIT`] and not opened, so the wait grows only after an open that was tried and
/// failed.
const LONGEST_RETRY_WAIT: Duration = Duration::from_secs(60);

/// `error` without the name of the secondary store a try made, `secondary-<pid>-<n>` (`risex-index`'s `secondary_dir`):
/// `n` counts the tries, so the same failure to make that directory (an `index/` the process may not write to) names a
/// new one at each, and would read as a new failure each time.
fn without_try(error: &str) -> String {
    const NAME: &str = "secondary-";
    let (mut kind, mut rest) = (String::new(), error);
    while let Some(at) = rest.find(NAME) {
        kind.push_str(&rest[..at]);
        let after = &rest[at + NAME.len()..];
        let name = after.find(|c: char| !(c.is_ascii_digit() || c == '-'));
        rest = &after[name.unwrap_or(after.len())..];
    }
    kind.push_str(rest);
    kind
}

/// Calls `open` on a blocking thread every time `ready` says it may, until it succeeds; `None` if told to stop first.
/// After a failure the wait doubles up to [`LONGEST_RETRY_WAIT`]. `report` gets the error when it is of a different
/// kind than the last, which is the error without the name of the store the try made ([`without_try`]): an operator
/// needs the first failure and each change, not a line every retry. A look at a log that is not ready starts both
/// again: nothing was listed then, and what fails next is a new failure.
async fn retry_open<T: Send + 'static>(
    ready: impl Fn() -> bool,
    open: impl Fn() -> Result<T, String> + Clone + Send + 'static,
    mut report: impl FnMut(&str),
    stopped: &mut watch::Receiver<bool>,
) -> Option<T> {
    let (mut wait, mut last) = (FIRST_WAIT, None);
    loop {
        let delay = if ready() {
            let error = match tokio::task::spawn_blocking(open.clone()).await {
                Ok(Ok(opened)) => return Some(opened),
                Ok(Err(error)) => error,
                // The open panicked (its `JoinError` text has the task's id, which would differ at each retry).
                Err(_) => "the open panicked".to_owned(),
            };
            let kind = without_try(&error);
            if last.as_ref() != Some(&kind) {
                report(&error);
                last = Some(kind);
            }
            let delay = wait;
            wait = (wait * 2).min(LONGEST_RETRY_WAIT);
            delay
        } else {
            (wait, last) = (FIRST_WAIT, None);
            FIRST_WAIT
        };
        tokio::select! {
            _ = stopped.wait_for(|stop| *stop) => return None,
            () = tokio::time::sleep(delay) => {}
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::{Mutex, atomic::AtomicU32};

    use rise_log::{OPEN_FILE, SEGMENTS_DIR};

    use super::*;

    /// An open that always fails, counting its calls; the error names the call's kind: `damaged head` for the
    /// first four calls, `damaged open file` after them.
    fn failing(calls: &Arc<AtomicU32>) -> impl Fn() -> Result<(), String> + Clone + Send + 'static {
        let calls = Arc::clone(calls);
        move || match calls.fetch_add(1, Ordering::Relaxed) {
            0..4 => Err("damaged head".into()),
            _ => Err("damaged open file".into()),
        }
    }

    /// The check is made on two paths: a log is not ready while its index is a directory and not yet a store, and a
    /// store is not enough without the segments directory.
    #[test]
    fn a_log_is_ready_when_its_index_is_a_store_and_it_has_segments() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path();
        assert!(!ready(log));
        std::fs::create_dir_all(log.join(INDEX_DIR)).unwrap();
        std::fs::create_dir_all(log.join(SEGMENTS_DIR)).unwrap();
        assert!(!ready(log), "an index directory that is not a store");
        std::fs::remove_dir(log.join(SEGMENTS_DIR)).unwrap();
        drop(Index::open(&log.join(INDEX_DIR)).unwrap());
        assert!(!ready(log), "a store and no segments directory");
        std::fs::create_dir_all(log.join(SEGMENTS_DIR)).unwrap();
        assert!(ready(log));
    }

    /// The writer has opened a log by either of its marks (`rise_log::is_log`), and a directory that cannot be looked
    /// at is not "no log yet": it is let through, for the open to say what the disk said.
    #[test]
    fn the_open_segment_alone_is_a_log_and_a_disk_error_is_not_no_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path();
        drop(Index::open(&log.join(INDEX_DIR)).unwrap());
        assert!(!ready(log));
        std::fs::write(log.join(OPEN_FILE), b"").unwrap();
        assert!(ready(log), "the open segment alone");
        std::fs::remove_file(log.join(OPEN_FILE)).unwrap();
        // A link to itself: looking at `segments` fails with ELOOP, which is not "not found".
        std::os::unix::fs::symlink(SEGMENTS_DIR, log.join(SEGMENTS_DIR)).unwrap();
        assert!(ready(log), "a directory that cannot be looked at");
    }

    /// The same for the index: a store that cannot be looked at is let through, and one not found is not ready.
    #[test]
    fn an_index_that_cannot_be_looked_at_is_not_no_index() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path();
        std::fs::create_dir_all(log.join(SEGMENTS_DIR)).unwrap();
        assert!(!ready(log), "no index directory");
        // A link to itself: looking at `index/IDENTITY` fails with ELOOP, which is not "not found".
        std::os::unix::fs::symlink(INDEX_DIR, log.join(INDEX_DIR)).unwrap();
        assert!(ready(log), "an index that cannot be looked at");
        // The log's own error still decides when the index is fine.
        std::fs::remove_file(log.join(INDEX_DIR)).unwrap();
        std::fs::remove_dir(log.join(SEGMENTS_DIR)).unwrap();
        std::os::unix::fs::symlink(INDEX_DIR, log.join(INDEX_DIR)).unwrap();
        assert!(!ready(log), "no segments: not yet, whatever the index says");
    }

    /// What `retry_open` reports, as the test reads it.
    type Said = Arc<Mutex<Vec<String>>>;

    fn recorder(reported: &Said) -> impl FnMut(&str) + use<> {
        let reported = Arc::clone(reported);
        move |error| reported.lock().unwrap().push(error.to_owned())
    }

    /// After a failed open the wait doubles from half a second to a minute, and the error is reported once per kind.
    #[tokio::test(start_paused = true)]
    async fn a_failed_open_waits_twice_as_long_each_time_up_to_a_minute() {
        let calls = Arc::new(AtomicU32::new(0));
        let reported = Said::default();
        let (stop, mut stopped) = watch::channel(false);
        let (open, report) = (failing(&calls), recorder(&reported));
        let task =
            tokio::spawn(async move { retry_open(|| true, open, report, &mut stopped).await });
        // The opens are at 0, 0.5, 1.5, 3.5, 7.5, 15.5, 31.5, 63.5, 123.5 and 183.5 s: the waits are 0.5, 1, 2, 4, 8,
        // 16, 32 and then 60 s (not 64 and 128).
        let mut now = Duration::ZERO;
        for (at, opens) in [
            (0.1, 1),
            (0.6, 2),
            (1.6, 3),
            (3.6, 4),
            (7.6, 5),
            (15.6, 6),
            (31.6, 7),
            (63.6, 8),
            (123.6, 9),
            (183.6, 10),
        ] {
            let at = Duration::from_secs_f64(at);
            tokio::time::sleep(at - now).await;
            now = at;
            assert_eq!(calls.load(Ordering::Relaxed), opens, "at {at:?}");
        }
        let _ = stop.send(true);
        assert!(task.await.unwrap().is_none());
        assert_eq!(
            *reported.lock().unwrap(),
            ["damaged head", "damaged open file"]
        );
    }

    /// The open of an `index/` the process may not write to fails naming a new `secondary-<pid>-<n>` at each try: it is
    /// one failure, reported once; a different one after it is reported too.
    #[test]
    fn a_failure_that_names_a_new_secondary_store_at_each_try_is_reported_once() {
        let denied = |n: u32| {
            format!(
                "IO error: While mkdir if missing: /data/log/index/secondary-7-{n}: Permission denied"
            )
        };
        assert_eq!(without_try(&denied(0)), without_try(&denied(41)));
        assert_ne!(without_try(&denied(0)), without_try("damaged head"));
        assert_eq!(without_try("damaged head"), "damaged head");
    }

    /// The error `risex-index` really gives for an `index/` the process may not write to, twice: it names a new
    /// secondary store at each try, and `without_try` makes the two one. A rename of that store's directory in
    /// `risex-index` that `without_try` does not know fails here, not in a deployment whose volume has another owner.
    #[test]
    fn the_real_error_of_an_unwritable_index_is_the_same_at_every_try() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join(INDEX_DIR);
        drop(Index::open(&store).unwrap());
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o555)).unwrap();
        let tries: Vec<_> = (0..2).map(|_| Index::open_read_only(&store)).collect();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A process that may write anywhere (root) opens it: nothing to compare.
        let [Err(first), Err(second)] = <[_; 2]>::try_from(tries).unwrap() else {
            return;
        };
        let (first, second) = (first.to_string(), second.to_string());
        assert_ne!(first, second, "each try names its own store");
        assert_eq!(
            without_try(&first),
            without_try(&second),
            "{first} / {second}"
        );
    }

    /// [`without_try`] where it is used: five tries that fail alike are one report, and the change to another failure
    /// is a second.
    #[tokio::test(start_paused = true)]
    async fn tries_that_fail_alike_but_for_the_name_of_their_store_are_one_report() {
        let calls = Arc::new(AtomicU32::new(0));
        let reported = Said::default();
        let (stop, mut stopped) = watch::channel(false);
        let (report, count) = (recorder(&reported), Arc::clone(&calls));
        let open = move || -> Result<(), String> {
            match count.fetch_add(1, Ordering::Relaxed) {
                n @ 0..5 => Err(format!("mkdir /data/log/index/secondary-7-{n}: denied")),
                _ => Err("damaged head".to_owned()),
            }
        };
        let task =
            tokio::spawn(async move { retry_open(|| true, open, report, &mut stopped).await });
        // Opens at 0, 0.5, 1.5, 3.5, 7.5 and 15.5 s: the sixth is the other failure.
        tokio::time::sleep(Duration::from_secs(16)).await;
        assert_eq!(calls.load(Ordering::Relaxed), 6);
        let _ = stop.send(true);
        assert!(task.await.unwrap().is_none());
        assert_eq!(
            *reported.lock().unwrap(),
            [
                "mkdir /data/log/index/secondary-7-0: denied",
                "damaged head"
            ]
        );
    }

    /// A log that is not ready is looked at every half second, for as long as it is not, and never opened: the
    /// wait does not grow, so an index that becomes readable is opened within half a second.
    #[tokio::test(start_paused = true)]
    async fn a_log_that_is_not_ready_is_looked_at_every_half_second_and_never_opened() {
        let (looks, opens) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let (stop, mut stopped) = watch::channel(false);
        let (seen, tried) = (Arc::clone(&looks), failing(&opens));
        let task = tokio::spawn(async move {
            let ready = || seen.fetch_add(1, Ordering::Relaxed) >= 240;
            retry_open(ready, tried, |_| {}, &mut stopped).await
        });
        // Looks at 0, 0.5, ... 119 s are 239, and no open among them.
        tokio::time::sleep(Duration::from_millis(119_100)).await;
        assert_eq!(looks.load(Ordering::Relaxed), 239);
        assert_eq!(opens.load(Ordering::Relaxed), 0);
        // The log is ready at the look at 120 s: opened at once, not up to a minute later.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        assert_eq!(looks.load(Ordering::Relaxed), 241);
        assert_eq!(opens.load(Ordering::Relaxed), 1);
        let _ = stop.send(true);
        assert!(task.await.unwrap().is_none());
    }

    /// While the log is not ready nothing is opened, and the wait and the last error start again: a log that
    /// appears after a long failure is tried at once, and its first failure is reported again.
    #[tokio::test(start_paused = true)]
    async fn a_log_that_is_not_ready_resets_the_wait_and_the_last_error() {
        let calls = Arc::new(AtomicU32::new(0));
        let ready = Arc::new(AtomicBool::new(true));
        let reported = Said::default();
        let (stop, mut stopped) = watch::channel(false);
        let (open, flag, report) = (failing(&calls), Arc::clone(&ready), recorder(&reported));
        let task = tokio::spawn(async move {
            retry_open(|| flag.load(Ordering::Relaxed), open, report, &mut stopped).await
        });
        // Opens at 0, 0.5 and 1.5 s; the next would be at 3.5 s, with the log gone from 2 s.
        tokio::time::sleep(Duration::from_secs(2)).await;
        ready.store(false, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(1_750)).await;
        ready.store(true, Ordering::Relaxed);
        // The 3.5 s look finds nothing and waits half a second, so the log is opened at 4 s and again at 4.5 s.
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        // The error of the open at 4 s is the one of 1.5 s, and is reported again.
        assert_eq!(*reported.lock().unwrap(), ["damaged head", "damaged head"]);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        let _ = stop.send(true);
        assert!(task.await.unwrap().is_none());
    }
}
