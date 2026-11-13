//! Long-lived shred stream client (spec section 7 "Gaps"): subscribes to the
//! node's `shreds` feed, reconnects with capped exponential backoff, and tells
//! the consumer where the sequence is no longer contiguous so it can resync.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;

use super::wire::{Shred, ShredTx, quantity};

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
    /// Deliver shreds without their `state_changes` (an empty map), for a consumer that does not read
    /// them: they are half of the stream's bytes and more than half of the parse. They are then not
    /// looked at, so a shred whose `stateChanges` is not well formed is delivered, not counted malformed.
    pub skip_state_changes: bool,
}

impl StreamConfig {
    pub fn new(ws_url: Url) -> Self {
        Self {
            ws_url,
            heartbeat_timeout: Duration::from_secs(5),
            backoff_min: Duration::from_millis(250),
            backoff_max: Duration::from_secs(10),
            // No hold: in a mainnet run of 2,228 blocks (2026-11-13, plan 11's run A) no first shred came
            // twice, and the hold cost each block's first transaction 11 ms at the median and 100 ms at
            // p99. A consumer that meets differing copies (`StreamStats::first_copies_differing`) and
            // cannot correct itself at the seal sets a hold again.
            dup_hold: Duration::ZERO,
            skip_state_changes: false,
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
        /// Taken when the frame had become a `Shred`, before any hold.
        parsed: Instant,
    },
    /// Sent before the `Shred` that follows the discontinuity (`next`).
    Gap {
        after: Option<(u64, u32)>,
        next: (u64, u32),
        reason: GapReason,
    },
    /// The connection ended, after `bytes` of text frames in `seconds`.
    Disconnected {
        bytes: u64,
        seconds: u64,
    },
}

#[derive(Debug, Default)]
pub struct StreamStats {
    /// Frames carrying a shred notification that did not parse (or no JSON at all).
    pub malformed: AtomicU64,
    /// Frames carrying a JSON-RPC `error` (for example a rejected subscribe).
    pub rpc_errors: AtomicU64,
    /// `(block, 0)` frames that repeat the held shred or the one delivered last.
    pub first_copies: AtomicU64,
    /// Of those, the ones whose content is not that of the copy they repeat.
    pub first_copies_differing: AtomicU64,
    /// Text bytes received on the current connection; reset at connect.
    pub connection_bytes: AtomicU64,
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
    let mut feed = Feed::new(out, cfg.dup_hold, cfg.skip_state_changes);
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
    /// A `(block, 0)` shred held for its possible later copy, with its `recv` and `parsed`.
    pending: Option<(Shred, Instant, Instant)>,
    /// The last delivered `(block, 0)` shred, to tell whether a repeat of it differs.
    first: Option<Shred>,
    /// Shreds delivered so far, to tell whether a connection made progress.
    seen: u64,
    dup_hold: Duration,
    skip_state: bool,
}

fn key(s: &Shred) -> (u64, u32) {
    (s.block_number, s.shred_idx)
}

/// A frame that holds a shred (read as `S`), in one pass. Any other frame fails to parse as this or has
/// `error` set, and [`two_pass`] classifies it. One shape is taken here that the two passes ignored:
/// `params` as a one-element array holding the shred (serde reads a struct from a sequence too). The
/// node does not send it, and it is a shred.
#[derive(Deserialize)]
struct Frame<S> {
    #[serde(default, deserialize_with = "present")]
    error: bool,
    params: Params<S>,
}

#[derive(Deserialize)]
struct Params<S> {
    result: S,
}

/// A [`Shred`] whose `state_changes` are passed over, not built.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShredNoState {
    #[serde(deserialize_with = "quantity")]
    block_number: u64,
    #[serde(deserialize_with = "quantity")]
    block_timestamp: u64,
    #[serde(deserialize_with = "quantity")]
    shred_idx: u32,
    #[serde(default)]
    transactions: Vec<ShredTx>,
}

impl From<ShredNoState> for Shred {
    fn from(s: ShredNoState) -> Self {
        Self {
            block_number: s.block_number,
            block_timestamp: s.block_timestamp,
            shred_idx: s.shred_idx,
            transactions: s.transactions,
            state_changes: BTreeMap::new(),
        }
    }
}

/// The shred of a frame that holds one and no `error`.
fn one_pass<S: DeserializeOwned + Into<Shred>>(text: &str) -> Option<Shred> {
    match serde_json::from_str::<Frame<S>>(text) {
        Ok(Frame {
            error: false,
            params,
        }) => Some(params.result.into()),
        _ => None,
    }
}

/// `true` for a member that is there, whatever its value (`null` included).
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(d).map(|_| true)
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
    const fn new(out: &'a mpsc::Sender<StreamItem>, dup_hold: Duration, skip_state: bool) -> Self {
        Self {
            out,
            last: None,
            resumed: false,
            pending: None,
            first: None,
            seen: 0,
            dup_hold,
            skip_state,
        }
    }

    /// One connection, until it closes, errors or goes silent. `None` when the
    /// consumer is gone (the whole client then ends).
    async fn session(&mut self, mut ws: Ws, cfg: &StreamConfig, stats: &StreamStats) -> Option<()> {
        if ws.send(Message::text(SUBSCRIBE)).await.is_err() {
            return Some(());
        }
        self.resumed = self.last.is_some();
        stats.connection_bytes.store(0, Ordering::Relaxed);
        let connected = Instant::now();
        self.send(StreamItem::Connected).await?;
        let mut hb_deadline = tokio::time::Instant::now() + cfg.heartbeat_timeout;
        loop {
            let hold_deadline = self.pending.as_ref().map(|(_, at, _)| {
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
        self.send(StreamItem::Disconnected {
            bytes: stats.connection_bytes.load(Ordering::Relaxed),
            seconds: connected.elapsed().as_secs(),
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
        let shred = if self.skip_state {
            one_pass::<ShredNoState>(text)
        } else {
            one_pass::<Shred>(text)
        };
        let shred = match shred {
            Some(shred) => shred,
            // One frame per connection (the subscribe ack) and faults: the two passes say which.
            None => match two_pass(text, stats) {
                Some(mut shred) => {
                    if self.skip_state {
                        shred.state_changes.clear();
                    }
                    shred
                }
                None => return Some(()),
            },
        };
        let parsed = Instant::now();
        let new = key(&shred);
        if shred.shred_idx == 0 {
            // A copy of the held shred, or of the one delivered last with nothing after it. A copy
            // that comes after a later shred is not one: `deliver` reports it as a gap.
            let earlier = match &self.pending {
                Some((held, ..)) => (key(held) == new).then_some(held),
                None if self.last == Some(new) => self.first.as_ref(),
                None => None,
            };
            if let Some(earlier) = earlier {
                stats.first_copies.fetch_add(1, Ordering::Relaxed);
                if *earlier != shred {
                    stats.first_copies_differing.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if shred.shred_idx == 0 && !self.dup_hold.is_zero() {
            // The later copy of `(block, 0)` replaces the earlier one silently.
            if let Some((old, at, old_parsed)) = self.pending.replace((shred, recv, parsed)) {
                if key(&old) != new {
                    self.deliver(old, at, old_parsed).await?;
                }
            }
            Some(())
        } else {
            self.flush().await?;
            self.deliver(shred, recv, parsed).await
        }
    }

    async fn flush(&mut self) -> Option<()> {
        match self.pending.take() {
            Some((shred, recv, parsed)) => self.deliver(shred, recv, parsed).await,
            None => Some(()),
        }
    }

    async fn deliver(&mut self, shred: Shred, recv: Instant, parsed: Instant) -> Option<()> {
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
        })
        .await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const HOLD: Duration = Duration::from_millis(100);

    /// A shred notification as the node sends it, with `txs` transactions.
    fn frame(block: u64, idx: u32, txs: usize) -> String {
        let tx = format!(
            r#"{{"transaction":{{"hash":"0x{}","input":"0x"}},"receipt":{{"status":"0x1","logs":[]}}}}"#,
            "11".repeat(32)
        );
        format!(
            r#"{{"jsonrpc":"2.0","method":"eth_subscription","params":{{"subscription":"0x1","result":{{"blockNumber":{block},"blockTimestamp":1,"shredIdx":{idx},"transactions":[{}]}}}}}}"#,
            vec![tx; txs].join(",")
        )
    }

    /// Feeds `frames` to a `Feed` with the given hold, then flushes: what the consumer received.
    async fn feed(dup_hold: Duration, frames: &[String]) -> (Vec<StreamItem>, StreamStats) {
        let (tx, mut rx) = mpsc::channel(64);
        let stats = StreamStats::default();
        let mut feed = Feed::new(&tx, dup_hold, false);
        for frame in frames {
            feed.on_text(frame, Instant::now(), &stats).await.unwrap();
        }
        feed.flush().await.unwrap();
        drop(tx);
        let mut items = Vec::new();
        while let Some(item) = rx.recv().await {
            items.push(item);
        }
        (items, stats)
    }

    /// `block.idx/transactions` for a shred, `gap <reason>` for a gap.
    fn seen(items: &[StreamItem]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                StreamItem::Shred { shred, .. } => format!(
                    "{}.{}/{}",
                    shred.block_number,
                    shred.shred_idx,
                    shred.transactions.len()
                ),
                StreamItem::Gap { reason, .. } => format!("gap {reason:?}"),
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn copies(stats: &StreamStats) -> (u64, u64) {
        (
            stats.first_copies.load(Ordering::Relaxed),
            stats.first_copies_differing.load(Ordering::Relaxed),
        )
    }

    /// Writes the 200 text frames that follow the subscribe acknowledgement to the parse bench's input.
    /// `cargo test -p risex-source record_frames -- --ignored`
    #[tokio::test]
    #[ignore = "needs the mainnet stream"]
    async fn record_frames() {
        let (mut ws, _) = tokio_tungstenite::connect_async("wss://rpc.risechain.com/ws")
            .await
            .unwrap();
        ws.send(Message::text(SUBSCRIBE)).await.unwrap();
        let mut lines = String::new();
        for _ in 0..=200 {
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Text(text) = msg {
                    lines.push_str(&text);
                    lines.push('\n');
                    break;
                }
            }
        }
        // The first frame is the acknowledgement.
        let frames = lines.split_once('\n').unwrap().1;
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/benches/frames/frames.jsonl");
        std::fs::write(path, frames).unwrap();
    }

    #[test]
    fn a_first_shred_is_not_held_by_default() {
        let config = StreamConfig::new("wss://example.invalid/ws".parse().unwrap());
        assert!(config.dup_hold.is_zero());
    }

    #[tokio::test]
    async fn a_repeated_first_shred_is_counted_and_dropped() {
        let frames = [frame(7, 0, 1), frame(7, 0, 1), frame(7, 1, 0)];
        let (items, stats) = feed(Duration::ZERO, &frames).await;
        assert_eq!(seen(&items), ["7.0/1", "7.1/0"]);
        assert_eq!(copies(&stats), (1, 0));
    }

    #[tokio::test]
    async fn a_differing_copy_is_counted_as_differing() {
        let frames = [frame(7, 0, 1), frame(7, 0, 2), frame(7, 1, 0)];
        // With the hold the later copy replaces the first; without it the first was already delivered.
        let (items, stats) = feed(HOLD, &frames).await;
        assert_eq!(seen(&items), ["7.0/2", "7.1/0"]);
        assert_eq!(copies(&stats), (1, 1));
        let (items, stats) = feed(Duration::ZERO, &frames).await;
        assert_eq!(seen(&items), ["7.0/1", "7.1/0"]);
        assert_eq!(copies(&stats), (1, 1));
    }

    #[tokio::test]
    async fn a_first_shred_repeated_after_shred_one_is_still_a_gap() {
        let frames = [frame(7, 0, 1), frame(7, 1, 0), frame(7, 0, 1)];
        for hold in [HOLD, Duration::ZERO] {
            let (items, stats) = feed(hold, &frames).await;
            assert_eq!(seen(&items), ["7.0/1", "7.1/0", "gap ShredIdx", "7.0/1"]);
            assert_eq!(copies(&stats), (0, 0));
        }
    }

    /// The first recorded mainnet frame, parsed the way the stream did before the single pass.
    fn recorded() -> (String, Shred) {
        let text = include_str!("../../benches/frames/frames.jsonl");
        let frame = text.lines().next().unwrap().to_owned();
        let v: Value = serde_json::from_str(&frame).unwrap();
        let shred = Shred::deserialize(v.pointer("/params/result").unwrap()).unwrap();
        (frame, shred)
    }

    #[tokio::test]
    async fn frames_are_classified_as_before_the_single_pass() {
        let counts = |stats: &StreamStats| {
            (
                stats.rpc_errors.load(Ordering::Relaxed),
                stats.malformed.load(Ordering::Relaxed),
            )
        };
        // (frame, rpc_errors, malformed): none of them is delivered.
        let cases = [
            // Ignored: the subscribe acknowledgement, and notifications without a payload.
            (r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#, 0, 0),
            (
                r#"{"jsonrpc":"2.0","method":"eth_subscription","params":{"subscription":"0x1"}}"#,
                0,
                0,
            ),
            (r#"{"jsonrpc":"2.0","params":null}"#, 0, 0),
            (r#"{"jsonrpc":"2.0","params":7}"#, 0, 0),
            // An error, whatever else the frame holds.
            (
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"x"}}"#,
                1,
                0,
            ),
            (r#"{"error":null}"#, 1, 0),
            (
                r#"{"error":{"code":1},"params":{"result":{"blockNumber":"zz"}}}"#,
                1,
                0,
            ),
            // A payload that is not a shred, and a text that is not JSON.
            (
                r#"{"jsonrpc":"2.0","method":"eth_subscription","params":{"result":{"blockNumber":"zz"}}}"#,
                0,
                1,
            ),
            (r#"{"params":{"result":null}}"#, 0, 1),
            ("not json", 0, 1),
        ];
        for (frame, rpc_errors, malformed) in cases {
            let (items, stats) = feed(Duration::ZERO, &[frame.to_owned()]).await;
            assert!(items.is_empty(), "{frame}");
            assert_eq!(counts(&stats), (rpc_errors, malformed), "{frame}");
        }

        // The one shape the single pass takes and the two passes ignored: positional `params`.
        let positional = r#"{"params":[{"blockNumber":7,"blockTimestamp":1,"shredIdx":0}]}"#;
        let (items, stats) = feed(Duration::ZERO, &[positional.to_owned()]).await;
        assert_eq!(seen(&items), ["7.0/0"]);
        assert_eq!(counts(&stats), (0, 0));

        let (frame, expected) = recorded();
        let (items, stats) = feed(Duration::ZERO, &[frame]).await;
        assert_eq!(counts(&stats), (0, 0));
        let [StreamItem::Shred { shred, .. }] = items.as_slice() else {
            panic!("not one shred: {items:?}");
        };
        assert_eq!(*shred, expected);
    }

    #[tokio::test]
    async fn state_changes_are_skipped_when_asked() {
        let (frame, mut expected) = recorded();
        assert!(!expected.state_changes.is_empty());
        expected.state_changes.clear();
        let (tx, mut rx) = mpsc::channel(4);
        let stats = StreamStats::default();
        let mut feed = Feed::new(&tx, Duration::ZERO, true);
        feed.on_text(&frame, Instant::now(), &stats).await.unwrap();
        let Some(StreamItem::Shred { shred, .. }) = rx.recv().await else {
            panic!("no shred");
        };
        assert_eq!(shred, expected);
    }

    #[tokio::test]
    async fn parsed_is_not_before_recv_and_bytes_are_counted() {
        let frames = [frame(7, 0, 1), frame(7, 1, 2)];
        let (items, stats) = feed(HOLD, &frames).await;
        assert_eq!(items.len(), 2);
        for item in &items {
            let StreamItem::Shred { recv, parsed, .. } = item else {
                panic!("not a shred: {item:?}");
            };
            assert!(parsed >= recv);
        }
        let bytes = (frames[0].len() + frames[1].len()) as u64;
        assert_eq!(stats.connection_bytes.load(Ordering::Relaxed), bytes);
    }
}
