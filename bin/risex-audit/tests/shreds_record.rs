//! `shreds record` against a WebSocket server of the test's own: how the recording ended decides the exit.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    io::ErrorKind,
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};

use tokio_tungstenite::tungstenite::{Message, WebSocket, accept};

/// One shred frame, as the node sends it.
const FRAME: &str = r#"{"params":{"result":{"blockNumber":1,"blockTimestamp":2,"shredIdx":0}}}"#;

/// A frame with a `params.result` that does not read as a shred (it has no timestamp): `check` refuses a recording
/// that holds one.
const UNREADABLE: &str = r#"{"params":{"result":{"blockNumber":1,"shredIdx":0}}}"#;

/// What the command did: its exit code, the report it printed, its stderr and the frames it wrote.
struct Run {
    code: Option<i32>,
    report: serde_json::Value,
    stderr: String,
    frames: String,
}

/// Waits for the one connection, until the command is gone: a command that fails before it connects fails the test
/// at once, not when the runner ends it.
fn connection(listener: &TcpListener, gone: &AtomicBool) -> WebSocket<TcpStream> {
    listener.set_nonblocking(true).unwrap();
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                // Some platforms give an accepted socket its listener's mode.
                stream.set_nonblocking(false).unwrap();
                return accept(stream).unwrap();
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(!gone.load(Relaxed), "the command ended without connecting");
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("{error}"),
        }
    }
}

/// Runs `shreds record --seconds N` against a server whose one connection is handed to `serve`.
fn record(seconds: u64, serve: impl FnOnce(WebSocket<TcpStream>) + Send + 'static) -> Run {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let gone = Arc::new(AtomicBool::new(false));
    let server = thread::spawn({
        let gone = Arc::clone(&gone);
        move || serve(connection(&listener, &gone))
    });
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
    gone.store(true, Relaxed);
    server.join().unwrap();
    Run {
        code: out.status.code(),
        report: serde_json::from_slice(&out.stdout).unwrap_or_default(),
        stderr: String::from_utf8(out.stderr).unwrap(),
        frames: std::fs::read_to_string(dir.path().join("frames.jsonl")).unwrap(),
    }
}

/// The seconds the report says the recording lasted: never fewer than asked, and not many more on a loaded runner.
fn assert_took_about(run: &Run, seconds: u64) {
    let took = run.report["seconds"].as_u64().unwrap();
    assert!((seconds..seconds + 5).contains(&took), "{}", run.report);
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
    assert!(
        run.report["seconds"].as_u64().unwrap() < 5,
        "{}",
        run.report
    );
    assert!(
        run.stderr.contains("ended after") && run.stderr.contains("of 60 s: the stream closed"),
        "{}",
        run.stderr
    );
    assert!(run.frames.is_empty());
}

/// A peer that is gone without a close frame (a node restarted, a proxy timed out) is an early end like a close: the
/// report is printed and the file written, and the line names the error.
#[test]
fn a_stream_that_drops_exits_1() {
    let run = record(60, drop);
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["ended"], "dropped");
    assert!(
        run.stderr.contains("ended after") && run.stderr.contains("the connection failed: "),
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
    assert_took_about(&run, 1);
    assert_eq!(run.frames.lines().count() as u64, run.report["frames"]);
    assert!(run.report["frames"].as_u64().unwrap() > 1);
    assert_eq!(run.report["first_whole_block"], 1);
    assert_eq!(run.report["unreadable"], 0);
}

/// A frame that is JSON with a `params.result` that does not read as a shred is written all the same, and counted:
/// `check` refuses a recording that holds one, so the recording is not a clean one and the command exits 1, though it
/// lasted to `--seconds`.
#[test]
fn a_frame_that_does_not_read_as_a_shred_is_counted_and_exits_1() {
    let run = record(1, |mut ws| {
        ws.send(Message::text(UNREADABLE)).unwrap();
        while ws.read().is_ok() {}
    });
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["ended"], "seconds");
    assert_eq!(run.report["unreadable"], 1);
    assert_eq!(run.report["first_whole_block"], serde_json::Value::Null);
    assert!(
        run.stderr
            .contains("1 line(s) that did not read as a shred"),
        "{}",
        run.stderr
    );
    assert!(!run.stderr.contains("not JSON"), "{}", run.stderr);
    assert_eq!(run.frames, format!("{UNREADABLE}\n"));
}

/// Sends `frame` once and then holds the connection, and runs `record` for a second against it.
fn record_one(frame: &str) -> Run {
    let frame = frame.to_owned();
    record(1, move |mut ws| {
        ws.send(Message::text(frame)).unwrap();
        while ws.read().is_ok() {}
    })
}

/// A text frame that is not JSON is written all the same, and counted as `check` counts it (`unparsed`): `check`
/// refuses a recording that holds one, so the command exits 1 though it lasted to `--seconds`.
#[test]
fn a_text_frame_that_is_not_json_is_counted_and_exits_1() {
    let run = record_one("ping");
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["ended"], "seconds");
    assert_eq!(run.report["unparsed"], 1);
    assert_eq!(run.report["unreadable"], 0);
    assert!(run.stderr.contains("1 line(s) not JSON"), "{}", run.stderr);
    // The count that is 0 is not named.
    assert!(!run.stderr.contains("read as a shred"), "{}", run.stderr);
    assert_eq!(run.frames, "ping\n");
}

/// JSON allows a newline between tokens, so a shred frame may hold one. It is written as it arrived, and `check` reads
/// the file by line: each piece is a line that is not JSON and there is no shred. The recorder reports what `check`
/// reads, not what the stream does, so the shred is not counted as recorded.
#[test]
fn a_shred_frame_with_a_newline_between_its_tokens_is_counted_as_check_reads_it() {
    let (head, tail) = FRAME.split_at(FRAME.find("\"result\"").unwrap());
    let split = format!("{head}\n{tail}");
    let run = record_one(&split);
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["frames"], 1);
    assert_eq!(run.report["unparsed"], 2);
    assert_eq!(run.report["first_whole_block"], serde_json::Value::Null);
    assert_eq!(run.report["last"], serde_json::Value::Null);
    assert_eq!(run.frames, format!("{split}\n"));
}

/// The newline the recorder writes after a frame is one more than the frame's own: a frame that ends with one is
/// followed by a blank line, which `check` counts as a line that is not JSON. The shred in it is read.
#[test]
fn a_shred_frame_ending_with_a_newline_is_followed_by_a_blank_line_that_is_counted() {
    let run = record_one(concat!(
        r#"{"params":{"result":{"blockNumber":1,"blockTimestamp":2,"shredIdx":0}}}"#,
        "\n"
    ));
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["unparsed"], 1);
    assert_eq!(run.report["first_whole_block"], 1);
    assert_eq!(run.frames, format!("{FRAME}\n\n"));
}

/// A stream that sends nothing is silent only once the recorder's `SILENCE` has passed: before `--seconds` is up it
/// does not end the recording as silent, and the wait for a frame does not run past it. A recording with no shred is a
/// stage that did no work all the same, so the command exits 1 (`ended` is still `seconds`).
#[test]
fn a_stream_quiet_for_less_than_the_silence_records_no_shred_and_exits_1() {
    let run = record(1, |mut ws| while ws.read().is_ok() {});
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["ended"], "seconds");
    assert_eq!(run.report["last"], serde_json::Value::Null);
    assert_took_about(&run, 1);
    assert!(run.stderr.contains("no shred"), "{}", run.stderr);
}

/// The subscription's answer, or its refusal, is the only frame a recording may hold before `--seconds` is up: it is
/// JSON and no shred, so it is not counted as unreadable, and the recording holds no shred. Exit 1.
#[test]
fn a_recording_of_only_the_subscriptions_answer_exits_1() {
    let run = record_one(r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#);
    assert_eq!(run.code, Some(1), "{}", run.report);
    assert_eq!(run.report["ended"], "seconds");
    assert_eq!(run.report["frames"], 1);
    assert_eq!(run.report["unparsed"], 0);
    assert_eq!(run.report["unreadable"], 0);
    assert_eq!(run.report["last"], serde_json::Value::Null);
}
