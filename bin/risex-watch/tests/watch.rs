//! The first consumer: what it reports at each commit, on records and rows built by hand, and the program
//! itself against a ring a publisher wrote.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{Address, I256, U256};
use rise_plugin::{At, Frame};
use risex_risk::{Change, Leg, RiskItem, RiskRecord, Shard, Verdict};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
};
use risex_testkit::child::Reaped;
use risex_views::{LegInput, MarketRow};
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
        trading_halted: false,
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
                margin_scale: 0,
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
            shard: Shard::new().keep_rechecked(),
            watcher: Watcher::default(),
            block: 0,
        }
    }

    /// Applies `frames` and a commit to the shard, and what the watcher says of it.
    fn commit(&mut self, frames: Vec<Frame<RiskItem>>) -> Vec<Line> {
        let mut changes: Vec<Change> = Vec::new();
        for frame in frames {
            self.shard.apply(frame, &mut changes);
        }
        self.shard.apply(Frame::Commit(AT), &mut changes);
        self.block += 1;
        let at = At {
            block: self.block,
            tx: 0,
        };
        self.watcher.commit(&self.shard, &changes, at)
    }
}

/// A market's row as a frame.
const fn market_frame(row: MarketRow) -> Frame<RiskItem> {
    Frame::Record(RiskItem::Market(row))
}

/// An account's record as a frame.
const fn record_frame(record: RiskRecord) -> Frame<RiskItem> {
    Frame::Record(RiskItem::Record(record))
}

/// Where a commit is: the shard does not read it.
const AT: At = At { block: 0, tx: 0 };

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

/// A shard in which user 7 (a long of 10 with 500 behind it, which a mark of 940 takes below zero) is below zero.
fn below_zero_shard(collateral: i128) -> Run {
    let mut run = Run::new();
    run.commit(vec![
        market_frame(row(1000)),
        record_frame(account(7, MarginMode::Cross, collateral)),
    ]);
    run.commit(vec![market_frame(row(940))]);
    run
}

/// A watcher that joined late starts from the joined state: the accounts already below zero are not crossings.
#[test]
fn a_seeded_watcher_does_not_report_what_is_already_below_zero_and_reports_what_changes_after() {
    let mut run = below_zero_shard(500);
    let mut fresh = Watcher::default();
    fresh.seed(&run.shard);
    // The account is touched again, still below zero: nothing new.
    let mut changes = Vec::new();
    run.shard.apply(
        record_frame(account(7, MarginMode::Cross, 500)),
        &mut changes,
    );
    run.shard.apply(Frame::Commit(AT), &mut changes);
    let at = At { block: 9, tx: 0 };
    assert!(
        fresh
            .commit(&run.shard, &changes, at)
            .iter()
            .all(|line| !matches!(line.kind, Kind::BelowZero { .. })),
        "already below zero at the join"
    );
    // An unseeded watcher, in the same place, calls it a crossing: what seeding is for.
    let mut unseeded = Watcher::default();
    let lines = unseeded.commit(&run.shard, &changes, at);
    assert!(
        lines
            .iter()
            .any(|line| matches!(line.kind, Kind::BelowZero { below: true, .. }))
    );
    // And a return above zero after the join is a line.
    let mut changes = Vec::new();
    run.shard.apply(market_frame(row(1000)), &mut changes);
    run.shard.apply(Frame::Commit(AT), &mut changes);
    let lines = fresh.commit(&run.shard, &changes, At { block: 10, tx: 0 });
    assert_eq!(
        kinds(&lines)
            .iter()
            .filter(|kind| kind.contains("below_zero"))
            .collect::<Vec<_>>(),
        ["7:None:below_zero=false"]
    );
}

/// A mirror that rejoined holds a state that may differ from what the watcher believed: what changed below zero
/// across the gap is reported, and what did not is not.
#[test]
fn a_reseeded_watcher_reports_only_what_changed_below_zero_across_the_gap() {
    let before = below_zero_shard(500);
    let mut watcher = Watcher::default();
    watcher.seed(&before.shard);
    // After the gap: user 7 is healthy again and user 8 is below zero.
    let mut after = below_zero_shard(9_999);
    let mut changes = Vec::new();
    after.shard.apply(
        record_frame(account(8, MarginMode::Cross, 500)),
        &mut changes,
    );
    after.shard.apply(Frame::Commit(AT), &mut changes);
    let lines = watcher.reseed(&after.shard, At { block: 50, tx: 0 });
    assert_eq!(
        kinds(&lines),
        ["7:None:below_zero=false", "8:None:below_zero=true"]
    );
    // Seeding again with the same state says nothing.
    assert!(
        watcher
            .reseed(&after.shard, At { block: 51, tx: 0 })
            .is_empty()
    );
}

#[test]
fn a_unit_that_turns_liquidatable_gives_one_line() {
    let mut run = Run::new();
    let opening = run.commit(vec![
        market_frame(row(1000)),
        record_frame(account(7, MarginMode::Cross, 1_000)),
    ]);
    assert!(opening.is_empty(), "healthy at the start: {opening:?}");
    let lines = run.commit(vec![market_frame(row(940))]);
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
        market_frame(row(1000)),
        record_frame(account(7, MarginMode::Cross, 1_000)),
    ]);
    run.commit(vec![market_frame(row(940))]);
    // No record in this commit: the account is found because it is unhealthy.
    let lines = run.commit(vec![market_frame(row(800))]);
    assert_eq!(kinds(&lines), ["7:None:Closeout", "7:None:below_zero=true"]);
    let Kind::BelowZero { balance, .. } = lines[1].kind else {
        panic!("a below-zero line");
    };
    assert_eq!(balance, Some(iwad(-1_000)));
    // Back to healthy: no record, and the account is not unhealthy now, but it was below zero.
    let lines = run.commit(vec![market_frame(row(1000))]);
    assert_eq!(kinds(&lines), ["7:None:Healthy", "7:None:below_zero=false"]);
}

/// A mark that disappears makes the balance unknown, not zero or above: the account is still below zero as far as
/// anything knows, and a mark that comes back is not a second crossing.
#[test]
fn an_unknown_balance_is_neither_a_return_nor_a_second_crossing() {
    let mut run = Run::new();
    run.commit(vec![
        market_frame(row(1000)),
        record_frame(account(7, MarginMode::Cross, 1_000)),
    ]);
    let lines = run.commit(vec![market_frame(row(800))]);
    assert!(kinds(&lines).contains(&"7:None:below_zero=true".to_owned()));
    let no_mark = MarketRow {
        mark: None,
        ..row(800)
    };
    let lines = run.commit(vec![market_frame(no_mark)]);
    assert!(
        !kinds(&lines).iter().any(|k| k.contains("below_zero")),
        "{lines:?}"
    );
    let lines = run.commit(vec![market_frame(row(800))]);
    assert!(
        !kinds(&lines).iter().any(|k| k.contains("below_zero")),
        "{lines:?}"
    );
    let lines = run.commit(vec![market_frame(row(1000))]);
    assert!(
        kinds(&lines).contains(&"7:None:below_zero=false".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn nothing_changes_gives_nothing() {
    let mut run = Run::new();
    run.commit(vec![
        market_frame(row(1000)),
        record_frame(account(7, MarginMode::Cross, 1_000)),
    ]);
    run.commit(vec![market_frame(row(800))]);
    // The same row again, and a record that says what the shard already holds.
    let lines = run.commit(vec![
        market_frame(row(800)),
        record_frame(account(7, MarginMode::Cross, 1_000)),
    ]);
    assert!(lines.is_empty(), "{lines:?}");
    assert!(run.commit(vec![]).is_empty());
}

#[test]
fn an_isolated_position_is_its_own_unit_below_zero() {
    let mut run = Run::new();
    run.commit(vec![
        market_frame(row(1000)),
        record_frame(account(9, MarginMode::Isolated, 600)),
    ]);
    // 600 of its own against a loss of 600: at zero, which is not below.
    let at_zero = run.commit(vec![market_frame(row(940))]);
    assert!(
        !kinds(&at_zero).iter().any(|k| k.contains("below_zero")),
        "{at_zero:?}"
    );
    let lines = run.commit(vec![market_frame(row(930))]);
    assert!(
        kinds(&lines).contains(&"9:Some(1):below_zero=true".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn a_record_that_makes_an_account_negative_is_reported_without_any_mark_move() {
    let mut run = Run::new();
    run.commit(vec![market_frame(row(800))]);
    let lines = run.commit(vec![record_frame(account(7, MarginMode::Cross, 1_000))]);
    assert!(
        kinds(&lines).contains(&"7:None:below_zero=true".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn a_line_is_one_json_object_with_the_lag() {
    let mut run = Run::new();
    run.commit(vec![
        market_frame(row(1000)),
        record_frame(account(7, MarginMode::Cross, 1_000)),
    ]);
    let lines = run.commit(vec![market_frame(row(800))]);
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

use rise_feed::{Pushed, Writer, frame::Frame as Framed};
use risex_risk::RING_ID;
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
    let mut writer = Writer::create(path, 256 << 20, RING_ID).unwrap();
    let (mut publisher, opening) = common::start(&state);
    let mut shard = Shard::with_wake(true).keep_rechecked();
    let mut watcher = Watcher::default();
    let mut commits: Vec<(At, Vec<Line>)> = Vec::new();
    let mut clock = 1_000_000_000u64;
    let mut emit = |frame: Frame<RiskItem>, shard: &mut Shard, writer: &mut Writer| {
        let mut changes = Vec::new();
        if let Frame::Commit(at) = frame {
            clock += 1_000;
            writer.push_commit(at, clock);
            shard.apply(frame, &mut changes);
            let lines = watcher.commit(shard, &changes, at);
            // What the commits left in the set is what a recount of the whole shard gives: reading only the
            // accounts the shard rechecked misses nothing. A recount reads every account, so it is every 20th.
            if commits.len().is_multiple_of(20) {
                assert!(
                    watcher.reseed(shard, at).is_empty(),
                    "the set drifted at {at:?}"
                );
            }
            commits.push((at, lines));
        } else {
            assert_eq!(common::push_frame(writer, &frame), Pushed::Written);
            shard.apply(frame, &mut changes);
        }
    };
    for frame in opening {
        emit(frame, &mut shard, &mut writer);
    }
    let (mut percent, mut pushed) = (100, 0usize);
    for (b, block) in all.iter().take(blocks).enumerate() {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            let report = state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            let at = At {
                block: block.number,
                tx: tx.tx_index,
            };
            for frame in common::after_tx(&mut publisher, &mut state, !report.is_clean(), at) {
                emit(frame, &mut shard, &mut writer);
            }
        }
        publisher.sealed(block.number);
        if b % 5 == 4 && pushed < 5 {
            let target = [90, 70, 50, 30, 100][pushed];
            for &id in &ids {
                risex_testkit::scale_mark(&mut state, id, target, percent);
            }
            (percent, pushed) = (target, pushed + 1);
            let at = At {
                block: block.number,
                tx: u32::MAX,
            };
            for frame in common::after_tx(&mut publisher, &mut state, false, at) {
                emit(frame, &mut shard, &mut writer);
            }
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
    let mut writer = Writer::create(&ring, 1 << 20, RING_ID).unwrap();
    writer.push_commit(At { block: 1, tx: 0 }, 5);
    writer.push(&Framed::<RiskItem>::Lost);
    let ran = feed_watch(&["--feed", path, "--until-idle-ms", "10"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&ran.stderr).contains("lost"),
        "{:?}",
        ran
    );
    // Too late: the opening frames are overwritten, and there is no full set to join from (changed from "too
    // late": a late reader now joins, and says there is nothing to join from after its wait).
    for n in 0..200_000u64 {
        writer.push_commit(At { block: n, tx: 0 }, n);
    }
    let ran = feed_watch(&[
        "--feed",
        path,
        "--until-idle-ms",
        "10",
        "--join-wait-ms",
        "100",
    ]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&ran.stderr).contains("nothing to join from"),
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
    let mut writer = Writer::create(&ring, 1 << 10, RING_ID).unwrap();
    // The reader attaches to an empty ring and sleeps two seconds between polls.
    let out = dir.path().join("lines.jsonl");
    // Killed if the test fails before it waits: the child holds the test's output.
    let child = Reaped::new(
        Command::new(env!("CARGO_BIN_EXE_feed-watch"))
            .args([
                "--feed",
                ring.to_str().unwrap(),
                "--poll-us",
                "2000000",
                "--no-rejoin",
                "--out",
                out.to_str().unwrap(),
            ])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    common::wait_until_open(&out);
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
