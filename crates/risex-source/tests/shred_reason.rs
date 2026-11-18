//! A disconnection says why, and what it says never holds the credentials of the URL.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{sync::Arc, time::Duration};

use risex_source::shred::{StreamConfig, StreamItem, StreamStats, run_stream_with_stats};
use tokio::sync::{mpsc, watch};

#[tokio::test]
async fn a_refused_connection_is_a_disconnection_that_names_the_refusal_without_the_token() {
    // A port that was free a moment ago: nothing listens on it.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = format!("ws://user:hunter2@127.0.0.1:{port}/feed?token=SECRET-TOKEN");
    let (out, mut items) = mpsc::channel(8);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(run_stream_with_stats(
        StreamConfig::new(url.parse().unwrap()),
        out,
        stopped,
        Arc::new(StreamStats::default()),
    ));
    let item = tokio::time::timeout(Duration::from_secs(10), items.recv())
        .await
        .expect("no disconnection was reported")
        .unwrap();
    let _ = stop.send(true);
    task.await.unwrap();
    let StreamItem::Disconnected { reason, .. } = item else {
        panic!("not a disconnection: {item:?}");
    };
    assert!(
        reason.to_lowercase().contains("refused"),
        "the reason does not name the refusal: {reason}"
    );
    for secret in ["SECRET-TOKEN", "hunter2", "token="] {
        assert!(!reason.contains(secret), "{secret} is in: {reason}");
    }
}
