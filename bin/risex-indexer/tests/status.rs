//! The status a run leaves for its readers: the tick, and the status line that must not change.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{future::pending, ops::ControlFlow, sync::Arc, time::Duration};

use alloy::primitives::B256;
use common::{
    ALICE, SNAPSHOT_HASH, START, TOKEN, VecSource, blocks, capture, glue, options, own_snapshot,
    paths, start_from, state, with_snapshot_block,
};
use rise_engine::{
    drive::{Step, drive, drive_steps},
    metrics::render,
    phase::{Exit, Phase, PhaseCell},
    run::{RunPaths, run_with_status},
    status::Status,
};
use rise_source::shred::StreamStats;
use risex_indexer::glue::NodeReads;
use risex_indexer::glue::{check_accounts, marks};
use risex_state::CONTRACTS_TAG;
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

/// An account below zero is counted, one at zero is not, and the count touches nothing in the state.
#[test]
fn an_account_below_zero_is_counted() {
    let mut state = state();
    state.register(ALICE, 9);
    state.set_token_decimals(TOKEN, 6);
    assert_eq!(check_accounts(&state), (0, 0));
    state.set_balance(
        TOKEN,
        9,
        alloy::primitives::I256::try_from(-3_000_000).unwrap(),
    );
    let before = state.clone();
    assert_eq!(check_accounts(&state), (1, 0));
    assert!(state == before);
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
        assert_eq!(
            audit,
            [
                ("shred_indexer_accounts_negative_equity", 1),
                ("shred_indexer_accounts_unknown", 0)
            ]
        );
    });
}

/// Settled collateral below zero is not a loss while the open positions' unsettled value covers it: the
/// account is counted only when its Cross balance, or an Isolated position's own balance, is below zero.
#[test]
fn an_account_is_below_zero_by_its_margin_balance_not_its_settled_collateral() {
    use alloy::primitives::{I256, U256};
    use risex_indexer::glue::below_zero;
    use risex_state::margin::Balances;
    let view = |collateral: i64, cross: i64| risex_views::AccountView {
        user: 9,
        markets: Vec::new(),
        stored: Some(I256::try_from(collateral).unwrap()),
        total: None,
        balances: Some(Balances {
            collateral: I256::try_from(collateral).unwrap(),
            cross_balance: I256::try_from(cross).unwrap(),
            free_cross: U256::ZERO,
        }),
        cross_health: None,
    };
    assert_eq!(
        below_zero(&view(-5, 7)),
        Some(false),
        "covered by its positions"
    );
    assert_eq!(below_zero(&view(5, -7)), Some(true));
    assert_eq!(
        below_zero(&view(-5, 0)),
        Some(false),
        "at zero is not below"
    );
}
