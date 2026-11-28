//! The stream client's unit tests: frames to items, gaps, and a session against a local node.
#![allow(clippy::unwrap_used)]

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
    let mut feed = Feed::new(&tx, StateChanges::Skip);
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
    let text = include_str!("../../../benches/frames/frames.jsonl");
    let frame = text.lines().next().unwrap().to_owned();
    let v: Value = serde_json::from_str(&frame).unwrap();
    let shred = Shred::deserialize(v.pointer("/params/result").unwrap()).unwrap();
    // The frame's own header: a field misnamed here is read as absent, and `Skip` and `Raw` would agree.
    assert_eq!(shred.starting_tx_index, Some(0));
    assert_eq!(shred.starting_log_index, Some(0));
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
    let (frame, expected) = recorded();
    assert!(frame.contains("stateChanges"));
    let (tx, mut rx) = mpsc::channel(4);
    let stats = StreamStats::default();
    let mut feed = Feed::new(&tx, StateChanges::Skip);
    feed.on_text(&frame, Instant::now(), &stats).await.unwrap();
    let Some(StreamItem::Shred { shred, .. }) = rx.recv().await else {
        panic!("no shred");
    };
    assert_eq!(shred, expected);
}

/// `Raw` keeps the text: each contract's words decode to what the frame lists, an absent contract has none, and
/// `Skip` keeps nothing.
#[tokio::test]
async fn raw_state_changes_decode_to_what_the_frame_lists() {
    #[derive(Deserialize)]
    struct Account {
        storage: std::collections::HashMap<alloy::primitives::U256, alloy::primitives::U256>,
    }
    let (frame, expected) = recorded();
    let v: Value = serde_json::from_str(&frame).unwrap();
    let listed: std::collections::BTreeMap<Address, Account> =
        serde_json::from_value(v.pointer("/params/result/stateChanges").unwrap().clone()).unwrap();
    assert!(listed.len() > 1);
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
    assert_eq!(shred.starting_tx_index, expected.starting_tx_index);
    let storage = storage.unwrap();
    for (contract, change) in &listed {
        assert_eq!(storage.words(*contract).unwrap(), change.storage);
    }
    assert!(
        storage
            .words(Address::repeat_byte(0xee))
            .unwrap()
            .is_empty()
    );
    assert!(delivered(StateChanges::Skip).await.1.is_none());
}

/// With `Raw`, every shred comes with a text: a frame that has no `stateChanges` (missing, or `null`, in the
/// single pass or where it falls to the two passes) gets `null`, which is no map of accounts. A shred with no
/// text at all could not be told from a transaction that is not the last of its shred, and a later shred's words
/// would settle the marks it raised.
#[tokio::test]
async fn raw_delivers_null_for_a_frame_without_state_changes() {
    let plain = frame(7, 0, 1);
    let null = plain.replace(r#""shredIdx":0,"#, r#""shredIdx":0,"stateChanges":null,"#);
    // A repeated member fails the single pass and not the two: the value is read last-wins.
    let two_pass = plain.replace(
        r#""blockTimestamp":1,"#,
        r#""blockTimestamp":1,"blockTimestamp":1,"#,
    );
    assert!(null.contains("stateChanges") && one_pass(&null, true).is_some());
    assert!(one_pass(&two_pass, true).is_none());
    for text in [plain, null, two_pass] {
        for (mode, kept) in [(StateChanges::Raw, true), (StateChanges::Skip, false)] {
            let (tx, mut rx) = mpsc::channel(4);
            let stats = StreamStats::default();
            let mut feed = Feed::new(&tx, mode);
            feed.on_text(&text, Instant::now(), &stats).await.unwrap();
            let Some(StreamItem::Shred { storage, .. }) = rx.recv().await else {
                panic!("no shred: {text}");
            };
            assert_eq!(storage.is_some(), kept, "{mode:?}: {text}");
            if let Some(storage) = storage {
                assert!(storage.words(Address::repeat_byte(1)).is_err(), "{text}");
            }
        }
    }
}

/// The frames that come without `stateChanges` are counted, with `Raw` only: a `Skip` run does not ask for them.
#[tokio::test]
async fn frames_without_state_changes_are_counted_when_raw() {
    let (frame_with, _) = recorded();
    let frames = [frame(7, 0, 1), frame_with, frame(8, 0, 0)];
    for (mode, counted) in [(StateChanges::Raw, 2), (StateChanges::Skip, 0)] {
        let (tx, _rx) = mpsc::channel(16);
        let stats = StreamStats::default();
        let mut feed = Feed::new(&tx, mode);
        for text in &frames {
            feed.on_text(text, Instant::now(), &stats).await.unwrap();
        }
        assert_eq!(
            stats.missing_state_changes.load(Ordering::Relaxed),
            counted,
            "{mode:?}"
        );
    }
}

/// The text a `Raw` shred without one is given is built once: the shreds share it, so none of them allocates.
#[tokio::test]
async fn shreds_without_state_changes_share_one_null_text() {
    let (tx, mut rx) = mpsc::channel(4);
    let stats = StreamStats::default();
    let mut feed = Feed::new(&tx, StateChanges::Raw);
    for idx in 0..2 {
        feed.on_text(&frame(7, idx, 1), Instant::now(), &stats)
            .await
            .unwrap();
    }
    let mut texts = Vec::new();
    for _ in 0..2 {
        let Some(StreamItem::Shred { storage, .. }) = rx.recv().await else {
            panic!("no shred");
        };
        texts.push(storage.unwrap().into_text());
    }
    assert!(Arc::ptr_eq(&texts[0], &texts[1]));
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
    let mut feed = Feed::new(&tx, StateChanges::Skip);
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
    assert!(reason.unwrap().starts_with("no text frame within"));
}
