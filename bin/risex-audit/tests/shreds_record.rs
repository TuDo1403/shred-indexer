//! `shreds record` against a WebSocket server of the test's own: how the recording ended decides the exit.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    net::{TcpListener, TcpStream},
    process::Command,
    thread,
    time::Duration,
};

use tokio_tungstenite::tungstenite::{Message, WebSocket, accept};

/// One shred frame, as the node sends it.
const FRAME: &str = r#"{"params":{"result":{"blockNumber":1,"shredIdx":0}}}"#;

/// What the command did: its exit code, the report it printed, its stderr and the frames it wrote.
struct Run {
    code: Option<i32>,
    report: serde_json::Value,
    stderr: String,
    frames: String,
}

/// Runs `shreds record --seconds N` against a server whose one connection is handed to `serve`.
fn record(seconds: u64, serve: impl FnOnce(WebSocket<TcpStream>) + Send + 'static) -> Run {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || serve(accept(listener.accept().unwrap().0).unwrap()));
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_risex-audit"))
        .args([
            "shreds",
            "record",
            "--ws",
            &url,
            "--seconds",
            &seconds.to_string(),
            "--out",
        ])
        .arg(dir.path())
        .output()
        .unwrap();
    server.join().unwrap();
    Run {
        code: out.status.code(),
        report: serde_json::from_slice(&out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
        frames: std::fs::read_to_string(dir.path().join("frames.jsonl")).unwrap(),
    }
}

/// A stream that closes at once recorded nothing of what was asked: exit 1, with the report printed and the
/// file written.
#[test]
fn a_stream_that_closes_at_once_exits_1() {
    let run = record(60, |mut ws| {
        ws.close(None).unwrap();
        while ws.read().is_ok() {}
    });
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["ended"], "closed");
    assert_eq!(run.report["seconds"], 0);
    assert!(
        run.stderr.contains("closed after 0 s of 60 s"),
        "{}",
        run.stderr
    );
    assert!(run.frames.is_empty());
}

/// A stream that sends until `--seconds` is up is a recording that reached it, whatever the stream does next.
#[test]
fn a_stream_that_lasts_to_the_end_exits_0() {
    let run = record(1, |mut ws| {
        // Stops sending a few seconds on, if the client is still there (it is not).
        for _ in 0..100 {
            if ws.send(Message::text(FRAME)).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    });
    assert_eq!(run.code, Some(0), "{}", run.report);
    assert_eq!(run.report["ended"], "seconds");
    assert_eq!(run.report["seconds"], 1);
    assert_eq!(run.frames.lines().count() as u64, run.report["frames"]);
    assert!(run.report["frames"].as_u64().unwrap() > 1);
}

/// A stream that sends nothing is silent only once the recorder's `SILENCE` has passed: before `--seconds` is up it
/// is a recording of what was asked, and the wait for a frame does not run past it.
#[test]
fn a_stream_quiet_for_less_than_the_silence_exits_0() {
    let run = record(1, |mut ws| while ws.read().is_ok() {});
    assert_eq!(run.code, Some(0), "{}", run.report);
    assert_eq!(run.report["ended"], "seconds");
    assert_eq!(run.report["seconds"], 1);
}

/// A connection that stays open and sends nothing for ten seconds (the recorder's `SILENCE`) ended the recording
/// early too.
#[test]
fn a_silent_stream_exits_1() {
    let run = record(60, |mut ws| while ws.read().is_ok() {});
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["ended"], "silent");
    assert_eq!(run.report["seconds"], 10);
    assert!(run.stderr.contains("silent for 10 s"), "{}", run.stderr);
}
