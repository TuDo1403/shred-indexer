//! The first consumer: what it reports at each commit, on records and rows built by hand, and the program
//! itself against a ring a publisher wrote.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, I256, U256};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
};
use risex_views::{At, Change, Leg, LegInput, MarketRow, RiskRecord, Shard, Update, Verdict};
use risex_watch::watch::{Kind, Line, Watcher};

fn wad(n: i128) -> U256 {
    U256::from(n.unsigned_abs()) * U256::from(10u64).pow(U256::from(18))
}

fn iwad(n: i128) -> I256 {
    let magnitude = I256::from_raw(wad(n));
    if n < 0 { -magnitude } else { magnitude }
}

/// A market whose maintenance margin is a twentieth of the notional.
fn row(mark: i128) -> MarketRow {
    MarketRow {
        market: 1,
        mark: Some(wad(mark)),
        accumulated_funding: 0,
        maintenance_margin_factor: wad(20),
        has_book: true,
    }
}

/// A long of 10 bought at 1,000, with this much collateral behind it, margined across the account or by the
/// position's own balance.
fn account(user: u32, mode: MarginMode, collateral: i128) -> RiskRecord {
    let isolated = mode == MarginMode::Isolated;
    RiskRecord {
        user,
        address: Address::repeat_byte(user as u8),
        active: true,
        stored: Some(iwad(if isolated { 0 } else { collateral })),
        legs: vec![Leg {
            market: 1,
            margin_mode: mode,
            input: Ok(LegInput {
                position: Position {
                    size: 10 * 10i128.pow(18),
                    quote: -10_000 * 10i128.pow(18),
                    last_funding: 0,
                    leverage: 10,
                    margin_mode: mode,
                    isolated_balance: if isolated {
                        wad(collateral).to::<u128>()
                    } else {
                        0
                    },
                },
                pnl: I256::ZERO,
                buy: U256::ZERO,
                sell: U256::ZERO,
                order_notional: U256::ZERO,
                gaps: Gaps::default(),
            }),
        }],
    }
}

struct Run {
    shard: Shard,
    watcher: Watcher,
    block: u64,
}

impl Run {
    fn new() -> Self {
        Self {
            shard: Shard::new(),
            watcher: Watcher::default(),
            block: 0,
        }
    }

    /// Applies `updates` and a commit to the shard, and what the watcher says of it.
    fn commit(&mut self, updates: Vec<Update>) -> Vec<Line> {
        let mut changes: Vec<Change> = Vec::new();
        let records: Vec<u32> = updates
            .iter()
            .filter_map(|update| match update {
                Update::Record(record) => Some(record.user),
                _ => None,
            })
            .collect();
        for update in updates {
            self.shard.apply(update, &mut changes);
        }
        self.shard.apply(Update::Commit, &mut changes);
        self.block += 1;
        let at = At {
            block: self.block,
            tx: 0,
        };
        self.watcher.commit(&self.shard, &records, &changes, at)
    }
}

fn kinds(lines: &[Line]) -> Vec<String> {
    lines
        .iter()
        .map(|line| match &line.kind {
            Kind::Verdict { verdict, .. } => format!("{}:{:?}:{verdict:?}", line.user, line.market),
            Kind::BelowZero { below, .. } => {
                format!("{}:{:?}:below_zero={below}", line.user, line.market)
            }
        })
        .collect()
}

#[test]
fn a_unit_that_turns_liquidatable_gives_one_line() {
    let mut run = Run::new();
    let opening = run.commit(vec![
        Update::Market(row(1000)),
        Update::Record(account(7, MarginMode::Cross, 1_000)),
    ]);
    assert!(opening.is_empty(), "healthy at the start: {opening:?}");
    let lines = run.commit(vec![Update::Market(row(940))]);
    assert_eq!(kinds(&lines), ["7:None:Liquidatable"]);
    let Kind::Verdict {
        balance, margin, ..
    } = lines[0].kind
    else {
        panic!("a verdict line");
    };
    assert_eq!(balance, Some(iwad(400)), "1,000 collateral less 600 lost");
    assert!(margin.is_some());
    assert_eq!(lines[0].address, Address::repeat_byte(7));
}

#[test]
fn a_balance_that_crosses_below_zero_by_a_mark_move_gives_a_line_and_back_above_another() {
    let mut run = Run::new();
    run.commit(vec![
        Update::Market(row(1000)),
        Update::Record(account(7, MarginMode::Cross, 1_000)),
    ]);
    run.commit(vec![Update::Market(row(940))]);
    // No record in this commit: the account is found because it is unhealthy.
    let lines = run.commit(vec![Update::Market(row(800))]);
    assert_eq!(kinds(&lines), ["7:None:Closeout", "7:None:below_zero=true"]);
    let Kind::BelowZero { balance, .. } = lines[1].kind else {
        panic!("a below-zero line");
    };
    assert_eq!(balance, Some(iwad(-1_000)));
    // Back to healthy: no record, and the account is not unhealthy now, but it was below zero.
    let lines = run.commit(vec![Update::Market(row(1000))]);
    assert_eq!(kinds(&lines), ["7:None:Healthy", "7:None:below_zero=false"]);
}

/// A mark that disappears makes the balance unknown, not zero or above: the account is still below zero as far as
/// anything knows, and a mark that comes back is not a second crossing.
#[test]
fn an_unknown_balance_is_neither_a_return_nor_a_second_crossing() {
    let mut run = Run::new();
    run.commit(vec![
        Update::Market(row(1000)),
        Update::Record(account(7, MarginMode::Cross, 1_000)),
    ]);
    let lines = run.commit(vec![Update::Market(row(800))]);
    assert!(kinds(&lines).contains(&"7:None:below_zero=true".to_owned()));
    let no_mark = MarketRow {
        mark: None,
        ..row(800)
    };
    let lines = run.commit(vec![Update::Market(no_mark)]);
    assert!(
        !kinds(&lines).iter().any(|k| k.contains("below_zero")),
        "{lines:?}"
    );
    let lines = run.commit(vec![Update::Market(row(800))]);
    assert!(
        !kinds(&lines).iter().any(|k| k.contains("below_zero")),
        "{lines:?}"
    );
    let lines = run.commit(vec![Update::Market(row(1000))]);
    assert!(
        kinds(&lines).contains(&"7:None:below_zero=false".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn nothing_changes_gives_nothing() {
    let mut run = Run::new();
    run.commit(vec![
        Update::Market(row(1000)),
        Update::Record(account(7, MarginMode::Cross, 1_000)),
    ]);
    run.commit(vec![Update::Market(row(800))]);
    // The same row again, and a record that says what the shard already holds.
    let lines = run.commit(vec![
        Update::Market(row(800)),
        Update::Record(account(7, MarginMode::Cross, 1_000)),
    ]);
    assert!(lines.is_empty(), "{lines:?}");
    assert!(run.commit(vec![]).is_empty());
}

#[test]
fn an_isolated_position_is_its_own_unit_below_zero() {
    let mut run = Run::new();
    run.commit(vec![
        Update::Market(row(1000)),
        Update::Record(account(9, MarginMode::Isolated, 600)),
    ]);
    // 600 of its own against a loss of 600: at zero, which is not below.
    let at_zero = run.commit(vec![Update::Market(row(940))]);
    assert!(
        !kinds(&at_zero).iter().any(|k| k.contains("below_zero")),
        "{at_zero:?}"
    );
    let lines = run.commit(vec![Update::Market(row(930))]);
    assert!(
        kinds(&lines).contains(&"9:Some(1):below_zero=true".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn a_record_that_makes_an_account_negative_is_reported_without_any_mark_move() {
    let mut run = Run::new();
    run.commit(vec![Update::Market(row(800))]);
    let lines = run.commit(vec![Update::Record(account(7, MarginMode::Cross, 1_000))]);
    assert!(
        kinds(&lines).contains(&"7:None:below_zero=true".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn a_line_is_one_json_object_with_the_lag() {
    let mut run = Run::new();
    run.commit(vec![
        Update::Market(row(1000)),
        Update::Record(account(7, MarginMode::Cross, 1_000)),
    ]);
    let lines = run.commit(vec![Update::Market(row(800))]);
    let json: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| serde_json::from_str(&line.json(1_234)).unwrap())
        .collect();
    assert_eq!(json[0]["at"], serde_json::json!({"block": 2, "tx": 0}));
    assert_eq!(json[0]["user"], 7);
    assert_eq!(
        json[0]["address"],
        "0x0707070707070707070707070707070707070707"
    );
    assert_eq!(json[0]["market"], serde_json::Value::Null);
    assert_eq!(json[0]["verdict"], format!("{:?}", Verdict::Closeout));
    assert_eq!(json[0]["balance"], "-1000000000000000000000");
    assert_eq!(json[0]["lag_us"], 1_234);
    assert_eq!(json[1]["below_zero"], true);
    assert_eq!(json[1]["lag_us"], 1_234);
    assert!(json[1].get("verdict").is_none());
}

// The program against a ring.

use risex_feed::{Pushed, Writer, frame::Frame};
use risex_views::Publisher;
use std::{
    path::Path,
    process::{Command, Output},
    time::Duration,
};

/// A publisher over the replay fixture feeding an in-process shard and a ring alongside, as the monitor does;
/// the marks of every market are pushed down and up every five blocks so that units cross the line. Returns the
/// lines the pure watcher gives for each commit of the in-process shard.
fn write_ring(path: &Path, blocks: usize) -> Vec<(At, Vec<Line>)> {
    let (mut state, all) = risex_testkit::replay_fixture(100);
    state.report_touched(true);
    state.take_touched();
    let ids: Vec<u16> = state.markets().map(|(id, _)| id).collect();
    let mut writer = Writer::create(path, 256 << 20).unwrap();
    let mut publisher = Publisher::new(1);
    let mut shard = Shard::with_wake(true);
    let mut watcher = Watcher::default();
    let mut commits: Vec<(At, Vec<Line>)> = Vec::new();
    let mut users: Vec<u32> = Vec::new();
    let mut at = At { block: 0, tx: 0 };
    let mut clock = 1_000_000_000u64;
    let mut emit = |update: Update, at: At, shard: &mut Shard, writer: &mut Writer| {
        let mut changes = Vec::new();
        if matches!(update, Update::Commit) {
            clock += 1_000;
            writer.push_commit(at, clock);
            shard.apply(update, &mut changes);
            let lines = watcher.commit(shard, &users, &changes, at);
            users.clear();
            commits.push((at, lines));
        } else {
            assert_eq!(writer.push_update(&update), Pushed::Written);
            if let Update::Record(record) = &update {
                users.push(record.user);
            }
            shard.apply(update, &mut changes);
        }
    };
    publisher.start(&state, &mut |_, update| {
        emit(update, at, &mut shard, &mut writer)
    });
    let (mut percent, mut pushed) = (100, 0usize);
    for (b, block) in all.iter().take(blocks).enumerate() {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            let report = state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            at = At {
                block: block.number,
                tx: tx.tx_index,
            };
            publisher.after_tx(&mut state, !report.is_clean(), at, &mut |_, update| {
                emit(update, at, &mut shard, &mut writer);
            });
        }
        publisher.sealed(block.number);
        if b % 5 == 4 && pushed < 5 {
            let target = [90, 70, 50, 30, 100][pushed];
            for &id in &ids {
                risex_testkit::scale_mark(&mut state, id, target, percent);
            }
            (percent, pushed) = (target, pushed + 1);
            at = At {
                block: block.number,
                tx: u32::MAX,
            };
            publisher.after_tx(&mut state, false, at, &mut |_, update| {
                emit(update, at, &mut shard, &mut writer);
            });
        }
    }
    commits
}

fn feed_watch(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_feed-watch"))
        .args(args)
        .output()
        .unwrap()
}

fn strip_lag(mut line: serde_json::Value) -> serde_json::Value {
    assert!(line["lag_us"].is_u64(), "{line}");
    line.as_object_mut().unwrap().remove("lag_us");
    line
}

#[test]
fn the_program_writes_the_lines_the_pure_watcher_gives_for_a_ring() {
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("updates.ring");
    let commits = write_ring(&ring, 25);
    let out = dir.path().join("lines.jsonl");
    let ran = feed_watch(&[
        "--feed",
        ring.to_str().unwrap(),
        "--poll-us",
        "100",
        "--until-idle-ms",
        "400",
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(
        ran.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let got: Vec<serde_json::Value> = std::fs::read_to_string(&out)
        .unwrap()
        .lines()
        .map(|line| strip_lag(serde_json::from_str(line).unwrap()))
        .collect();
    let want: Vec<serde_json::Value> = commits
        .iter()
        .flat_map(|(_, lines)| lines)
        .map(|line| strip_lag(serde_json::from_str(&line.json(0)).unwrap()))
        .collect();
    let verdicts = got
        .iter()
        .filter(|line| line.get("verdict").is_some())
        .count();
    let below = got
        .iter()
        .filter(|line| line.get("below_zero").is_some())
        .count();
    println!(
        "{} lines: {verdicts} verdict changes, {below} below-zero crossings",
        got.len()
    );
    assert!(
        verdicts > 0,
        "no unit changed verdict: the test proves little"
    );
    assert!(below > 0, "no balance crossed zero: the test proves little");
    assert_eq!(got, want);
}

#[test]
fn a_reader_that_cannot_go_on_exits_1_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("updates.ring");
    let path = ring.to_str().unwrap();
    // No such file.
    let ran = feed_watch(&["--feed", path, "--until-idle-ms", "10"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&ran.stderr).contains("feed-watch:"));
    // A lost frame.
    let mut writer = Writer::create(&ring, 1 << 20).unwrap();
    writer.push_commit(At { block: 1, tx: 0 }, 5);
    writer.push(&Frame::Lost);
    let ran = feed_watch(&["--feed", path, "--until-idle-ms", "10"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&ran.stderr).contains("lost"),
        "{:?}",
        ran
    );
    // Too late: the opening frames are overwritten.
    for n in 0..200_000u64 {
        writer.push_commit(At { block: n, tx: 0 }, n);
    }
    let ran = feed_watch(&["--feed", path, "--until-idle-ms", "10"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&ran.stderr).contains("too late"),
        "{:?}",
        ran
    );
    // Not a ring.
    std::fs::write(&ring, vec![0u8; 4096]).unwrap();
    let ran = feed_watch(&["--feed", path, "--until-idle-ms", "10"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&ran.stderr).contains("not a ring"),
        "{:?}",
        ran
    );
}

#[test]
fn a_reader_that_is_lapped_while_it_sleeps_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("updates.ring");
    let mut writer = Writer::create(&ring, 1 << 10).unwrap();
    // The reader attaches to an empty ring and sleeps two seconds between polls.
    let child = Command::new(env!("CARGO_BIN_EXE_feed-watch"))
        .args(["--feed", ring.to_str().unwrap(), "--poll-us", "2000000"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(700));
    // The smallest ring is a quarter of a megabyte of words: write several times that.
    for n in 0..400_000u64 {
        writer.push_commit(At { block: n, tx: 0 }, n);
    }
    let ran = child.wait_with_output().unwrap();
    assert_eq!(ran.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&ran.stderr).contains("lapped"),
        "{ran:?}"
    );
}

// The lag the program reports about itself at a clean end.

use risex_watch::watch::Lag;

#[test]
fn the_lag_summary_is_the_percentiles_of_what_was_recorded_to_within_a_bucket() {
    let mut lag = Lag::default();
    assert_eq!(lag.summary()["commits"], 0);
    assert_eq!(lag.summary()["lag_us_max"], 0);
    // 1 to 1,000 microseconds, one commit each.
    for us in 1..=1_000u64 {
        lag.record(us);
    }
    let summary = lag.summary();
    assert_eq!(summary["commits"], 1_000);
    assert_eq!(summary["lag_us_max"], 1_000, "the maximum is exact");
    // A percentile is the top of its bucket: never below the truth, and within an eighth above it.
    for (name, truth) in [
        ("lag_us_p50", 500u64),
        ("lag_us_p99", 990),
        ("lag_us_p999", 999),
    ] {
        let got = summary[name].as_u64().unwrap();
        assert!(
            got >= truth && got <= truth + truth / 8 + 1,
            "{name}: {got} for {truth}"
        );
    }
    // A huge lag lands in the last bucket and still counts.
    lag.record(u64::MAX);
    assert_eq!(lag.summary()["commits"], 1_001);
    assert_eq!(lag.summary()["lag_us_max"], u64::MAX);
}
