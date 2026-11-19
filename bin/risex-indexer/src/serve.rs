//! The metrics and health endpoint: `GET /metrics` and `GET /healthz`, on a plain `TcpListener`.
//!
//! The port faces a network, so every request is bounded: its first line is read within 4,096 bytes
//! and [`READ_TIMEOUT`] altogether (a client that sends a byte a second is cut at the same time as one that
//! sends nothing), at most [`MAX_CONNECTIONS`] are served at once and a connection past that is dropped at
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
    metrics::render,
    status::{Health, Limits, Status},
};

/// The most bytes of a request that are read; a longer first line is refused.
const MAX_REQUEST: usize = 4_096;

/// How long a client has to send its request line, and how long an answer may take to be taken.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Connections served at once.
pub const MAX_CONNECTIONS: usize = 16;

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

/// Reads the first line of a request from `reader`, at most [`MAX_REQUEST`] bytes of it. Whatever follows
/// the line is not read.
async fn read_request(reader: &mut (impl AsyncRead + Unpin)) -> Request {
    let mut buf = [0u8; MAX_REQUEST];
    let mut len = 0;
    while !buf[..len].contains(&b'\n') {
        if len == buf.len() {
            return Request::Bad;
        }
        match reader.read(&mut buf[len..]).await {
            Ok(0) | Err(_) => return Request::Bad,
            Ok(n) => len += n,
        }
    }
    let Ok(line) = std::str::from_utf8(&buf[..len]) else {
        return Request::Bad;
    };
    let mut parts = line.lines().next().unwrap_or("").split(' ');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("GET"), Some(target), Some(version)) if version.starts_with("HTTP/1.") => {
            Request::Get(target.split('?').next().unwrap_or("").to_owned())
        }
        (Some(method), Some(_), Some(version))
            if !method.is_empty() && version.starts_with("HTTP/1.") =>
        {
            Request::Other
        }
        _ => Request::Bad,
    }
}

/// The status, content type and body of the answer to `request`.
fn answer(
    request: &Request,
    status: &Status,
    limits: &Limits,
) -> (&'static str, &'static str, String) {
    const TEXT: &str = "text/plain; charset=utf-8";
    match request {
        Request::Get(path) if path == "/metrics" => (
            "200 OK",
            "text/plain; version=0.0.4; charset=utf-8",
            render(&status.read()),
        ),
        Request::Get(path) if path == "/healthz" => match status.read().health(limits) {
            Health::Ok => ("200 OK", TEXT, "ok\n".to_owned()),
            Health::Starting { behind } => (
                "200 OK",
                TEXT,
                format!("starting: {behind} blocks behind\n"),
            ),
            Health::Unhealthy(why) => ("503 Service Unavailable", TEXT, why.join("\n") + "\n"),
        },
        Request::Get(_) => ("404 Not Found", TEXT, "not found\n".to_owned()),
        Request::Other => ("405 Method Not Allowed", TEXT, "GET only\n".to_owned()),
        Request::Bad => ("400 Bad Request", TEXT, "bad request\n".to_owned()),
    }
}

/// Serves one connection: reads the request line, answers, closes. A client that is too slow is closed
/// without an answer.
async fn serve_one(
    mut conn: TcpStream,
    status: Arc<Status>,
    limits: Limits,
    _permit: OwnedSemaphorePermit,
) {
    let Ok(request) = tokio::time::timeout(READ_TIMEOUT, read_request(&mut conn)).await else {
        return;
    };
    let (code, kind, body) = answer(&request, &status, &limits);
    let response = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // A client that does not take the answer is not waited for either.
    let _ = tokio::time::timeout(READ_TIMEOUT, async {
        let _ = conn.write_all(response.as_bytes()).await;
        let _ = conn.shutdown().await;
    })
    .await;
}

/// Accepts connections on `listener` until `stop` resolves, serving each as above. At most
/// [`MAX_CONNECTIONS`] at once: one more is closed as it is accepted.
pub async fn serve(
    listener: TcpListener,
    status: Arc<Status>,
    limits: Limits,
    stop: impl Future<Output = ()>,
) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => return,
            accepted = listener.accept() => match accepted {
                Ok((conn, _)) => match Arc::clone(&permits).try_acquire_owned() {
                    Ok(permit) => {
                        tokio::spawn(serve_one(conn, Arc::clone(&status), limits, permit));
                    }
                    Err(_) => drop(conn),
                },
                Err(error) => {
                    // Out of descriptors, most likely: wait rather than spin on it.
                    warn!(%error, "the metrics listener could not accept");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }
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
    limits: Limits,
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
                serve(listener, status, limits, async {
                    let _ = stopped.await;
                })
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
