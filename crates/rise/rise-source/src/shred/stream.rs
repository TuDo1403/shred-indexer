//! Long-lived shred stream client: subscribes to the node's `shreds` feed, reconnects with capped exponential
//! backoff, and tells the consumer where the sequence is no longer contiguous so it can resync.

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

use super::wire::{Frame, RawStorage, Shred, ShredRaw};

/// `true` asks for state changes and receipts with every shred.
pub const SUBSCRIBE: &str =
    r#"{"jsonrpc":"2.0","id":1,"method":"eth_subscribe","params":["shreds",true]}"#;

/// How long a connection may stay silent, or take to open, before it is dropped and opened again.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);
/// The pause before the first reconnect, and after a connection that delivered; it doubles up to the maximum.
const BACKOFF_MIN: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(10);

/// How the stream connects and what it keeps of each shred.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    /// The node's WebSocket endpoint.
    pub ws_url: Url,
    /// What to do with each shred's `state_changes`: see [`StateChanges`].
    pub state_changes: StateChanges,
}

/// What the stream does with the `state_changes` of a shred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateChanges {
    /// Deliver shreds without their `state_changes`, for a consumer that does not read
    /// them: they are half of the stream's bytes and more than half of the parse. They are then not
    /// looked at, so a shred whose `stateChanges` is not well formed is delivered, not counted malformed.
    Skip,
    /// As `Skip`, and keep their text with the shred ([`StreamItem::Shred::storage`]), to be decoded only
    /// when something needs it. Every shred then has a text: a frame without one is given the text `null`.
    Raw,
}

impl StreamConfig {
    /// A config for `ws_url` that skips `state_changes`.
    pub const fn new(ws_url: Url) -> Self {
        Self {
            ws_url,
            state_changes: StateChanges::Skip,
        }
    }
}

/// Why a [`StreamItem::Gap`] was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapReason {
    /// `shredIdx` repeated out of order or skipped inside a block, or a new block not starting at 0.
    ShredIdx,
    /// A block number was skipped (or went backwards).
    SkippedBlock,
    /// The shreds between two connections were not seen.
    Reconnect,
}

/// What the stream delivers, in order.
#[derive(Debug)]
pub enum StreamItem {
    /// A connection was opened and subscribed.
    Connected,
    /// One shred.
    Shred {
        /// The shred.
        shred: Shred,
        /// Taken as the frame was read, before parsing.
        recv: Instant,
        /// Taken when the frame had become a `Shred`, before any hold.
        parsed: Instant,
        /// With [`StateChanges::Raw`], the text of the shred's `stateChanges`, or `null` when the frame had none
        /// (or only the two passes could read it): no account lists a word in it. A consumer that settles from
        /// a shred's words so gives up on the shred, and no later shred's words are taken for its own.
        storage: Option<RawStorage>,
    },
    /// Sent before the `Shred` that follows the discontinuity (`next`).
    Gap {
        /// `(block, shred index)` delivered last, `None` before the first shred.
        after: Option<(u64, u32)>,
        /// `(block, shred index)` of the shred that follows.
        next: (u64, u32),
        /// What broke the sequence.
        reason: GapReason,
    },
    /// The connection ended, after `bytes` of text frames in `seconds`.
    Disconnected {
        /// Text bytes received on the connection.
        bytes: u64,
        /// How long it was open.
        seconds: u64,
        /// Why, as text: the connect, subscribe or read error, or the silence that ended it. The URL's
        /// credentials and query are not in it.
        reason: String,
    },
}

/// Counters the stream keeps for its consumer to read at any time.
#[derive(Debug, Default)]
pub struct StreamStats {
    /// Frames carrying a shred notification that did not parse (or no JSON at all).
    pub malformed: AtomicU64,
    /// Frames carrying a JSON-RPC `error` (for example a rejected subscribe).
    pub rpc_errors: AtomicU64,
    /// With [`StateChanges::Raw`], shreds whose frame came without `stateChanges` (or that only the two passes
    /// could read): each was given the text `null`. Zero is what the node does; more is a node that stopped
    /// sending them, and the marks of those shreds are given up.
    pub missing_state_changes: AtomicU64,
    /// `(block, 0)` frames that repeat the shred delivered last.
    pub first_copies: AtomicU64,
    /// Of those, the ones whose content is not that of the copy they repeat.
    pub first_copies_differing: AtomicU64,
    /// Text bytes received on the current connection; reset at connect.
    pub connection_bytes: AtomicU64,
}

/// Under consumer backpressure (`out` full) the task waits on the send, so `recv` of later shreds is taken
/// late: size the production channel generously.
///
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
    let mut feed = Feed::new(out, cfg.state_changes);
    feed.url = Some(cfg.ws_url.clone());
    let mut backoff = BACKOFF_MIN;
    loop {
        let seen_before = feed.seen;
        let sessions_before = feed.sessions;
        // A peer that accepts but stalls the TLS/HTTP upgrade is a failed connect.
        let connect = tokio::time::timeout(
            HEARTBEAT_TIMEOUT,
            tokio_tungstenite::connect_async(cfg.ws_url.as_str()),
        )
        .await;
        // Why no session began, when none did.
        let why = match connect {
            Ok(Ok((ws, _))) => {
                if feed.session(ws, stats).await.is_none() {
                    return;
                }
                (feed.sessions == sessions_before)
                    .then(|| "subscribing: the subscribe message could not be sent".to_owned())
            }
            Ok(Err(error)) => Some(format!("connecting: {error}")),
            Err(_) => Some(format!(
                "connecting: no answer within {} s",
                HEARTBEAT_TIMEOUT.as_secs()
            )),
        };
        if let Some(why) = why {
            let reason = feed.hide_secrets(&why);
            if feed.send_disconnected(0, 0, reason).await.is_none() {
                return;
            }
        }
        if feed.seen != seen_before {
            backoff = BACKOFF_MIN;
        }
        sleep(backoff).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Feed<'a> {
    out: &'a mpsc::Sender<StreamItem>,
    /// Last delivered `(block, idx)`, kept across connections.
    last: Option<(u64, u32)>,
    /// The next delivered shred is the first of a new connection after one with shreds.
    resumed: bool,
    /// The last delivered `(block, 0)` shred, to tell whether a repeat of it differs.
    first: Option<Shred>,
    /// Shreds delivered so far, to tell whether a connection made progress.
    seen: u64,
    state_changes: StateChanges,
    /// With `Raw`, the text `null`, built once for every shred that comes without one (a clone shares it).
    no_text: Option<RawStorage>,
    /// The feed's URL, to keep its credentials out of what is reported.
    url: Option<Url>,
    /// Connections that got as far as the stream: the subscribe was sent.
    sessions: u64,
    /// Why the connection ended, when the read said so.
    ended: Option<String>,
}

const fn key(s: &Shred) -> (u64, u32) {
    (s.block_number, s.shred_idx)
}

/// The shred of a frame that holds one and no `error`, and the text of its state changes when `keep`.
fn one_pass(text: &str, keep: bool) -> Option<(Shred, Option<RawStorage>)> {
    let Frame {
        error: false,
        params,
    } = serde_json::from_str::<Frame<ShredRaw<'_>>>(text).ok()?
    else {
        return None;
    };
    let s = params.result;
    let storage = s
        .state_changes
        .filter(|_| keep)
        .map(|raw| RawStorage::new(raw.get()));
    let shred = Shred {
        block_number: s.block_number,
        block_timestamp: s.block_timestamp,
        shred_idx: s.shred_idx,
        starting_tx_index: s.starting_tx_index,
        starting_log_index: s.starting_log_index,
        transactions: s.transactions,
    };
    Some((shred, storage))
}

/// The frame as a JSON value first and a shred second: slower, and it tells an error from a frame
/// without a payload from a payload that is not a shred. `None` when the frame holds no shred.
fn two_pass(text: &str, stats: &StreamStats) -> Option<Shred> {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        stats.malformed.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if v.get("error").is_some() {
        stats.rpc_errors.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // The subscribe ack and anything else without a notification payload.
    let result = v.pointer("/params/result")?;
    let shred = Shred::deserialize(result);
    if shred.is_err() {
        stats.malformed.fetch_add(1, Ordering::Relaxed);
    }
    shred.ok()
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

impl<'a> Feed<'a> {
    fn new(out: &'a mpsc::Sender<StreamItem>, state_changes: StateChanges) -> Self {
        Self {
            out,
            last: None,
            resumed: false,
            first: None,
            seen: 0,
            state_changes,
            no_text: (state_changes == StateChanges::Raw).then(|| RawStorage::new("null")),
            url: None,
            sessions: 0,
            ended: None,
        }
    }

    /// `text` without the URL's credentials or query, wherever an error repeats them.
    fn hide_secrets(&self, text: &str) -> String {
        let mut text = text.to_owned();
        if let Some(url) = &self.url {
            let secrets = [
                Some(url.as_str()),
                url.query(),
                Some(url.username()),
                url.password(),
            ];
            for secret in secrets.into_iter().flatten().filter(|s| !s.is_empty()) {
                text = text.replace(secret, "<hidden>");
            }
        }
        text
    }

    async fn send_disconnected(&self, bytes: u64, seconds: u64, reason: String) -> Option<()> {
        self.send(StreamItem::Disconnected {
            bytes,
            seconds,
            reason,
        })
        .await
    }

    /// Why the session that has just ended did: what the read said, else the silence, else a close.
    fn ended_by(&self, deadline: tokio::time::Instant) -> String {
        self.ended.clone().unwrap_or_else(|| {
            if tokio::time::Instant::now() >= deadline {
                format!("no text frame within {} s", HEARTBEAT_TIMEOUT.as_secs())
            } else {
                "the connection closed".into()
            }
        })
    }

    /// One connection, until it closes, errors or goes silent. `None` when the
    /// consumer is gone (the whole client then ends).
    async fn session(&mut self, mut ws: Ws, stats: &StreamStats) -> Option<()> {
        if ws.send(Message::text(SUBSCRIBE)).await.is_err() {
            return Some(());
        }
        self.sessions += 1;
        self.ended = None;
        self.resumed = self.last.is_some();
        stats.connection_bytes.store(0, Ordering::Relaxed);
        let connected = Instant::now();
        self.send(StreamItem::Connected).await?;
        let mut hb_deadline = tokio::time::Instant::now() + HEARTBEAT_TIMEOUT;
        loop {
            match timeout_at(hb_deadline, ws.next()).await {
                Ok(Some(Ok(msg))) => match msg {
                    // Only a text frame is life: a peer whose subscription died can still answer pings.
                    Message::Text(text) => {
                        let recv = Instant::now();
                        hb_deadline = tokio::time::Instant::now() + HEARTBEAT_TIMEOUT;
                        self.on_text(&text, recv, stats).await?;
                    }
                    Message::Close(_) => break,
                    _ => {}
                },
                Ok(Some(Err(error))) => {
                    self.ended = Some(self.hide_secrets(&format!("reading: {error}")));
                    break;
                }
                Ok(None) | Err(_) => break,
            }
        }
        self.send(StreamItem::Disconnected {
            bytes: stats.connection_bytes.load(Ordering::Relaxed),
            seconds: connected.elapsed().as_secs(),
            reason: self.ended_by(hb_deadline),
        })
        .await
    }

    async fn send(&self, item: StreamItem) -> Option<()> {
        self.out.send(item).await.ok()
    }

    async fn on_text(&mut self, text: &str, recv: Instant, stats: &StreamStats) -> Option<()> {
        stats
            .connection_bytes
            .fetch_add(text.len() as u64, Ordering::Relaxed);
        let keep = self.state_changes == StateChanges::Raw;
        let (shred, storage) = match one_pass(text, keep) {
            Some(read) => read,
            // One frame per connection (the subscribe ack) and faults: the two passes say which.
            None => match two_pass(text, stats) {
                Some(shred) => (shred, None),
                None => return Some(()),
            },
        };
        let storage = match (storage, &self.no_text) {
            (None, Some(null)) => {
                stats.missing_state_changes.fetch_add(1, Ordering::Relaxed);
                Some(null.clone())
            }
            (storage, _) => storage,
        };
        let parsed = Instant::now();
        let new = key(&shred);
        if shred.shred_idx == 0 {
            // A copy of the one delivered last with nothing after it. A copy that comes after a later
            // shred is not one: `deliver` reports it as a gap.
            let earlier = if self.last == Some(new) {
                self.first.as_ref()
            } else {
                None
            };
            if let Some(earlier) = earlier {
                stats.first_copies.fetch_add(1, Ordering::Relaxed);
                if *earlier != shred {
                    stats.first_copies_differing.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.deliver(shred, recv, parsed, storage).await
    }

    async fn deliver(
        &mut self,
        shred: Shred,
        recv: Instant,
        parsed: Instant,
        storage: Option<RawStorage>,
    ) -> Option<()> {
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
        if next.1 == 0 {
            self.first = Some(shred.clone());
        }
        self.send(StreamItem::Shred {
            shred,
            recv,
            parsed,
            storage,
        })
        .await
    }
}

#[cfg(test)]
mod tests;
