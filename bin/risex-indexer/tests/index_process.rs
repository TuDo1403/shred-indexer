//! `shred-indexer index --metrics`: the standing builder as a process, which is how compose and helm run it, says its
//! counters at its own endpoint.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use alloy::primitives::B256;
use rise_log::{LoggedBlock, Meta, write_segment};
use risex_testkit::child::Reaped;

/// A log of one sealed segment, blocks 101 to 110, and a damaged anchor at block 100: the newest anchor's registry
/// cannot be read, so every pass fails in that part and the event index is built all the same.
fn log_with_a_damaged_anchor() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let meta = Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: Vec::new(),
    };
    let blocks: Vec<_> = (101..=110)
        .map(|number| LoggedBlock {
            number,
            hash: B256::repeat_byte(number as u8),
            timestamp: 1_000 + number,
            txs: Vec::new(),
        })
        .collect();
    write_segment(dir.path(), &meta, &blocks, 3).unwrap();
    let anchor = rise_history::anchor_path(dir.path(), 100);
    std::fs::create_dir_all(anchor.parent().unwrap()).unwrap();
    std::fs::write(anchor, b"not a snapshot").unwrap();
    dir
}

/// The body of `GET /metrics` at `addr`, or `None` while nothing answers.
fn metrics(addr: &str) -> Option<String> {
    let mut conn = std::net::TcpStream::connect(addr).ok()?;
    conn.write_all(b"GET /metrics HTTP/1.1\r\n\r\n").ok()?;
    let mut answer = String::new();
    conn.read_to_string(&mut answer).ok()?;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    Some(answer.split_once("\r\n\r\n").unwrap().1.to_owned())
}

/// The value of the sample `name` in `body`.
fn sample(body: &str, name: &str) -> u64 {
    let line = body.lines().find_map(|line| line.strip_prefix(name));
    line.unwrap_or_else(|| panic!("no {name} in\n{body}"))
        .trim()
        .parse()
        .unwrap()
}

/// The builder `compose` and `helm` run: it says where it listens, counts each pass that finishes and each part of
/// one that failed, says the block the index covers, says nothing of a run it does not have, and exits 0 on SIGTERM.
/// The counter an alert reads moves in this process and not in the indexer's, which builds nothing in those stacks.
#[test]
fn the_standing_builder_serves_what_it_counts_and_stops_on_sigterm() {
    let log = log_with_a_damaged_anchor();
    // Killed if the test fails before it waits: the builder runs until it is signalled.
    let mut child = Reaped::new(
        Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
            .args(["index", "--idle", "1", "--log"])
            .arg(log.path())
            .args(["--metrics", "127.0.0.1:0"])
            .env("NO_COLOR", "1")
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(child.stderr.take().unwrap());
    let addr = loop {
        let mut line = String::new();
        assert!(
            lines.read_line(&mut line).unwrap() > 0,
            "the process ended before it listened"
        );
        if let Some(rest) = line.split("addr=").nth(1) {
            break rest.split_whitespace().next().unwrap().to_owned();
        }
    };
    let until = Instant::now() + Duration::from_secs(20);
    let body = loop {
        let body = metrics(&addr).unwrap();
        if sample(&body, "shred_indexer_index_failures_total ") >= 1 {
            break body;
        }
        assert!(
            Instant::now() < until,
            "no failed pass was counted:\n{body}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(sample(&body, "shred_indexer_index_passes_total ") >= 1);
    assert_eq!(sample(&body, "shred_indexer_index_covered_block "), 110);
    assert!(!body.contains("shred_indexer_build_info"), "{body}");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(began.elapsed() < Duration::from_secs(10), "it did not stop");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
}
