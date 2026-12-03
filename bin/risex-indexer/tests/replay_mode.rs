//! Replay mode: plugins over a past range of the recorded log, from the state history holds at the block before
//! it. The fixture's log is read in place, which is also the proof that a replay writes nothing into a log
//! directory.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::SystemTime,
};

use common::{monitor_options, units};
use rise_engine::replay::{run_from, run_range};
use rise_plugin::Dapp;
use risex_dapp::{Risex, history::LABELS};
use risex_indexer::monitor::MonitorOptions;
use risex_risk::{RiskReport, Unit};
use risex_state::state::State;
use risex_testkit::{FIRST, reference_units, replay_blocks, replay_state};

fn fixture() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ))
}

/// Every file under `dir` with its size and modification time: what a write into it would change.
fn tree(dir: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let mut found = BTreeMap::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                open.push(entry.path());
            } else {
                found.insert(entry.path(), (meta.len(), meta.modified().unwrap()));
            }
        }
    }
    found
}

#[test]
fn replaying_risk_over_the_fixture_ends_with_the_full_pass_units() {
    let before = tree(fixture());
    let out = tempfile::tempdir().unwrap();
    let last = FIRST + 99;
    let plugins = monitor_options().plugins().unwrap();
    let mut host = run_range::<Risex>(fixture(), LABELS, FIRST, last, plugins, out.path()).unwrap();
    let got = units(&mut host);
    let state = risex_dapp::history::open(fixture())
        .unwrap()
        .state_at(last, None)
        .unwrap()
        .state;
    // The fixture has no unhealthy account at its end, so the units agree trivially: that the plugin was
    // handed every block is what the report's counts show.
    assert_eq!(got, reference_units(&state, true));
    let report = host.finish_into(out.path()).unwrap();
    assert!(report.healthy());
    let risk = common::risk(&report);
    assert!(risk.records > 0 && risk.rechecks > 0, "{risk:?}");
    assert_eq!(
        tree(fixture()),
        before,
        "a replay wrote into the log directory"
    );
}

/// The command, as a process: the report on stdout, nothing written into the log directory.
#[test]
fn the_replay_command_runs_a_plugin_over_the_range_and_leaves_the_log_alone() {
    let before = tree(fixture());
    let out = tempfile::tempdir().unwrap();
    let ran = std::process::Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
        .args(["replay", "--log"])
        .arg(fixture())
        .args([
            "--from",
            &FIRST.to_string(),
            "--to",
            &(FIRST + 99).to_string(),
        ])
        .args(["--plugin", "risk", "--out"])
        .arg(out.path())
        .output()
        .unwrap();
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
    assert!(report["records"].as_u64().unwrap() > 0, "{report}");
    // Risk's file is made at the start, whether or not a change comes.
    assert!(out.path().join("verdicts.jsonl").exists());
    assert_eq!(
        tree(fixture()),
        before,
        "a replay wrote into the log directory"
    );
}

/// The log holds the blocks, but its first anchor is after them: no state to start from.
#[test]
fn a_range_before_the_first_anchor_is_refused() {
    let log = tempfile::tempdir().unwrap();
    let segments = log.path().join("segments");
    std::fs::create_dir(&segments).unwrap();
    for entry in std::fs::read_dir(fixture().join("segments")).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), segments.join(entry.file_name())).unwrap();
    }
    // Only the name of an anchor says where it is: the refusal comes before any is read.
    let anchors = log.path().join("anchors");
    std::fs::create_dir(&anchors).unwrap();
    std::fs::write(anchors.join(format!("{}.snap", FIRST + 40)), b"").unwrap();
    let out = tempfile::tempdir().unwrap().path().join("out");
    let plugins = monitor_options().plugins().unwrap();
    let error = run_range::<Risex>(log.path(), LABELS, FIRST + 5, FIRST + 9, plugins, &out)
        .err()
        .expect("a range before the anchor is refused")
        .to_string();
    assert!(error.contains("not wholly covered"), "{error}");
    // It names what is covered: the log's blocks, and where state begins.
    assert!(
        error.contains(&format!("{}-{}", FIRST, FIRST + 99)),
        "{error}"
    );
    assert!(error.contains(&(FIRST + 40).to_string()), "{error}");
    assert!(!out.exists(), "a refused range wrote under --out");
}

/// A `to` past the log's end is never answered short, and neither is a `from` before its start.
#[test]
fn a_range_beyond_the_log_is_refused_whichever_end() {
    for (from, to) in [(FIRST + 90, FIRST + 100), (FIRST - 4, FIRST + 3)] {
        let out = tempfile::tempdir().unwrap().path().join("out");
        let plugins = monitor_options().plugins().unwrap();
        let error = run_range::<Risex>(fixture(), LABELS, from, to, plugins, &out)
            .err()
            .expect("a range the log does not hold is refused")
            .to_string();
        assert!(error.contains("not wholly covered"), "{error}");
        assert!(
            error.contains(&format!("{}-{}", FIRST, FIRST + 99)),
            "{error}"
        );
        assert!(!out.exists(), "a refused range wrote under --out");
    }
}

/// A copy of the fixture's log directory, with `stops` as its `coverage.json`.
fn log_with_stops(stops: &str) -> tempfile::TempDir {
    let log = tempfile::tempdir().unwrap();
    for sub in ["segments", "anchors"] {
        std::fs::create_dir(log.path().join(sub)).unwrap();
        for entry in std::fs::read_dir(fixture().join(sub)).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), log.path().join(sub).join(entry.file_name())).unwrap();
        }
    }
    std::fs::write(log.path().join("coverage.json"), stops).unwrap();
    log
}

/// A range whose anchor another reducer wrote has no state for this build: a window in it is refused with the anchor's
/// reducer error, and the refusal does not list that range as one the state is held for.
#[test]
fn a_window_in_a_range_set_aside_is_refused_without_listing_it_as_held() {
    let log = log_with_stops(r#"{"stops":[]}"#);
    let anchor = log.path().join(format!("anchors/{}.snap", FIRST - 1));
    let old = "0.0.1+contracts-v0.1.30+state-3";
    let hash = alloy::primitives::B256::ZERO;
    rise_store::write(&anchor, old, 4153, FIRST - 1, hash, 1_000, &0u64).unwrap();
    let out = tempfile::tempdir().unwrap().path().join("out");
    let plugins = monitor_options().plugins().unwrap();
    let error = run_range::<Risex>(log.path(), LABELS, FIRST + 5, FIRST + 9, plugins, &out)
        .err()
        .expect("a window in a set-aside range is refused")
        .to_string();
    assert!(error.contains("not wholly covered"), "{error}");
    assert!(error.contains(old), "{error}");
    assert!(error.ends_with("state is held for blocks none)"), "{error}");
    assert!(!out.exists(), "a refused range wrote under --out");
}

/// A stop is a block the state could not be carried through: a range with one in `from - 1..=to` is refused,
/// naming it, before any block runs; one that ends before it is replayed.
#[test]
fn a_range_across_a_recorded_stop_is_refused_and_one_before_it_is_not() {
    let stop = FIRST + 50;
    let log = log_with_stops(&format!(
        r#"{{"stops":[{{"block":{stop},"cause":"a grid the book did not confirm"}}]}}"#
    ));
    // Across it, and ending on it, and starting right after it (the state before the range is the stop's).
    for (from, to) in [
        (FIRST + 10, FIRST + 60),
        (FIRST + 10, stop),
        (stop + 1, FIRST + 60),
    ] {
        let out = tempfile::tempdir().unwrap().path().join("out");
        let plugins = monitor_options().plugins().unwrap();
        let error = run_range::<Risex>(log.path(), LABELS, from, to, plugins, &out)
            .err()
            .expect("a range with a stop in it is refused")
            .to_string();
        assert!(error.contains("not wholly covered"), "{error}");
        assert!(
            error.contains(&format!(
                "a stop is recorded at block {stop}: a grid the book did not confirm"
            )),
            "{error}"
        );
        assert!(!out.exists(), "a refused range wrote under --out");
    }
    let out = tempfile::tempdir().unwrap();
    let plugins = monitor_options().plugins().unwrap();
    let host = run_range::<Risex>(
        log.path(),
        LABELS,
        FIRST + 10,
        FIRST + 12,
        plugins,
        out.path(),
    );
    host.unwrap().finish_into(out.path()).unwrap();
}

/// The host is told each block is sealed, as the live loop does after its time move: so a plugin holds nothing
/// for a rollback's republish at the end, and a rollback there publishes nothing again. Without the seals risk's
/// publisher holds every user it published over the range and publishes them all again.
#[test]
fn a_replay_tells_the_host_each_block_is_sealed_so_a_rollback_at_its_end_publishes_nothing() {
    let last = FIRST + 99;
    let records = |roll_back: bool| {
        let out = tempfile::tempdir().unwrap();
        let plugins = monitor_options().plugins().unwrap();
        let mut host =
            run_range::<Risex>(fixture(), LABELS, FIRST, last, plugins, out.path()).unwrap();
        if roll_back {
            let state = risex_dapp::history::open(fixture())
                .unwrap()
                .state_at(last, None)
                .unwrap()
                .state;
            let d = <Risex as rise_plugin::Dapp>::new(state);
            host.rolled_back(&d, rise_plugin::At { block: last, tx: 0 });
        }
        common::risk(&host.finish_into(out.path()).unwrap()).records
    };
    let (replayed, rolled_back) = (records(false), records(true));
    assert!(replayed > 0);
    assert_eq!(
        rolled_back,
        replayed,
        "a rollback published {} records again",
        rolled_back - replayed
    );
}

/// The fixture's start state with every account that holds a position stripped of its collateral: after the
/// fixture's blocks many of them are unhealthy, which the fixture as recorded never has.
fn stripped_start() -> State {
    let mut state = replay_state();
    let holders: std::collections::BTreeSet<u32> =
        state.positions().map(|((_, user), _)| user).collect();
    let balances: Vec<_> = state
        .balances()
        .filter(|((_, user), _)| holders.contains(user))
        .map(|((token, user), _)| (token, user))
        .collect();
    for (token, user) in balances {
        state.set_balance(token, user, alloy::primitives::I256::ZERO);
    }
    state
}

/// The units of the replay's workers at `B` are the ones the full pass finds from the same start and blocks, and
/// there are some: a replay that stopped early or skipped a block gives other units.
#[test]
fn replaying_a_start_with_unhealthy_accounts_ends_with_the_units_of_the_full_pass() {
    let out = tempfile::tempdir().unwrap();
    let blocks = replay_blocks(100);
    let mut reference = Risex::new(stripped_start());
    for block in &blocks {
        rise_history::apply_block(&mut reference, block, None);
    }
    let want = reference_units(reference.state(), true);
    assert!(want.len() > 10, "{} unhealthy units at the end", want.len());
    let plugins = monitor_options().plugins().unwrap();
    let mut host = run_from::<Risex>(
        stripped_start(),
        FIRST - 1,
        blocks.into_iter().map(Ok),
        plugins,
        out.path(),
    )
    .unwrap();
    assert_eq!(units(&mut host), want);
    host.finish_into(out.path()).unwrap();
}

/// A replay only reads the log directory: an `--out` in it, existing or not, is refused before anything is read.
#[test]
fn an_out_inside_the_log_directory_is_refused() {
    let log = log_with_stops(r#"{"stops":[]}"#);
    let before = tree(log.path());
    for out in [
        log.path().to_path_buf(),
        log.path().join("segments"),
        log.path().join("replay").join("out"),
        log.path().join("segments").join("..").join("replay"),
    ] {
        let plugins = monitor_options().plugins().unwrap();
        let error = run_range::<Risex>(log.path(), LABELS, FIRST, FIRST + 3, plugins, &out)
            .err()
            .expect("an out inside the log is refused")
            .to_string();
        assert!(error.contains("is inside the log directory"), "{error}");
    }
    assert_eq!(tree(log.path()), before);
    assert!(!log.path().join("replay").exists());
    // Next to the log, not in it: allowed.
    let plugins = monitor_options().plugins().unwrap();
    let out = tempfile::tempdir().unwrap();
    run_range::<Risex>(log.path(), LABELS, FIRST, FIRST + 3, plugins, out.path()).unwrap();
}

/// A consumer that is slow does not make a replay drop rows: with a queue of one message and the consumer held,
/// the replay stalls on it, and once it is let go every change the workers found is a row the consumer took.
#[test]
fn a_replay_with_a_full_consumer_queue_waits_and_loses_no_row() {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    const BLOCKS: usize = 30;
    let hold = Arc::new(Mutex::new(()));
    let held = hold.lock().unwrap();
    let options = risex_indexer::monitor::MonitorOptions {
        queue: 1,
        // Small, so that the held consumer stops the shard and then the loop at once, not after thirty blocks.
        shard_queue: 1,
        hold: Some(Arc::clone(&hold)),
        ..monitor_options()
    };
    // How many blocks the replay has taken from its source.
    let taken = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&taken);
    let replay = std::thread::spawn(move || {
        let out = tempfile::tempdir().unwrap();
        let blocks = replay_blocks(BLOCKS).into_iter().map(move |block| {
            counted.fetch_add(1, Ordering::Relaxed);
            Ok(block)
        });
        let plugins = options.plugins().unwrap();
        let host = run_from::<Risex>(stripped_start(), FIRST - 1, blocks, plugins, out.path());
        host.unwrap().finish_into(out.path()).unwrap()
    });
    // Until it has stood still for half a second: blocked on the consumer, or past its last block. A replay that
    // took no block, or took blocks for ever, or failed before its first (the thread has ended), is not that.
    let (mut last, mut still) = (0, 0);
    let began = std::time::Instant::now();
    while still < 5 && !replay.is_finished() {
        assert!(
            began.elapsed() < std::time::Duration::from_secs(60),
            "the replay never stood still: it took {last} blocks"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
        let now = taken.load(Ordering::Relaxed);
        still = if now == last && now > 0 { still + 1 } else { 0 };
        last = now;
    }
    // Read again: the loop may have ended because the thread did, after the last sample.
    let last = taken.load(Ordering::Relaxed);
    assert!(
        last < BLOCKS,
        "the replay took all {last} blocks past a consumer that was held"
    );
    drop(held);
    let report = replay.join().unwrap();
    let changes = common::risk(&report).changes;
    assert!(changes > 10, "{changes} changes");
    assert_eq!(report.queue_overflows, 0);
    assert_eq!(report.consumed.rows, changes);
    assert!(report.healthy());
}

/// What a plugin writes in its live run it writes in a replay, under `--out`: risk's changes are the lines of
/// `verdicts.jsonl`, one for each change the workers found, over a log whose anchor holds accounts that go bad.
#[test]
fn the_replay_command_writes_risks_changes_to_verdicts_jsonl() {
    let log = log_with_stops(r#"{"stops":[]}"#);
    let anchor = log
        .path()
        .join("anchors")
        .join(format!("{}.snap", FIRST - 1));
    let (header, _) =
        rise_store::read_compatible::<State>(&anchor, &risex_state::reducer_version()).unwrap();
    rise_store::write(
        &anchor,
        &header.reducer,
        header.chain_id,
        header.block,
        header.block_hash,
        header.timestamp,
        &stripped_start(),
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let ran = std::process::Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
        .args(["replay", "--log"])
        .arg(log.path())
        .args([
            "--from",
            &FIRST.to_string(),
            "--to",
            &(FIRST + 29).to_string(),
        ])
        .args(["--plugin", "risk", "--out"])
        .arg(out.path())
        .output()
        .unwrap();
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
    let changes = report["changes"].as_u64().unwrap();
    assert!(changes > 10, "{report}");
    let lines = std::fs::read_to_string(out.path().join("verdicts.jsonl")).unwrap();
    let rows = lines
        .lines()
        .filter(|line| line.contains("\"verdict\"") && !line.contains("\"full\":true"))
        .count() as u64;
    assert_eq!(rows, changes);
}

/// `funding` is a plugin of the replay like risk: over a log whose anchor holds a market whose hourly interval
/// ended at the hour before its time, the intent to settle that market is the one line of `intents.jsonl` with its
/// key, raised at the first block's time, and the report names both plugins.
#[test]
fn the_replay_command_runs_funding_beside_risk_and_writes_its_intent() {
    let log = log_with_stops(r#"{"stops":[]}"#);
    let anchor = log
        .path()
        .join("anchors")
        .join(format!("{}.snap", FIRST - 1));
    let (header, mut state) =
        rise_store::read_compatible::<State>(&anchor, &risex_state::reducer_version()).unwrap();
    let market = state.markets().map(|(id, _)| id).min().unwrap();
    // The interval ends at the contract's hourly boundary at or before the anchor's time, so it is due at the first
    // block's time; the cursor is half an hour short of it, off the grid as a relisted market's is.
    let mut changed = state.market(market).unwrap().clone();
    let ended = u32::try_from(header.timestamp).unwrap() / 3_600 * 3_600;
    changed.funding.last_updated_at = ended - 1_800;
    state.set_market(market, changed);
    let funding = state.contracts().funding;
    rise_store::write(
        &anchor,
        &header.reducer,
        header.chain_id,
        header.block,
        header.block_hash,
        header.timestamp,
        &state,
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let ran = std::process::Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
        .args(["replay", "--log"])
        .arg(log.path())
        .args([
            "--from",
            &FIRST.to_string(),
            "--to",
            &(FIRST + 9).to_string(),
        ])
        .args(["--plugin", "risk", "--plugin", "funding", "--out"])
        .arg(out.path())
        .output()
        .unwrap();
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
    let names: Vec<_> = report["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|plugin| plugin["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["risk", "funding"]);
    let intents = std::fs::read_to_string(out.path().join("intents.jsonl")).unwrap();
    let ours: Vec<serde_json::Value> = intents
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| {
            line["key"] == risex_funding::interval_key(market, u64::from(ended)).to_string()
        })
        .collect();
    assert_eq!(ours.len(), 1, "{intents}");
    assert_eq!(ours[0]["to"], funding.to_string());
    assert_eq!(ours[0]["at"]["block"], FIRST);
}

/// What the replay of the fixture's blocks over `stripped_start` leaves in a process that follows `partition`,
/// with `shards` workers: its unhealthy units and what risk counted.
fn replayed_in(partition: &str, shards: usize) -> (Vec<Unit>, RiskReport) {
    let out = tempfile::tempdir().unwrap();
    let mut plugins = MonitorOptions {
        shards,
        ..monitor_options()
    }
    .plugins()
    .unwrap();
    plugins.options.partition = partition.parse().unwrap();
    let blocks = replay_blocks(100).into_iter().map(Ok);
    let mut host =
        run_from::<Risex>(stripped_start(), FIRST - 1, blocks, plugins, out.path()).unwrap();
    let held = units(&mut host);
    let report = host.finish_into(out.path()).unwrap();
    assert!(report.healthy());
    (held, common::risk(&report))
}

/// Replicas whose count changed between restarts: the processes of `0/N` to `N-1/N` hold, together, the units
/// that `0/1` holds, each account in exactly one of them. Over `stripped_start`, whose end has many units.
#[test]
fn two_partitions_together_equal_one() {
    let (whole, whole_risk) = replayed_in("0/1", 1);
    assert!(
        whole.len() > 10,
        "{} unhealthy units at the end",
        whole.len()
    );
    for (n, shards) in [(2, 2), (3, 1)] {
        let (mut together, mut records) = (Vec::new(), 0);
        for k in 0..n {
            let (held, risk) = replayed_in(&format!("{k}/{n}"), shards);
            // A market's row is for every partition, and an account's record for one: the plugin extracts
            // only the accounts its partition owns.
            assert_eq!(risk.market_rows, whole_risk.market_rows, "{k}/{n}");
            assert!(risk.records < whole_risk.records, "{k}/{n}: {risk:?}");
            records += risk.records;
            assert!(!held.is_empty(), "partition {k}/{n} holds no unit");
            assert!(
                held.iter().all(|&(user, ..)| u64::from(user) % n == k),
                "partition {k}/{n} holds an account of another: {held:?}"
            );
            together.extend(held);
        }
        together.sort_unstable_by_key(|&(user, market, _)| (user, market));
        assert_eq!(together, whole, "{n} partitions");
        assert_eq!(records, whole_risk.records, "{n} partitions");
    }
}
