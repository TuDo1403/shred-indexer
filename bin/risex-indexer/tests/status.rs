//! The status a run leaves for its readers: the tick, and the status line that must not change.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    future::pending,
    ops::ControlFlow,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use alloy::primitives::B256;
use common::{
    ALICE, SNAPSHOT_HASH, START, TOKEN, VecSource, blocks, capture, global_rule, glue, options,
    own_snapshot, paths, start_from, state, with_snapshot_block,
};
use rise_engine::{
    drive::{Step, drive, drive_steps},
    glue::{Gauge, Glue},
    metrics::render,
    phase::{Exit, Phase, PhaseCell},
    run::{RunPaths, run_with_status},
    status::Status,
};
use rise_source::shred::StreamStats;
use risex_indexer::glue::{
    NEGATIVE_EQUITY, NodeReads, RULES_BROKEN, RULES_UNKNOWN, UNKNOWN, marks,
};
use risex_rules::{Kind, Rule, Verdict};
use risex_state::{CONTRACTS_TAG, spot::Spot};
use tokio::sync::mpsc;

struct NoBook;

impl NodeReads for NoBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        pending().await
    }
}

const POLL: Duration = Duration::from_millis(10);

/// The text of the "following" lines of `log`, without the timestamp each starts with.
fn status_lines(log: &str) -> Vec<String> {
    log.lines()
        .filter(|line| line.contains("following"))
        .map(|line| line.split_once(' ').unwrap().1.to_owned())
        .collect()
}

/// A loop with no shreds and no blocks, stopped after 130 s of paused time.
async fn quiet_run(ticks: bool) -> (Vec<String>, u32) {
    let (captured, _guard) = capture();
    let (_keep, shreds) = mpsc::channel(1);
    let source = VecSource {
        blocks: Vec::new(),
        latency: Duration::ZERO,
    };
    let handle = tokio::runtime::Handle::current();
    let stop = tokio::time::sleep(Duration::from_secs(130));
    let mut ticked = 0;
    if ticks {
        let steps = async |step: Step<'_>| {
            if matches!(step, Step::Tick(_)) {
                ticked += 1;
            }
            ControlFlow::Continue(())
        };
        drive_steps(
            100,
            shreds,
            source,
            POLL,
            &handle,
            stop,
            pending(),
            String::new,
            true,
            &PhaseCell::default(),
            steps,
        )
        .await
        .unwrap();
    } else {
        let on_item = async |_: &_, _: Option<_>, _: bool| ControlFlow::Continue(());
        drive(
            100,
            shreds,
            source,
            POLL,
            &handle,
            stop,
            pending(),
            String::new,
            on_item,
        )
        .await
        .unwrap();
    }
    (status_lines(&captured.log()), ticked)
}

/// With ticks the loop hands its caller a copy every five seconds and says its line every sixtieth, the
/// line the loop without ticks says: the same fields in the same order.
#[test]
fn the_status_line_is_the_same_with_ticks_and_comes_every_minute() {
    common::paused_test(|| async {
        let (without, none) = quiet_run(false).await;
        let (with, ticked) = quiet_run(true).await;
        assert_eq!(none, 0);
        assert_eq!(ticked, 25, "a tick every 5 s until the stop at 130 s");
        assert_eq!(without.len(), 2, "{without:?}");
        assert_eq!(with, without);
    });
}

/// One run from a snapshot over two blocks that come from their receipts, stopped after 12 s of paused
/// time; with `status`, the run's figures are left there.
async fn two_blocks(status: Option<Arc<Status>>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = own_snapshot(dir.path());
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        START - 1,
        SNAPSHOT_HASH,
        999,
        &state(),
    )
    .unwrap();
    let start = start_from(Some(&snapshot), None);
    let source = VecSource {
        blocks: with_snapshot_block(blocks(2)),
        latency: Duration::ZERO,
    };
    let (_keep, shreds) = mpsc::channel(1);
    let report = run_with_status(
        &paths(dir.path()),
        &options(),
        start,
        shreds,
        source,
        Arc::new(glue(NoBook)),
        tokio::time::sleep(Duration::from_secs(12)),
        pending(),
        None,
        status,
    )
    .await
    .unwrap();
    // Timings differ from one run to the next; every count is the report.
    let mut report = serde_json::to_value(&report).unwrap();
    report.as_object_mut().unwrap().remove("latency");
    report.to_string()
}

/// A run that is given a status leaves its figures there, and its report is the report of one that is not.
#[test]
fn a_run_leaves_its_figures_in_the_status_and_its_report_is_unchanged() {
    common::paused_test(|| async {
        let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
        let with = two_blocks(Some(Arc::clone(&status))).await;
        let without = two_blocks(None).await;
        assert_eq!(with, without);
        let read = status.read();
        let ticked = read.ticked.expect("two ticks passed in 12 s");
        assert_eq!(ticked.drive.blocks, 2);
        assert_eq!(ticked.drive.orderer.seals_from_receipts, 2);
        assert_eq!(read.cleared, START + 1);
        assert_eq!((read.stopped, read.condemned), (None, None));
    });
}

/// The loop moves the run's phase at the stop, and ends once what pending held has sealed.
#[test]
fn the_loop_moves_the_run_to_draining_at_the_stop() {
    common::paused_test(|| async {
        let (_keep, shreds) = mpsc::channel(1);
        let source = VecSource {
            blocks: Vec::new(),
            latency: Duration::ZERO,
        };
        let handle = tokio::runtime::Handle::current();
        let phase = PhaseCell::default();
        let steps = async |_: Step<'_>| ControlFlow::Continue(());
        drive_steps(
            100,
            shreds,
            source,
            POLL,
            &handle,
            tokio::time::sleep(Duration::from_secs(5)),
            pending(),
            String::new,
            false,
            &phase,
            steps,
        )
        .await
        .unwrap();
        assert_eq!(phase.get(), Phase::Draining);
    });
}

/// The status says where the run is: a run over receipts only never leaves its catch-up, and ends in the phase its
/// exit code says.
#[test]
fn a_run_ends_in_the_phase_its_exit_says() {
    common::paused_test(|| async {
        let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
        assert_eq!(status.read().phase, Phase::Starting);
        two_blocks(Some(Arc::clone(&status))).await;
        assert_eq!(status.read().phase, Phase::Ended(Exit::Unproven));
        assert_eq!(Exit::Unproven.code(), 1);
    });
}

/// A state with a market that has no mark counts it, one that has not been seeded at all included.
#[test]
fn a_market_without_a_mark_is_counted() {
    let mut state = state();
    assert_eq!(marks(&state), (0, 0));
    state.set_market(
        2,
        risex_state::state::Market {
            step_size: 1,
            step_price: 1,
            max_leverage: 10,
            maintenance_margin_factor: alloy::primitives::U256::ZERO,
            quote_token: TOKEN,
            open_interest: 0,
            funding: Default::default(),
        },
    );
    assert_eq!(marks(&state), (1, 1), "no feed has ever priced it");
}

/// The value of the gauge `name` in `audit`.
fn gauge(audit: &[Gauge], name: &str) -> u64 {
    audit.iter().find(|gauge| gauge.0 == name).unwrap().2
}

/// An account below zero is counted and one at zero is not; it is no alarm, and the count touches nothing in the
/// state. A broken alarm rule is the other gauge, and the log names it.
#[test]
fn the_audit_counts_an_account_below_zero_and_a_broken_protocol_rule() {
    const BROKEN: &[Rule] = &[
        global_rule("test.protocol", Kind::Protocol, |_, _| {
            Verdict::Broken("drained".to_owned())
        }),
        // Not the audit's: the sealed side asks it.
        global_rule("test.mirror", Kind::Mirror, |_, _| {
            Verdict::Broken("kept 1, computed 2".to_owned())
        }),
        global_rule("test.unknown", Kind::Protocol, |_, _| Verdict::Unknown),
    ];
    let mut state = state();
    state.register(ALICE, 9);
    state.set_token_decimals(TOKEN, 6);
    let audit = glue(NoBook).audit(&state);
    assert_eq!(gauge(&audit, NEGATIVE_EQUITY.0), 0);
    state.set_balance(
        TOKEN,
        9,
        alloy::primitives::I256::try_from(-3_000_000).unwrap(),
    );
    let before = state.clone();
    let (captured, _guard) = capture();
    let audit = glue(NoBook).audit(&state);
    assert_eq!(gauge(&audit, NEGATIVE_EQUITY.0), 1);
    assert_eq!(gauge(&audit, UNKNOWN.0), 0);
    assert_eq!(gauge(&audit, RULES_BROKEN.0), 0, "not an alarm");
    assert!(state == before);
    let log = captured.log();
    let line = "count=1 owners=[Account(9)] detail=\"cross balance -3000000\"";
    assert!(log.contains(line), "{log}");

    let audit = glue(NoBook).with_rules(BROKEN).audit(&state);
    assert_eq!(gauge(&audit, RULES_BROKEN.0), 1);
    assert_eq!(gauge(&audit, RULES_UNKNOWN.0), 1);
    let log = captured.log();
    let line = "a protocol rule is broken rule=\"test.protocol\" count=1 owners=[Global] detail=\"drained\"";
    assert!(log.contains(line), "{log}");
    assert!(!log.contains("test.mirror"), "{log}");
}

/// The cause of a broken mirror rule goes to `coverage.json`, `/healthz` and the log, and the rule's text can hold
/// every resting order of a user: it is cut, between two characters.
#[test]
fn the_cause_of_a_broken_mirror_rule_is_cut() {
    const LONG: &[Rule] = &[global_rule("test.mirror", Kind::Mirror, |_, _| {
        Verdict::Broken("é".repeat(10_000))
    })];
    let cause = glue(NoBook).with_rules(LONG).drift(&state()).unwrap();
    assert!(
        cause.starts_with("mirror rule test.mirror is broken for Global: éé"),
        "{cause}"
    );
    assert!(cause.ends_with("é..."), "{cause}");
    assert_eq!(cause.chars().count(), 303);
}

/// The two account gauges are what the pass before the table counted, on real accounts: over
/// `risex_views::sweep`, no balances is unknown, and a negative Cross or Isolated balance is negative. The fixture
/// alone has neither, so it is also asked with an account in debt, and with a market whose book is gone and an account
/// in spot alone, which the sweep does not list.
#[test]
fn the_audit_counts_what_the_old_pass_counted_on_the_replay_fixture() {
    let whole = risex_testkit::replay_state();
    let mut indebted = whole.clone();
    let ((token, user), _) = whole.balances().next().unwrap();
    let debt = alloy::primitives::I256::try_from(i128::MIN).unwrap();
    indebted.set_balance(token, user, debt);
    let mut bookless = whole.clone();
    let ((market, _), _) = whole.positions().next().unwrap();
    bookless.take_book(market).unwrap();
    let mut spot = Spot::default();
    spot.set_balance(token, u32::MAX, debt.wrapping_neg());
    bookless.set_spot(Some(spot));

    let counts = [whole, indebted, bookless].map(|state| {
        let (mut negative, mut unknown) = (0, 0);
        for view in risex_views::sweep(&state) {
            let Some(balances) = view.balances else {
                unknown += 1;
                continue;
            };
            let mut isolated = view.markets.iter().filter_map(|leg| leg.isolated);
            negative += u64::from(
                balances.cross_balance.is_negative()
                    || isolated.any(|own| own.balance.is_negative()),
            );
        }
        let audit = glue(NoBook).audit(&state);
        assert_eq!(gauge(&audit, NEGATIVE_EQUITY.0), negative);
        assert_eq!(gauge(&audit, UNKNOWN.0), unknown);
        (negative, unknown)
    });
    assert_eq!((counts[0], counts[1]), ((0, 0), (1, 0)));
    assert!(counts[2].1 > 0, "{counts:?}");
}

/// The mirror rules are asked once for each snapshot written, and not at the blocks that pass while the write
/// before still runs: no snapshot is of a state they did not see, and a slow write does not repeat the pass.
#[test]
fn the_mirror_rules_are_asked_once_for_each_snapshot() {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    const RULES: &[Rule] = &[
        global_rule("test.mirror", Kind::Mirror, |_, _| {
            ASKED.fetch_add(1, Ordering::Relaxed);
            Verdict::Holds
        }),
        // The audit is part of the write: the first is still running when the last block is applied.
        global_rule("test.slow", Kind::Protocol, |_, _| {
            std::thread::sleep(Duration::from_millis(400));
            Verdict::Holds
        }),
    ];
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = own_snapshot(dir.path());
        rise_store::write(
            &snapshot,
            &risex_state::reducer_version(),
            4153,
            START - 1,
            SNAPSHOT_HASH,
            999,
            &state(),
        )
        .unwrap();
        let mut options = options();
        options.snapshot_every = 1;
        let (_keep, shreds) = mpsc::channel(1);
        let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
        let report = run_with_status(
            &paths(dir.path()),
            &options,
            start_from(Some(&snapshot), None),
            shreds,
            VecSource {
                blocks: with_snapshot_block(blocks(4)),
                latency: Duration::ZERO,
            },
            Arc::new(glue(NoBook).with_rules(RULES)),
            tokio::time::sleep(Duration::from_millis(300)),
            pending(),
            None,
            Some(status),
        )
        .await
        .unwrap();
        assert_eq!(report.blocks, 4);
        assert_eq!(ASKED.load(Ordering::Relaxed), report.snapshots_written);
        assert!((1..4).contains(&report.snapshots_written), "{report:?}");
    });
}

/// A history snapshot write that fails is counted in the status and rendered in the metrics, and the run's report
/// counts it too. Here the directory the snapshots go in is a file, so that every write fails.
#[test]
fn a_failed_history_snapshot_is_a_metric_and_in_the_report() {
    common::paused_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = own_snapshot(dir.path());
        rise_store::write(
            &snapshot,
            &risex_state::reducer_version(),
            4153,
            START - 1,
            SNAPSHOT_HASH,
            999,
            &state(),
        )
        .unwrap();
        let start = start_from(Some(&snapshot), None);
        let log = dir.path().join("log");
        std::fs::create_dir_all(&log).unwrap();
        std::fs::write(rise_history::snapshots_dir(&log), b"not a directory").unwrap();
        let mut options = options();
        options.history_every = 1;
        let (_keep, shreds) = mpsc::channel(1);
        let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
        let report = run_with_status(
            &RunPaths {
                log: Some(log),
                ..paths(dir.path())
            },
            &options,
            start,
            shreds,
            VecSource {
                blocks: with_snapshot_block(blocks(2)),
                latency: Duration::ZERO,
            },
            Arc::new(glue(NoBook)),
            tokio::time::sleep(Duration::from_secs(2)),
            pending(),
            None,
            Some(Arc::clone(&status)),
        )
        .await
        .unwrap();
        assert_eq!(
            (
                report.history_snapshots_written,
                report.history_snapshot_failures
            ),
            (0, 2)
        );
        let text = render(&status.read());
        assert!(
            text.contains("\nshred_indexer_history_snapshot_failures_total 2\n"),
            "{text}"
        );
    });
}

/// The periodic snapshot checks the copy it writes on its own thread and leaves the result in the status;
/// the file it writes is the file a run without a status writes.
#[test]
fn the_periodic_snapshot_leaves_the_account_check_and_is_unchanged() {
    common::paused_test(|| async {
        async fn run_with(status: Option<Arc<Status>>) -> Vec<u8> {
            let dir = tempfile::tempdir().unwrap();
            let snapshot = own_snapshot(dir.path());
            let mut start_state = state();
            start_state.register(ALICE, 9);
            start_state.set_token_decimals(TOKEN, 6);
            start_state.set_balance(
                TOKEN,
                9,
                alloy::primitives::I256::try_from(-30_000_000_000_000_000_000_i128).unwrap(),
            );
            rise_store::write(
                &snapshot,
                &risex_state::reducer_version(),
                4153,
                START - 1,
                SNAPSHOT_HASH,
                999,
                &start_state,
            )
            .unwrap();
            let start = start_from(Some(&snapshot), None);
            let mut options = options();
            options.snapshot_every = 1;
            let (_keep, shreds) = mpsc::channel(1);
            run_with_status(
                &paths(dir.path()),
                &options,
                start,
                shreds,
                VecSource {
                    blocks: with_snapshot_block(blocks(2)),
                    latency: Duration::ZERO,
                },
                Arc::new(glue(NoBook)),
                tokio::time::sleep(Duration::from_secs(2)),
                pending(),
                None,
                status,
            )
            .await
            .unwrap();
            std::fs::read(paths(dir.path()).out_snapshot).unwrap()
        }
        let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
        let with = run_with(Some(Arc::clone(&status))).await;
        let without = run_with(None).await;
        assert!(with == without, "the snapshot differs");
        let read = status.read();
        assert!(
            read.checked_block >= START,
            "the check never ran: {}",
            read.checked_block
        );
        let audit: Vec<_> = read
            .audit
            .iter()
            .map(|&(name, _, value)| (name, value))
            .collect();
        // The manager holds nothing of the token, and the one account has no claim on it: no alarm.
        assert_eq!(
            audit,
            [
                (NEGATIVE_EQUITY.0, 1),
                (UNKNOWN.0, 0),
                (RULES_BROKEN.0, 0),
                (RULES_UNKNOWN.0, 0)
            ]
        );
    });
}
