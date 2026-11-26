//! Long-lived shred stream client: subscribes to the node's `shreds` feed, reconnects with capped exponential
//! backoff, and tells the consumer where the sequence is no longer contiguous so it can resync.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;

use super::wire::{Frame, RawStorage, Shred, ShredNoState, ShredRaw};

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
    /// Deliver shreds without their `state_changes` (an empty map), for a consumer that does not read
    /// them: they are half of the stream's bytes and more than half of the parse. They are then not
    /// looked at, so a shred whose `stateChanges` is not well formed is delivered, not counted malformed.
    Skip,
    /// As `Skip`, and keep their text with the shred ([`StreamItem::Shred::storage`]), to be decoded only
    /// when something needs it.
    Raw,
    /// Parse them into `Shred::state_changes`.
    Parsed,
}

impl StreamConfig {
    /// A config for `ws_url` that parses everything.
    pub const fn new(ws_url: Url) -> Self {
        Self {
            ws_url,
            state_changes: StateChanges::Parsed,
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
        /// The text of the shred's `stateChanges`, with [`StateChanges::Raw`] when the frame had it.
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

/// [`one_pass`] for [`StateChanges::Raw`]: the shred without its state changes and their text.
fn one_pass_raw(text: &str) -> Option<(Shred, Option<RawStorage>)> {
    let Frame {
        error: false,
        params,
    } = serde_json::from_str::<Frame<ShredRaw<'_>>>(text).ok()?
    else {
        return None;
    };
    let s = params.result;
    let storage = s.state_changes.map(|raw| RawStorage::new(raw.get()));
    let shred = ShredNoState {
        block_number: s.block_number,
        block_timestamp: s.block_timestamp,
        shred_idx: s.shred_idx,
        starting_tx_index: s.starting_tx_index,
        starting_log_index: s.starting_log_index,
        transactions: s.transactions,
    };
    Some((shred.into(), storage))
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
    const fn new(out: &'a mpsc::Sender<StreamItem>, state_changes: StateChanges) -> Self {
        Self {
            out,
            last: None,
            resumed: false,
            first: None,
            seen: 0,
            state_changes,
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
                format!("no frame within {} s", HEARTBEAT_TIMEOUT.as_secs())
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
        let mut storage = None;
        let shred = match self.state_changes {
            StateChanges::Skip => one_pass::<ShredNoState>(text),
            StateChanges::Raw => one_pass_raw(text).map(|(shred, raw)| {
                storage = raw;
                shred
            }),
            StateChanges::Parsed => one_pass::<Shred>(text),
        };
        let shred = match shred {
            Some(shred) => shred,
            // One frame per connection (the subscribe ack) and faults: the two passes say which.
            None => match two_pass(text, stats) {
                Some(mut shred) => {
                    if self.state_changes != StateChanges::Parsed {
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
#[allow(clippy::unwrap_used)]
mod tests {
    use alloy::primitives::Address;
    use tokio::time::timeout;

    use super::*;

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

    /// Feeds `frames` to a `Feed`: what the consumer received.
    async fn feed(frames: &[String]) -> (Vec<StreamItem>, StreamStats) {
        let (tx, mut rx) = mpsc::channel(64);
        let stats = StreamStats::default();
        let mut feed = Feed::new(&tx, StateChanges::Parsed);
        for frame in frames {
            feed.on_text(frame, Instant::now(), &stats).await.unwrap();
        }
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
    /// `cargo test -p rise-source record_frames -- --ignored`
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

    #[tokio::test]
    async fn a_repeated_first_shred_is_counted_and_dropped() {
        let frames = [frame(7, 0, 1), frame(7, 0, 1), frame(7, 1, 0)];
        let (items, stats) = feed(&frames).await;
        assert_eq!(seen(&items), ["7.0/1", "7.1/0"]);
        assert_eq!(copies(&stats), (1, 0));
    }

    #[tokio::test]
    async fn a_differing_copy_is_counted_as_differing() {
        let frames = [frame(7, 0, 1), frame(7, 0, 2), frame(7, 1, 0)];
        // The first copy was already delivered when the differing one came.
        let (items, stats) = feed(&frames).await;
        assert_eq!(seen(&items), ["7.0/1", "7.1/0"]);
        assert_eq!(copies(&stats), (1, 1));
    }

    #[tokio::test]
    async fn a_first_shred_repeated_after_shred_one_is_still_a_gap() {
        let frames = [frame(7, 0, 1), frame(7, 1, 0), frame(7, 0, 1)];
        let (items, stats) = feed(&frames).await;
        assert_eq!(seen(&items), ["7.0/1", "7.1/0", "gap ShredIdx", "7.0/1"]);
        assert_eq!(copies(&stats), (0, 0));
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
            let (items, stats) = feed(&[frame.to_owned()]).await;
            assert!(items.is_empty(), "{frame}");
            assert_eq!(counts(&stats), (rpc_errors, malformed), "{frame}");
        }

        // The one shape the single pass takes and the two passes ignored: positional `params`.
        let positional = r#"{"params":[{"blockNumber":7,"blockTimestamp":1,"shredIdx":0}]}"#;
        let (items, stats) = feed(&[positional.to_owned()]).await;
        assert_eq!(seen(&items), ["7.0/0"]);
        assert_eq!(counts(&stats), (0, 0));

        let (frame, expected) = recorded();
        let (items, stats) = feed(&[frame]).await;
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
        let mut feed = Feed::new(&tx, StateChanges::Skip);
        feed.on_text(&frame, Instant::now(), &stats).await.unwrap();
        let Some(StreamItem::Shred { shred, .. }) = rx.recv().await else {
            panic!("no shred");
        };
        assert_eq!(shred, expected);
    }

    /// `Raw` keeps the text: each contract's words decode to what `Parsed` built, an absent contract has
    /// none, and `Skip` keeps nothing. The shred itself carries no state changes in either.
    #[tokio::test]
    async fn raw_state_changes_decode_to_what_parsing_builds() {
        let (frame, expected) = recorded();
        assert!(expected.state_changes.len() > 1);
        let delivered = async |mode| {
            let (tx, mut rx) = mpsc::channel(4);
            let stats = StreamStats::default();
            let mut feed = Feed::new(&tx, mode);
            feed.on_text(&frame, Instant::now(), &stats).await.unwrap();
            let Some(StreamItem::Shred { shred, storage, .. }) = rx.recv().await else {
                panic!("no shred");
            };
            (shred, storage)
        };
        let (shred, storage) = delivered(StateChanges::Raw).await;
        assert!(shred.state_changes.is_empty());
        let storage = storage.unwrap();
        for (contract, change) in &expected.state_changes {
            assert_eq!(storage.words(*contract).unwrap(), change.storage);
        }
        assert!(
            storage
                .words(Address::repeat_byte(0xee))
                .unwrap()
                .is_empty()
        );
        assert!(delivered(StateChanges::Skip).await.1.is_none());
        assert!(delivered(StateChanges::Parsed).await.1.is_none());
    }

    #[tokio::test]
    async fn parsed_is_not_before_recv_and_bytes_are_counted() {
        let frames = [frame(7, 0, 1), frame(7, 1, 2)];
        let (items, stats) = feed(&frames).await;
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

    #[test]
    fn a_next_shred_is_classified_against_the_last() {
        use GapReason::{ShredIdx, SkippedBlock};
        // (last, next, reason)
        let cases = [
            ((7, 3), (7, 4), None),
            ((7, 3), (7, 5), Some(ShredIdx)),
            ((7, 3), (7, 2), Some(ShredIdx)),
            ((7, 3), (8, 0), None),
            ((7, 3), (8, 1), Some(ShredIdx)),
            ((7, 3), (9, 0), Some(SkippedBlock)),
            ((7, 3), (6, 0), Some(SkippedBlock)),
            ((7, 3), (6, 4), Some(SkippedBlock)),
            ((u64::MAX, 3), (0, 0), Some(SkippedBlock)),
            ((7, u32::MAX), (7, 0), Some(ShredIdx)),
        ];
        for (last, next, reason) in cases {
            assert_eq!(classify(last, next), reason, "{last:?} then {next:?}");
        }
    }

    #[tokio::test]
    async fn a_skipped_or_backwards_block_is_a_gap() {
        let frames = [frame(7, 0, 0), frame(9, 0, 0), frame(8, 0, 0)];
        let (items, _) = feed(&frames).await;
        assert_eq!(
            seen(&items),
            [
                "7.0/0",
                "gap SkippedBlock",
                "9.0/0",
                "gap SkippedBlock",
                "8.0/0"
            ]
        );
    }

    #[tokio::test]
    async fn an_immediate_repeat_of_a_later_shred_is_dropped_without_a_gap() {
        let frames = [
            frame(7, 0, 0),
            frame(7, 1, 0),
            frame(7, 1, 0),
            frame(7, 2, 0),
        ];
        let (items, stats) = feed(&frames).await;
        assert_eq!(seen(&items), ["7.0/0", "7.1/0", "7.2/0"]);
        assert_eq!(copies(&stats), (0, 0));
    }

    #[tokio::test]
    async fn the_first_shred_after_a_reconnect_is_a_gap_even_when_it_follows() {
        let (tx, mut rx) = mpsc::channel(8);
        let stats = StreamStats::default();
        let mut feed = Feed::new(&tx, StateChanges::Parsed);
        feed.on_text(&frame(7, 0, 0), Instant::now(), &stats)
            .await
            .unwrap();
        feed.resumed = true;
        feed.on_text(&frame(7, 1, 0), Instant::now(), &stats)
            .await
            .unwrap();
        // Only the first shred of the connection: the next one is judged by its index alone.
        feed.on_text(&frame(7, 2, 0), Instant::now(), &stats)
            .await
            .unwrap();
        drop(tx);
        let mut items = Vec::new();
        while let Some(item) = rx.recv().await {
            items.push(item);
        }
        assert_eq!(seen(&items), ["7.0/0", "gap Reconnect", "7.1/0", "7.2/0"]);
    }

    /// A local node that, on each of its two connections, reads the subscribe and sends these frames; the
    /// first connection then closes and the second stays open.
    async fn serve_two_connections(frames: [Vec<String>; 2]) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move {
            for (n, frames) in frames.into_iter().enumerate() {
                let (socket, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
                let subscribe = ws.next().await.unwrap().unwrap();
                assert_eq!(subscribe.into_text().unwrap().as_str(), SUBSCRIBE);
                for frame in frames {
                    ws.send(Message::text(frame)).await.unwrap();
                }
                if n == 0 {
                    ws.close(None).await.unwrap();
                } else {
                    std::future::pending::<()>().await;
                }
            }
        });
        url
    }

    #[tokio::test]
    async fn a_dropped_connection_is_reconnected_and_the_next_shred_follows_a_gap() {
        let url = serve_two_connections([vec![frame(7, 0, 1)], vec![frame(7, 1, 0)]]).await;
        let (tx, mut rx) = mpsc::channel(16);
        let (stop, stopped) = watch::channel(false);
        let stats = Arc::new(StreamStats::default());
        let task = tokio::spawn(run_stream_with_stats(
            StreamConfig::new(url),
            tx,
            stopped,
            Arc::clone(&stats),
        ));
        let mut items = Vec::new();
        while items.len() < 6 {
            let item = timeout(Duration::from_secs(10), rx.recv())
                .await
                .unwrap()
                .unwrap();
            items.push(item);
        }
        stop.send(true).unwrap();
        task.await.unwrap();
        let sequence: Vec<&str> = items
            .iter()
            .map(|item| match item {
                StreamItem::Connected => "connected",
                StreamItem::Shred { .. } => "shred",
                StreamItem::Gap { .. } => "gap",
                StreamItem::Disconnected { .. } => "disconnected",
            })
            .collect();
        assert_eq!(
            sequence,
            [
                "connected",
                "shred",
                "disconnected",
                "connected",
                "gap",
                "shred"
            ]
        );
        assert!(matches!(
            items[4],
            StreamItem::Gap {
                after: Some((7, 0)),
                next: (7, 1),
                reason: GapReason::Reconnect
            }
        ));
    }

    /// A peer whose subscription died but that still answers pings is silent: it is dropped and reopened.
    #[tokio::test]
    async fn pings_do_not_keep_a_silent_subscription_alive() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            ws.next().await.unwrap().unwrap();
            loop {
                if ws.send(Message::Ping(Default::default())).await.is_err() {
                    return;
                }
                sleep(Duration::from_millis(500)).await;
            }
        });
        let (tx, mut rx) = mpsc::channel(16);
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(run_stream_with_stats(
            StreamConfig::new(url),
            tx,
            stopped,
            Arc::new(StreamStats::default()),
        ));
        let mut reason = None;
        while reason.is_none() {
            let item = timeout(Duration::from_secs(10), rx.recv())
                .await
                .unwrap()
                .unwrap();
            if let StreamItem::Disconnected { reason: why, .. } = item {
                reason = Some(why);
            }
        }
        stop.send(true).unwrap();
        task.await.unwrap();
        assert!(reason.unwrap().starts_with("no frame within"));
    }
}
