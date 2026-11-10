//! Long-lived shred stream client (spec section 7 "Gaps"): subscribes to the
//! node's `shreds` feed, reconnects with capped exponential backoff, and tells
//! the consumer where the sequence is no longer contiguous so it can resync.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;

use super::wire::Shred;

/// `true` asks for state changes and receipts with every shred.
const SUBSCRIBE: &str =
    r#"{"jsonrpc":"2.0","id":1,"method":"eth_subscribe","params":["shreds",true]}"#;

#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub ws_url: Url,
    pub heartbeat_timeout: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// How long a `(block, 0)` shred is held back, waiting for the later copy
    /// shadow sends right after it; any other frame releases it sooner.
    /// `Duration::ZERO` disables the hold: idx 0 is delivered immediately and
    /// the first copy wins.
    pub dup_hold: Duration,
}

impl StreamConfig {
    pub fn new(ws_url: Url) -> Self {
        Self {
            ws_url,
            heartbeat_timeout: Duration::from_secs(5),
            backoff_min: Duration::from_millis(250),
            backoff_max: Duration::from_secs(10),
            dup_hold: Duration::from_millis(100),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapReason {
    /// `shredIdx` repeated out of order or skipped inside a block, or a new block not starting at 0.
    ShredIdx,
    /// A block number was skipped (or went backwards).
    SkippedBlock,
    /// The shreds between two connections were not seen.
    Reconnect,
}

#[derive(Debug)]
pub enum StreamItem {
    Connected,
    Shred {
        shred: Shred,
        /// Taken as the frame was read, before parsing.
        recv: Instant,
    },
    /// Sent before the `Shred` that follows the discontinuity (`next`).
    Gap {
        after: Option<(u64, u32)>,
        next: (u64, u32),
        reason: GapReason,
    },
    Disconnected,
}

#[derive(Debug, Default)]
pub struct StreamStats {
    /// Frames carrying a shred notification that did not parse (or no JSON at all).
    pub malformed: AtomicU64,
    /// Frames carrying a JSON-RPC `error` (for example a rejected subscribe).
    pub rpc_errors: AtomicU64,
}

/// See `run_stream_with_stats`. Under consumer backpressure (`out` full) the
/// task waits on the send, so `recv` of later shreds is taken late: size the
/// production channel generously.
pub async fn run_stream(
    cfg: StreamConfig,
    out: mpsc::Sender<StreamItem>,
    stop: watch::Receiver<bool>,
) {
    run_stream_with_stats(cfg, out, stop, Arc::default()).await
}

/// Runs until `stop` turns true (or its sender is dropped, or the consumer
/// drops `out`). Stopping cancels whatever is in flight: connecting, reading,
/// backing off, or awaiting a full `out`.
pub async fn run_stream_with_stats(
    cfg: StreamConfig,
    out: mpsc::Sender<StreamItem>,
    mut stop: watch::Receiver<bool>,
    stats: Arc<StreamStats>,
) {
    tokio::select! {
        _ = stop.wait_for(|stopped| *stopped) => {}
        _ = reconnect_loop(&cfg, &out, &stats) => {}
    }
}

async fn reconnect_loop(cfg: &StreamConfig, out: &mpsc::Sender<StreamItem>, stats: &StreamStats) {
    let mut feed = Feed {
        out,
        last: None,
        resumed: false,
        pending: None,
        seen: 0,
        dup_hold: cfg.dup_hold,
    };
    let mut backoff = cfg.backoff_min;
    loop {
        let seen_before = feed.seen;
        // A peer that accepts but stalls the TLS/HTTP upgrade is a failed connect.
        let connect = tokio_tungstenite::connect_async(cfg.ws_url.as_str());
        if let Ok(Ok((ws, _))) = tokio::time::timeout(cfg.heartbeat_timeout, connect).await {
            if feed.session(ws, cfg, stats).await.is_none() {
                return;
            }
        }
        if feed.seen != seen_before {
            backoff = cfg.backoff_min;
        }
        sleep(backoff).await;
        backoff = (backoff * 2).min(cfg.backoff_max);
    }
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Feed<'a> {
    out: &'a mpsc::Sender<StreamItem>,
    /// Last delivered `(block, idx)`, kept across connections.
    last: Option<(u64, u32)>,
    /// The next delivered shred is the first of a new connection after one with shreds.
    resumed: bool,
    /// A `(block, 0)` shred held for its possible later copy.
    pending: Option<(Shred, Instant)>,
    /// Shreds delivered so far, to tell whether a connection made progress.
    seen: u64,
    dup_hold: Duration,
}

fn key(s: &Shred) -> (u64, u32) {
    (s.block_number, s.shred_idx)
}

/// Why `next` does not follow `last` (a repeat of `last` never gets here).
fn classify(last: (u64, u32), next: (u64, u32)) -> Option<GapReason> {
    if next.0 == last.0 {
        (next.1 != last.1.saturating_add(1)).then_some(GapReason::ShredIdx)
    } else if next.0 == last.0.saturating_add(1) {
        (next.1 != 0).then_some(GapReason::ShredIdx)
    } else {
        Some(GapReason::SkippedBlock)
    }
}

impl Feed<'_> {
    /// One connection, until it closes, errors or goes silent. `None` when the
    /// consumer is gone (the whole client then ends).
    async fn session(&mut self, mut ws: Ws, cfg: &StreamConfig, stats: &StreamStats) -> Option<()> {
        if ws.send(Message::text(SUBSCRIBE)).await.is_err() {
            return Some(());
        }
        self.resumed = self.last.is_some();
        self.send(StreamItem::Connected).await?;
        let mut hb_deadline = tokio::time::Instant::now() + cfg.heartbeat_timeout;
        loop {
            let hold_deadline = self.pending.as_ref().map(|(_, at)| {
                let at = tokio::time::Instant::from_std(*at) + self.dup_hold;
                at.min(hb_deadline)
            });
            let wake = hold_deadline.unwrap_or(hb_deadline);
            match timeout_at(wake, ws.next()).await {
                Ok(Some(Ok(msg))) => {
                    let recv = Instant::now();
                    hb_deadline = tokio::time::Instant::now() + cfg.heartbeat_timeout;
                    match msg {
                        Message::Text(text) => self.on_text(&text, recv, stats).await?,
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
                Ok(_) => break,
                Err(_) => {
                    self.flush().await?;
                    if tokio::time::Instant::now() >= hb_deadline {
                        break;
                    }
                }
            }
        }
        self.flush().await?;
        self.send(StreamItem::Disconnected).await
    }

    async fn send(&self, item: StreamItem) -> Option<()> {
        self.out.send(item).await.ok()
    }

    async fn on_text(&mut self, text: &str, recv: Instant, stats: &StreamStats) -> Option<()> {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            stats.malformed.fetch_add(1, Ordering::Relaxed);
            return Some(());
        };
        if v.get("error").is_some() {
            stats.rpc_errors.fetch_add(1, Ordering::Relaxed);
            return Some(());
        }
        // The subscribe ack and anything else without a notification payload.
        let Some(result) = v.pointer("/params/result") else {
            return Some(());
        };
        let Ok(shred) = Shred::deserialize(result) else {
            stats.malformed.fetch_add(1, Ordering::Relaxed);
            return Some(());
        };
        if shred.shred_idx == 0 && !self.dup_hold.is_zero() {
            let new = key(&shred);
            // The later copy of `(block, 0)` replaces the earlier one silently.
            if let Some((old, at)) = self.pending.replace((shred, recv)) {
                if key(&old) != new {
                    self.deliver(old, at).await?;
                }
            }
            Some(())
        } else {
            self.flush().await?;
            self.deliver(shred, recv).await
        }
    }

    async fn flush(&mut self) -> Option<()> {
        match self.pending.take() {
            Some((shred, recv)) => self.deliver(shred, recv).await,
            None => Some(()),
        }
    }

    async fn deliver(&mut self, shred: Shred, recv: Instant) -> Option<()> {
        let next = key(&shred);
        if self.last == Some(next) {
            return Some(());
        }
        let reason = match self.last {
            _ if self.resumed => Some(GapReason::Reconnect),
            Some(last) => classify(last, next),
            None => None,
        };
        self.resumed = false;
        if let Some(reason) = reason {
            let after = self.last;
            self.send(StreamItem::Gap {
                after,
                next,
                reason,
            })
            .await?;
        }
        self.last = Some(next);
        self.seen += 1;
        self.send(StreamItem::Shred { shred, recv }).await
    }
}
