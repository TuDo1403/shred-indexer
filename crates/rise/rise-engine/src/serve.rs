//! The metrics and health endpoint: `GET /metrics` and `GET /healthz`, on a plain `TcpListener`.
//!
//! The port faces a network, so every request is bounded: its first line is read within 4,096 bytes
//! and [`READ_TIMEOUT`] altogether (a client that sends a byte a second is cut at the same time as one that
//! sends nothing), at most `MAX_CONNECTIONS` are served at once and a connection past that is dropped at
//! accept, nothing a client sends is kept, and every answer is followed by a close. Each connection runs on
//! its own task of the main runtime, never on the pending thread.

use std::{future::Future, sync::Arc, time::Duration};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore},
};
use tracing::warn;

use crate::{
    metrics::{render, render_index},
    service::{Service, ServicePhase},
    status::{Health, HealthLimits, Snapshot, Status},
};

/// The most bytes of a request that are read; a longer first line is refused.
const MAX_REQUEST: usize = 4_096;

/// How long a client has to send its request line, and how long an answer may take to be taken.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Connections served at once.
pub(crate) const MAX_CONNECTIONS: usize = 16;

/// What a request line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    /// `GET` of this path, query removed.
    Get(String),
    /// Another method.
    Other,
    /// Not a request line, or too long a one.
    Bad,
}

/// A request line as read: the whole target of a `GET`, query included.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    /// `GET` of this path and query.
    Get(String),
    /// Another method.
    Other,
    /// Not a request line, or too long a one.
    Bad,
}

/// Reads the first line of a request from `reader`, at most 4,096 bytes of it. Whatever follows
/// the line is not read.
pub(crate) async fn read_target(reader: &mut (impl AsyncRead + Unpin)) -> Target {
    let mut buf = [0u8; MAX_REQUEST];
    let mut len = 0;
    while !buf[..len].contains(&b'\n') {
        if len == buf.len() {
            return Target::Bad;
        }
        match reader.read(&mut buf[len..]).await {
            Ok(0) | Err(_) => return Target::Bad,
            Ok(n) => len += n,
        }
    }
    let Ok(line) = std::str::from_utf8(&buf[..len]) else {
        return Target::Bad;
    };
    let mut parts = line.lines().next().unwrap_or("").split(' ');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("GET"), Some(target), Some(version)) if version.starts_with("HTTP/1.") => {
            Target::Get(target.to_owned())
        }
        (Some(method), Some(_), Some(version))
            if !method.is_empty() && version.starts_with("HTTP/1.") =>
        {
            Target::Other
        }
        _ => Target::Bad,
    }
}

impl From<Target> for Request {
    /// The request without its query: the metrics endpoint has none.
    fn from(target: Target) -> Self {
        match target {
            Target::Get(target) => Self::Get(target.split('?').next().unwrap_or("").to_owned()),
            Target::Other => Self::Other,
            Target::Bad => Self::Bad,
        }
    }
}

/// [`read_target`] as the metrics endpoint's request.
#[cfg(test)]
async fn read_request(reader: &mut (impl AsyncRead + Unpin)) -> Request {
    read_target(reader).await.into()
}

const TEXT: &str = "text/plain; charset=utf-8";
const PROMETHEUS: &str = "text/plain; version=0.0.4; charset=utf-8";

/// A status, a content type and a body.
type Answer = (&'static str, &'static str, String);

/// What `/healthz` says for a run's verdict.
fn health_answer(health: Health) -> Answer {
    match health {
        Health::Ok => ("200 OK", TEXT, "ok\n".to_owned()),
        Health::Starting { behind } => (
            "200 OK",
            TEXT,
            format!("starting: {behind} blocks behind\n"),
        ),
        Health::Unhealthy(why) => ("503 Service Unavailable", TEXT, why.join("\n") + "\n"),
    }
}

/// The answer to a request that no endpoint takes.
fn refusal(request: &Request) -> Answer {
    match request {
        Request::Get(_) => ("404 Not Found", TEXT, "not found\n".to_owned()),
        Request::Other => ("405 Method Not Allowed", TEXT, "GET only\n".to_owned()),
        Request::Bad => ("400 Bad Request", TEXT, "bad request\n".to_owned()),
    }
}

/// The status, content type and body of the answer to `request`.
fn answer(request: &Request, status: &Status, limits: &HealthLimits) -> Answer {
    match request {
        Request::Get(path) if path == "/metrics" => ("200 OK", PROMETHEUS, render(&status.read())),
        Request::Get(path) if path == "/healthz" => health_answer(status.read().health(limits)),
        other => refusal(other),
    }
}

/// [`answer`] for `serve`: `/livez` is 200 whenever the process answers at all, in every phase, so that a pod
/// that is importing or parked is not killed; `/healthz` says the phase until a run is going, and then the
/// run's own verdict; `/metrics` is the run's figures with the service's.
fn answer_service(request: &Request, service: &Service, limits: &HealthLimits) -> Answer {
    const NOT_READY: &str = "503 Service Unavailable";
    match request {
        Request::Get(path) if path == "/livez" => ("200 OK", TEXT, "alive\n".to_owned()),
        Request::Get(path) if path == "/metrics" => {
            let mut snapshot = service.status().map_or_else(
                || Snapshot {
                    contracts_label: service.contracts_label(),
                    ..Snapshot::default()
                },
                |status| status.read(),
            );
            snapshot.service = service.figures();
            ("200 OK", PROMETHEUS, render(&snapshot))
        }
        Request::Get(path) if path == "/healthz" => match service.phase() {
            ServicePhase::Starting => (
                NOT_READY,
                TEXT,
                "starting: choosing the starting state\n".into(),
            ),
            ServicePhase::Importing { reimport } => {
                let why = reimport
                    .as_ref()
                    .map_or_else(String::new, |why| format!(" ({why})"));
                (
                    NOT_READY,
                    TEXT,
                    format!("importing the chain's state{why}\n"),
                )
            }
            ServicePhase::Parked(why) => (NOT_READY, TEXT, format!("parked: {why}\n")),
            ServicePhase::Running => service.status().map_or_else(
                || ("200 OK", TEXT, "starting: 0 blocks behind\n".to_owned()),
                |status| health_answer(status.read().health(limits)),
            ),
        },
        other => refusal(other),
    }
}

/// What a handler answers with.
#[derive(Debug)]
pub struct Reply {
    /// The status line's code and reason, for example `200 OK`.
    pub code: &'static str,
    /// The `Content-Type`.
    pub content_type: &'static str,
    /// The body.
    pub body: String,
    /// More headers, each a name and a value.
    pub headers: Vec<(&'static str, String)>,
}

impl Reply {
    fn render(&self) -> String {
        let extra: String = self
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect();
        format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{}",
            self.code,
            self.content_type,
            self.body.len(),
            self.body
        )
    }
}

/// Serves one connection: reads the request line, has `handler` answer it, closes. A client that is too slow
/// is closed without an answer.
async fn serve_connection<H, Fut>(mut conn: TcpStream, handler: H, _permit: OwnedSemaphorePermit)
where
    H: Fn(Target) -> Fut,
    Fut: Future<Output = Reply>,
{
    let Ok(target) = tokio::time::timeout(READ_TIMEOUT, read_target(&mut conn)).await else {
        return;
    };
    let response = handler(target).await.render();
    // A client that does not take the answer is not waited for either.
    let _ = tokio::time::timeout(READ_TIMEOUT, async {
        let _ = conn.write_all(response.as_bytes()).await;
        let _ = conn.shutdown().await;
    })
    .await;
}

/// Accepts connections on `listener` until `stop` resolves, serving each as above with `handler`. At most
/// `max_connections` at once: one more is closed as it is accepted. The request line, its size and time, the
/// close after every answer and the cap are the same for every endpoint that uses this.
///
/// # Panics
/// If `max_connections` is above [`Semaphore::MAX_PERMITS`], the most permits tokio's semaphore, which counts the
/// connections, can hold (`usize::MAX >> 3`). No caller has a reason to name that many: the one that takes the number
/// from an operator refuses it at its start.
pub async fn serve_with<H, Fut>(
    listener: TcpListener,
    max_connections: usize,
    stop: impl Future<Output = ()>,
    handler: H,
) where
    H: Fn(Target) -> Fut + Clone + Send + 'static,
    Fut: Future<Output = Reply> + Send + 'static,
{
    let permits = Arc::new(Semaphore::new(max_connections));
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => return,
            accepted = listener.accept() => match accepted {
                Ok((conn, _)) => match Arc::clone(&permits).try_acquire_owned() {
                    Ok(permit) => {
                        tokio::spawn(serve_connection(conn, handler.clone(), permit));
                    }
                    Err(_) => drop(conn),
                },
                Err(error) => {
                    // Out of descriptors, most likely: wait rather than spin on it.
                    warn!(%error, "a listener could not accept");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }
}

/// The metrics endpoint: [`serve_with`] answering `GET /metrics` and `GET /healthz`, at most
/// `MAX_CONNECTIONS` at once.
pub async fn serve(
    listener: TcpListener,
    status: Arc<Status>,
    limits: HealthLimits,
    stop: impl Future<Output = ()>,
) {
    serve_with(listener, MAX_CONNECTIONS, stop, move |target| {
        let (code, content_type, body) = answer(&Request::from(target), &status, &limits);
        std::future::ready(Reply {
            code,
            content_type,
            body,
            headers: Vec::new(),
        })
    })
    .await;
}

/// [`serve`] for `serve`'s process: `/livez`, `/healthz` and `/metrics` through `service`, at most
/// `MAX_CONNECTIONS` at once.
pub async fn serve_service(
    listener: TcpListener,
    service: Arc<Service>,
    limits: HealthLimits,
    stop: impl Future<Output = ()>,
) {
    serve_with(listener, MAX_CONNECTIONS, stop, move |target| {
        let (code, content_type, body) = answer_service(&Request::from(target), &service, &limits);
        std::future::ready(Reply {
            code,
            content_type,
            body,
            headers: Vec::new(),
        })
    })
    .await;
}

/// [`serve`] for a process that only builds the index: `GET /metrics` says the index builder's figures through
/// `service` and nothing else (no run, so none of the run's), at most `MAX_CONNECTIONS` at once.
pub async fn serve_index(
    listener: TcpListener,
    service: Arc<Service>,
    stop: impl Future<Output = ()>,
) {
    serve_with(listener, MAX_CONNECTIONS, stop, move |target| {
        let (code, content_type, body) = match Request::from(target) {
            Request::Get(path) if path == "/metrics" => {
                ("200 OK", PROMETHEUS, render_index(service.figures()))
            }
            other => refusal(&other),
        };
        std::future::ready(Reply {
            code,
            content_type,
            body,
            headers: Vec::new(),
        })
    })
    .await;
}

/// Stops [`serve_on_thread`]'s listener when dropped, and waits for its thread.
#[derive(Debug)]
pub struct ListenerGuard {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        // The listener also ends when the sender is dropped unsent, so a failed send is no loss.
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// [`serve`] on a thread and a current-thread runtime of its own, named "metrics", so that what a hostile
/// client costs (an accept, a registration and a close for each connection it opens) is paid by that thread
/// and not by the runtime that decodes sealed blocks and reads the shred stream. `listener` is bound by the
/// caller, so an address in use is an error before the run starts.
pub fn serve_on_thread(
    listener: std::net::TcpListener,
    status: Arc<Status>,
    limits: HealthLimits,
) -> std::io::Result<ListenerGuard> {
    on_thread(listener, move |listener, stopped| {
        serve(listener, status, limits, stopped)
    })
}

/// [`serve_service`] on the thread of [`serve_on_thread`].
pub fn serve_service_on_thread(
    listener: std::net::TcpListener,
    service: Arc<Service>,
    limits: HealthLimits,
) -> std::io::Result<ListenerGuard> {
    on_thread(listener, move |listener, stopped| {
        serve_service(listener, service, limits, stopped)
    })
}

/// [`serve_index`] on the thread of [`serve_on_thread`].
pub fn serve_index_on_thread(
    listener: std::net::TcpListener,
    service: Arc<Service>,
) -> std::io::Result<ListenerGuard> {
    on_thread(listener, move |listener, stopped| {
        serve_index(listener, service, stopped)
    })
}

/// Runs what `serving` builds from the listener and the stop future on a thread named "metrics".
fn on_thread<Fut: Future<Output = ()>>(
    listener: std::net::TcpListener,
    serving: impl FnOnce(TcpListener, std::pin::Pin<Box<dyn Future<Output = ()>>>) -> Fut
    + Send
    + 'static,
) -> std::io::Result<ListenerGuard> {
    listener.set_nonblocking(true)?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("metrics".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                warn!("the metrics listener could not build its runtime");
                return;
            };
            runtime.block_on(async move {
                let Ok(listener) = TcpListener::from_std(listener) else {
                    return;
                };
                serving(
                    listener,
                    Box::pin(async {
                        let _ = stopped.await;
                    }),
                )
                .await;
            });
        })?;
    Ok(ListenerGuard {
        stop: Some(stop),
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client that sends for ever is read for 4,096 bytes and no more.
    #[tokio::test]
    async fn a_request_that_never_ends_is_cut_at_the_cap() {
        let mut endless = tokio::io::repeat(b'a').take(10 * 1024 * 1024);
        assert_eq!(read_request(&mut endless).await, Request::Bad);
        assert_eq!(endless.limit(), 10 * 1024 * 1024 - MAX_REQUEST as u64);
    }

    #[tokio::test]
    async fn request_lines_are_told_apart() {
        let get = |line: &'static str| async move { read_request(&mut line.as_bytes()).await };
        assert_eq!(
            get("GET /metrics?x=1 HTTP/1.1\r\nHost: a\r\n\r\n").await,
            Request::Get("/metrics".into())
        );
        assert_eq!(get("POST /metrics HTTP/1.1\r\n").await, Request::Other);
        assert_eq!(get("hello\r\n").await, Request::Bad);
        assert_eq!(
            get("GET /metrics HTTP/1.1").await,
            Request::Bad,
            "no end of line"
        );
    }
}
