//! The worker over hand-built frames: when a market's drift raises the alert and when it clears, at the edges.
#![allow(clippy::unwrap_used, missing_docs)]

use std::collections::BTreeSet;

use alloy::primitives::U256;
use rise_plugin::{Alert, At, Effects, Frame, Severity, Worker};
use risex_drift::{DriftRecord, DriftWorker, Quote};

/// The index price, so that a basis point is 100 units of it.
const INDEX: u64 = 1_000_000;

/// A worker that raises above 100 bps after 3 blocks in a row and clears below 50 bps.
const fn worker() -> DriftWorker {
    DriftWorker::new(100, 50, 3)
}

/// A market's quote with both sides at `mid`.
fn at(market: u16, mid: u64) -> Frame<DriftRecord> {
    quote(market, INDEX, mid, mid)
}

fn quote(market: u16, index: u64, bid: u64, ask: u64) -> Frame<DriftRecord> {
    Frame::Record(DriftRecord {
        market,
        quote: Some(Quote {
            index: U256::from(index),
            bid: U256::from(bid),
            ask: U256::from(ask),
        }),
    })
}

const fn none(market: u16) -> Frame<DriftRecord> {
    Frame::Record(DriftRecord {
        market,
        quote: None,
    })
}

const TIME: Frame<DriftRecord> = Frame::Time { block: 1, ts: 1 };

/// One block: the frames, then the time; the alerts it raised.
fn block(
    worker: &mut DriftWorker,
    frames: impl IntoIterator<Item = Frame<DriftRecord>>,
) -> Vec<Alert> {
    let mut fx = Effects::default();
    for frame in frames {
        worker.on(frame, &mut fx);
    }
    worker.on(TIME, &mut fx);
    fx.alerts
}

/// 1 % above the index: 100 bps exactly.
const AT_RAISE: u64 = 1_010_000;
/// 0.5 % above: 50 bps exactly.
const AT_CLEAR: u64 = 1_005_000;

/// Blocks at `mid` for market 7, and whether each one said anything: `Some(active)` for a raise or a clear.
fn run(worker: &mut DriftWorker, mids: &[u64]) -> Vec<Option<bool>> {
    mids.iter()
        .map(|&mid| block(worker, [at(7, mid)]).first().map(|a| a.active))
        .collect()
}

#[test]
fn exactly_the_raise_bound_does_not_count_and_one_above_does() {
    let mut w = worker();
    assert_eq!(run(&mut w, &[AT_RAISE; 5]), [None; 5]);
    let mut w = worker();
    assert_eq!(run(&mut w, &[AT_RAISE + 1; 3]), [None, None, Some(true)]);
    // One below the bound neither.
    let mut w = worker();
    assert_eq!(run(&mut w, &[AT_RAISE - 1; 4]), [None; 4]);
}

#[test]
fn the_raise_comes_at_the_last_of_the_consecutive_blocks_and_a_break_restarts_the_count() {
    let mut w = worker();
    // Two over, one at the bound (not over), two over: no raise; the third of the next run raises.
    assert_eq!(
        run(
            &mut w,
            &[
                AT_RAISE + 1,
                AT_RAISE + 1,
                AT_RAISE,
                AT_RAISE + 1,
                AT_RAISE + 1,
                AT_RAISE + 1
            ]
        ),
        [None, None, None, None, None, Some(true)]
    );
    // A block back near the index also breaks the run.
    let mut w = worker();
    assert_eq!(
        run(
            &mut w,
            &[
                AT_RAISE + 1,
                AT_RAISE + 1,
                INDEX,
                AT_RAISE + 1,
                AT_RAISE + 1
            ]
        ),
        [None; 5]
    );
    // One block is enough when the option says so.
    let mut w = DriftWorker::new(100, 50, 1);
    assert_eq!(run(&mut w, &[AT_RAISE + 1]), [Some(true)]);
}

#[test]
fn exactly_the_clear_bound_does_not_clear_and_one_below_does_once() {
    let mut w = worker();
    run(&mut w, &[AT_RAISE + 1; 3]);
    // Between the bounds, at the clear bound: still on, nothing said.
    assert_eq!(run(&mut w, &[AT_RAISE, AT_CLEAR, AT_CLEAR]), [None; 3]);
    assert_eq!(run(&mut w, &[AT_CLEAR - 1]), [Some(false)]);
    // Cleared once: a further block below says nothing.
    assert_eq!(run(&mut w, &[AT_CLEAR - 1, INDEX]), [None, None]);
    // And a new raise needs the whole count again.
    assert_eq!(
        run(&mut w, &[AT_RAISE + 1, AT_RAISE + 1, AT_RAISE + 1]),
        [None, None, Some(true)]
    );
}

#[test]
fn an_alert_is_on_while_above_the_clear_bound_whatever_the_count() {
    let mut w = worker();
    run(&mut w, &[AT_RAISE + 1; 3]);
    // Over the raise bound for long: no second raise.
    assert_eq!(run(&mut w, &[AT_RAISE + 1; 5]), [None; 5]);
    // Dropping into the band does not clear it, and coming back over it does not raise it again.
    assert_eq!(run(&mut w, &[AT_CLEAR + 1, AT_RAISE + 1]), [None; 2]);
}

#[test]
fn a_block_with_no_prices_neither_counts_nor_clears_and_restarts_the_count() {
    let mut w = worker();
    // Two over, a block with no price, two over: no raise.
    assert_eq!(block(&mut w, [at(7, AT_RAISE + 1)]), []);
    assert_eq!(block(&mut w, [at(7, AT_RAISE + 1)]), []);
    assert_eq!(block(&mut w, [none(7)]), []);
    assert_eq!(block(&mut w, [at(7, AT_RAISE + 1)]), []);
    assert_eq!(block(&mut w, [at(7, AT_RAISE + 1)]), []);
    assert_eq!(block(&mut w, [at(7, AT_RAISE + 1)]).len(), 1);
    // An alert that is on is not cleared by a block with no price, nor by an index of 0.
    assert_eq!(block(&mut w, [none(7)]), []);
    assert_eq!(block(&mut w, [quote(7, 0, 5, 5)]), []);
    // It clears at the next block that has prices and is below the bound.
    let cleared = block(&mut w, [at(7, INDEX)]);
    assert_eq!(cleared.len(), 1);
    assert!(!cleared[0].active);
}

#[test]
fn the_mid_is_the_floored_average_of_the_impact_prices_and_not_the_index_side() {
    // (1,000,000 + 1,020,001) / 2 = 1,010,000.5, floored to the bound: not over.
    let mut w = worker();
    for _ in 0..3 {
        assert_eq!(block(&mut w, [quote(7, INDEX, INDEX, 1_020_001)]), []);
    }
    // One more on the ask: 1,010,001: over.
    let mut w = DriftWorker::new(100, 50, 1);
    assert_eq!(block(&mut w, [quote(7, INDEX, INDEX, 1_020_003)]).len(), 1);
    // Below the index counts the same, by the distance.
    let mut w = DriftWorker::new(100, 50, 1);
    assert_eq!(block(&mut w, [at(7, 990_000)]), []);
    assert_eq!(block(&mut w, [at(7, 989_999)]).len(), 1);
}

#[test]
fn the_alert_is_a_warning_for_the_market_with_the_drift_in_whole_basis_points() {
    let mut w = DriftWorker::new(100, 50, 1);
    // 1.2345 % above: 123 whole bps.
    let raised = block(&mut w, [at(9, 1_012_345)]);
    assert_eq!(
        raised,
        [Alert {
            name: "book_drift",
            subject: 9,
            active: true,
            severity: Severity::Warn,
            value: 123,
        }]
    );
    // The clear carries the drift that cleared it: 0.2 %, 20 bps.
    let cleared = block(&mut w, [at(9, 1_002_000)]);
    assert_eq!((cleared[0].active, cleared[0].value), (false, 20));
}

#[test]
fn markets_are_judged_each_by_its_own_quote_in_ascending_order() {
    let mut w = DriftWorker::new(100, 50, 1);
    let got = block(
        &mut w,
        [at(9, AT_RAISE + 1), at(2, AT_RAISE + 1), at(5, INDEX)],
    );
    assert_eq!(got.iter().map(|a| a.subject).collect::<Vec<_>>(), [2, 9]);
}

#[test]
fn a_full_output_raises_what_is_on() {
    let mut w = worker();
    run(&mut w, &[AT_RAISE + 1; 3]);
    let mut fx = Effects::default();
    w.full_output(At::default(), &mut fx);
    assert_eq!(fx.alerts.len(), 1);
    assert!(fx.alerts[0].active && fx.alerts[0].subject == 7);
    // A market that is not on is not said.
    let mut w = worker();
    run(&mut w, &[AT_RAISE + 1; 2]);
    let mut fx = Effects::default();
    w.full_output(At::default(), &mut fx);
    assert!(fx.alerts.is_empty());
}

/// What the sink writes when a worker's alerts are `held` and it then says a full set: a raise for each alert of the
/// set that was not held, a clear for each held one the set does not repeat (`rise-engine/src/host/alerts.rs`).
fn sink_writes(held: &BTreeSet<u64>, full: &[Alert]) -> (Vec<u64>, Vec<u64>) {
    let now: BTreeSet<u64> = full
        .iter()
        .filter(|a| a.active)
        .map(|a| a.subject)
        .collect();
    (
        now.difference(held).copied().collect(),
        held.difference(&now).copied().collect(),
    )
}

/// The host's rebuild without a time: a reset, the full set, a commit. The alerts the worker says after it.
fn rebuilt(w: &mut DriftWorker, full: impl IntoIterator<Item = Frame<DriftRecord>>) -> Vec<Alert> {
    let mut fx = Effects::default();
    w.on(Frame::Reset, &mut fx);
    for frame in full {
        w.on(frame, &mut fx);
    }
    w.on(Frame::Commit(At::default()), &mut fx);
    let mut out = Effects::default();
    w.full_output(At::default(), &mut out);
    out.alerts
}

fn held(w: &DriftWorker) -> BTreeSet<u64> {
    let mut fx = Effects::default();
    w.full_output(At::default(), &mut fx);
    fx.alerts.iter().map(|a| a.subject).collect()
}

/// The host ends a rebuild with the last block's `Time`: it is not a block, and does not count towards a raise.
#[test]
fn the_time_that_ends_a_rebuild_is_not_a_block() {
    let mut w = worker();
    let mut fx = Effects::default();
    for frame in [
        Frame::Reset,
        at(7, AT_RAISE + 1),
        TIME,
        Frame::Commit(At::default()),
    ] {
        w.on(frame, &mut fx);
    }
    // Two blocks over the bound: not the three that raise, which the rebuild's `Time` would have made of them.
    assert_eq!(run(&mut w, &[AT_RAISE + 1; 2]), [None, None]);
    assert_eq!(run(&mut w, &[AT_RAISE + 1]), [Some(true)]);
}

#[test]
fn a_rebuild_while_a_market_is_on_between_the_bounds_writes_nothing() {
    let mut w = worker();
    run(&mut w, &[AT_RAISE + 1; 3]);
    let before = held(&w);
    assert_eq!(before, BTreeSet::from([7]));
    // The market is now between 50 and 100 bps: still on.
    let said = rebuilt(&mut w, [at(7, AT_CLEAR + 1)]);
    assert_eq!(said.len(), 1);
    assert!(said[0].active && said[0].subject == 7);
    assert_eq!(sink_writes(&before, &said), (vec![], vec![]));
    // The next blocks say nothing while it stays so, and it clears once it is below the bound.
    assert_eq!(run(&mut w, &[AT_CLEAR + 1, AT_RAISE]), [None, None]);
    assert_eq!(run(&mut w, &[AT_CLEAR - 1, INDEX]), [Some(false), None]);
}

#[test]
fn a_rebuild_while_a_market_is_on_at_the_clear_bound_or_with_no_price_keeps_it() {
    for quote in [at(7, AT_CLEAR), none(7), quote_index_zero()] {
        let mut w = worker();
        run(&mut w, &[AT_RAISE + 1; 3]);
        let before = held(&w);
        let said = rebuilt(&mut w, [quote]);
        assert_eq!(sink_writes(&before, &said), (vec![], vec![]));
    }
}

fn quote_index_zero() -> Frame<DriftRecord> {
    quote(7, 0, 5, 5)
}

#[test]
fn a_rebuild_while_a_market_is_below_the_clear_bound_writes_its_clear() {
    let mut w = worker();
    run(&mut w, &[AT_RAISE + 1; 3]);
    let before = held(&w);
    let said = rebuilt(&mut w, [at(7, AT_CLEAR - 1)]);
    assert!(said.is_empty());
    assert_eq!(sink_writes(&before, &said), (vec![], vec![7]));
    // It is off now: the next block says nothing, and a raise needs the whole count.
    assert_eq!(run(&mut w, &[INDEX]), [None]);
    assert_eq!(
        run(&mut w, &[AT_RAISE + 1, AT_RAISE + 1, AT_RAISE + 1]),
        [None, None, Some(true)]
    );
}

#[test]
fn a_rebuild_starts_the_run_of_a_market_that_is_not_on_from_zero_and_says_nothing_of_it() {
    let mut w = worker();
    run(&mut w, &[AT_RAISE + 1; 2]);
    let said = rebuilt(&mut w, [at(7, AT_RAISE + 1)]);
    assert!(said.is_empty());
    // Two blocks over before the reset do not count: the third block after it is the first to be over.
    assert_eq!(
        run(&mut w, &[AT_RAISE + 1, AT_RAISE + 1, AT_RAISE + 1]),
        [None, None, Some(true)]
    );
}

#[test]
fn a_reset_with_no_full_set_after_it_keeps_what_is_on_and_a_fresh_worker_has_nothing() {
    let mut w = worker();
    run(&mut w, &[AT_RAISE + 1; 3]);
    let mut fx = Effects::default();
    w.on(Frame::Reset, &mut fx);
    assert_eq!(held(&w), BTreeSet::from([7]));
    assert!(held(&worker()).is_empty());
}
