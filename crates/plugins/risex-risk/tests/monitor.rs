//! The liquidatable monitor: a publisher and shards that keep the unhealthy units current, equal to the full
//! pass after every transaction.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::I256;
use common::*;
use risex_risk::{Change, RiskOut, Verdict};
use risex_state::{
    book::Book, margin::Health, position::MarginMode, position::Position, state::State,
};
use risex_views::account_view;

/// Market 1 with user 7 long, market 2 with user 8 long; collateral so that a 20 % fall of the mark
/// crosses the line (`-8` and the base position: balance 42 at a mark of 100, about 2 at 80).
fn two_markets() -> State {
    let mut s = state();
    add_market_apart(&mut s, 2);
    for (market, user) in [(M, 7), (2, 8)] {
        s.set_position(market, user, base_position());
        s.set_balance(USDC, user, i(-8 * W));
    }
    s
}

fn unhealthy(changes: &[Change]) -> Vec<(u32, Option<u16>)> {
    changes
        .iter()
        .filter(|change| change.verdict != Verdict::Healthy)
        .map(|change| (change.user, change.market))
        .collect()
}

/// The change stream as a consumer of it reads it: every change, healthy ones too.
fn stream(changes: &[Change]) -> Vec<(u32, Option<u16>, Verdict)> {
    changes
        .iter()
        .map(|change| (change.user, change.market, change.verdict))
        .collect()
}

#[test]
fn a_touched_account_is_rechecked() {
    let mut s = base(100 * W);
    let mut monitor = Monitor::start(&mut s, 1);
    assert!(monitor.units().is_empty());
    let before = monitor.rechecks();
    s.set_balance(USDC, USER, i(-47 * W));
    let changes = monitor.after_tx(&mut s, false);
    assert_eq!(unhealthy(&changes), [(USER, None)]);
    assert_eq!(changes[0].verdict, Verdict::Liquidatable);
    assert_eq!(monitor.rechecks() - before, 1);
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_moved_mark_rechecks_only_that_markets_holders() {
    let mut s = two_markets();
    let mut monitor = Monitor::start(&mut s, 1);
    let before = monitor.rechecks();
    scale_mark(&mut s, 2, 80, 100);
    let changes = monitor.after_tx(&mut s, false);
    assert_eq!(monitor.rechecks() - before, 1, "only user 8 holds market 2");
    assert_eq!(unhealthy(&changes), [(8, None)]);
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_verdict_change_is_reported_once_each_way() {
    let mut s = two_markets();
    let mut monitor = Monitor::start(&mut s, 1);
    scale_mark(&mut s, M, 80, 100);
    let down = monitor.after_tx(&mut s, false);
    assert_eq!(unhealthy(&down), [(7, None)]);
    assert_equals_sweep(&monitor, &s);
    // Nothing moved for it: not reported again.
    scale_mark(&mut s, 2, 101, 100);
    assert!(unhealthy(&monitor.after_tx(&mut s, false)).is_empty());
    scale_mark(&mut s, M, 100, 80);
    let up = monitor.after_tx(&mut s, false);
    assert_eq!(up.len(), 1);
    assert_eq!((up[0].user, up[0].verdict), (7, Verdict::Healthy));
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_verdict_that_exists_only_between_two_updates_of_a_transaction_is_not_reported() {
    let mut s = two_markets();
    let mut monitor = Monitor::start(&mut s, 1);
    // The mark falls and the collateral rises in one transaction: unhealthy with the new mark and the old
    // collateral, healthy with both.
    scale_mark(&mut s, M, 80, 100);
    s.set_balance(USDC, 7, i(50 * W));
    assert!(monitor.after_tx(&mut s, false).is_empty());
    assert!(monitor.units().is_empty());
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_stale_feed_at_a_new_block_makes_units_unknown_and_back() {
    let mut s = two_markets();
    let mut monitor = Monitor::start(&mut s, 1);
    s.begin_block(NOW + 200);
    let changes = monitor.after_tx(&mut s, false);
    assert!(changes.iter().all(|c| c.verdict == Verdict::Unknown));
    assert_eq!(changes.len(), 2);
    assert_equals_sweep(&monitor, &s);
    // The feeds are written again at the new time.
    for market in [M, 2] {
        let m = *s.oracle().market(market).unwrap();
        for id in [m.index_feed.unwrap(), m.mark_feed.unwrap()] {
            s.oracle_mut().feed_mut(id).stork_timestamp_ns = (NOW + 200) * 1_000_000_000;
        }
    }
    let back = monitor.after_tx(&mut s, false);
    assert!(
        back.iter().all(|c| c.verdict == Verdict::Healthy),
        "{back:?}"
    );
    assert_eq!(back.len(), 2);
    assert!(monitor.units().is_empty());
}

#[test]
fn a_stale_feed_at_a_seal_without_logs_makes_units_unknown_and_back() {
    let mut s = two_markets();
    let mut monitor = Monitor::start(&mut s, 1);
    s.begin_block(NOW + 200);
    let changes = monitor.time_moved(&s);
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|c| c.verdict == Verdict::Unknown));
    assert_equals_sweep(&monitor, &s);
    s.begin_block(NOW);
    assert!(
        monitor
            .time_moved(&s)
            .iter()
            .all(|c| c.verdict == Verdict::Healthy)
    );
    assert!(monitor.units().is_empty());
}

/// A state with user 9 on the line at a maximum leverage of 20 and over it at 10 (an Isolated position with
/// resting orders and no leverage of its own: its orders' margin is the notional over the market's maximum
/// leverage, and that is earmarked from the Cross balance), and the market's config at a maximum leverage of 10.
fn on_the_line_at_leverage_20() -> (State, risex_state::state::Market) {
    let mut s = state();
    s.set_position(
        M,
        9,
        Position {
            margin_mode: MarginMode::Isolated,
            isolated_balance: (20 * W) as u128,
            leverage: 0,
            ..base_position()
        },
    );
    rest(&mut s, 9, risex_state::ids::Side::Buy, 1000, 990);
    add_market_apart(&mut s, 2);
    s.set_position(2, 9, base_position());
    s.set_balance(USDC, 9, i(0));
    let edge = |s: &State| {
        let v = account_view(s, 9);
        (v.balances.unwrap().cross_balance, v.total.unwrap().mm)
    };
    let (high, mm) = edge(&s);
    let mut lowered = s.clone();
    let mut config = lowered.market(M).unwrap().clone();
    config.max_leverage = 10;
    lowered.set_market(M, config.clone());
    let (low, _) = edge(&lowered);
    assert!(low < high, "the scenario needs the leverage to matter");
    // Collateral that puts the account on the line at a maximum leverage of 20.
    s.set_balance(USDC, 9, I256::try_from(mm).unwrap() - high);
    (s, config)
}

#[test]
fn a_maximum_leverage_change_refolds_the_markets_holders() {
    let (mut s, config) = on_the_line_at_leverage_20();
    let mut monitor = Monitor::start(&mut s, 1);
    assert!(monitor.units().is_empty());
    s.set_market(M, config);
    let changes = monitor.after_tx(&mut s, false);
    assert_eq!(unhealthy(&changes), [(9, None)], "{changes:?}");
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_maximum_leverage_change_that_recurs_after_a_rollback_refolds_the_holders_again() {
    let (sealed, config) = on_the_line_at_leverage_20();
    let mut s = sealed.clone();
    let mut monitor = Monitor::start(&mut s, 1);
    s.set_market(M, config.clone());
    assert_eq!(unhealthy(&monitor.after_tx(&mut s, false)), [(9, None)]);
    // The block is abandoned: the account is as it was, and the change comes again in the block that replaces it.
    s.restore_from(&sealed);
    monitor.rolled_back(&s);
    assert!(monitor.units().is_empty());
    s.set_market(M, config);
    let again = monitor.after_tx(&mut s, false);
    assert_eq!(unhealthy(&again), [(9, None)], "{again:?}");
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_dropped_book_is_one_market_not_every_unit() {
    let mut s = two_markets();
    s.set_balance(USDC, 7, i(-48 * W));
    scale_mark(&mut s, M, 80, 100);
    let mut monitor = Monitor::start(&mut s, 1);
    assert_equals_sweep(&monitor, &s);
    assert!(
        monitor
            .units()
            .iter()
            .any(|(user, market, _)| (*user, *market) == (7, None))
    );
    s.take_book(2);
    let changes = monitor.after_tx(&mut s, false);
    // Only the reported unit, which is unknown now, not every account's: the market is the news.
    assert_eq!(stream(&changes), [(7, None, Verdict::Unknown)]);
    assert_eq!(monitor.workers[0].shard().bookless(), [2]);
    assert_equals_sweep(&monitor, &s);
    // The book comes back: each Cross unit has a verdict again, and the unhealthy one is reported.
    s.set_book(2, Book::new(STEP_SIZE, STEP_PRICE, 0));
    let back = monitor.after_tx(&mut s, false);
    assert_eq!(unhealthy(&back), [(7, None)], "{back:?}");
    assert!(monitor.workers[0].shard().bookless().is_empty());
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_dropped_book_leaves_no_stale_verdict_in_the_change_stream() {
    let mut s = two_markets();
    s.set_balance(USDC, 7, i(-48 * W));
    scale_mark(&mut s, M, 80, 100);
    let mut monitor = Monitor::start(&mut s, 1);
    // User 7's Cross unit is liquidatable: it is what a consumer of the changes holds.
    s.take_book(2);
    let dropped = monitor.after_tx(&mut s, false);
    assert_eq!(stream(&dropped), [(7, None, Verdict::Unknown)]);
    // While the book is away the account is put right; its Cross unit stays unknown, which says nothing new.
    s.set_balance(USDC, 7, i(100 * W));
    assert!(monitor.after_tx(&mut s, false).is_empty());
    // The book returns: the consumer is told where the unit stands, which is healthy.
    s.set_book(2, Book::new(STEP_SIZE, STEP_PRICE, 0));
    let back = monitor.after_tx(&mut s, false);
    assert_eq!(stream(&back), [(7, None, Verdict::Healthy)]);
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_full_set_taken_while_a_book_is_away_names_the_markets_without_one() {
    let mut s = two_markets();
    s.set_balance(USDC, 7, i(-48 * W));
    scale_mark(&mut s, M, 80, 100);
    let mut monitor = Monitor::start(&mut s, 2);
    let units = |monitor: &Monitor| {
        monitor
            .full_set()
            .into_iter()
            .filter(|row| matches!(row, RiskOut::Unit { .. }))
            .count()
    };
    assert_eq!(units(&monitor), 1);
    assert_eq!(monitor.full_set().len(), 1, "no market is without a book");
    s.take_book(2);
    monitor.after_tx(&mut s, false);
    // The reported Cross unit is unknown, so it is not a unit of the full set: the first row of each worker says why.
    let full = monitor.full_set();
    let bookless: Vec<_> = full
        .iter()
        .filter_map(|row| match row {
            RiskOut::Bookless { shard, markets, .. } => Some((*shard, markets.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(bookless, [(0, vec![2]), (1, vec![2])]);
    assert_eq!(units(&monitor), 0);
    assert!(matches!(full[0], RiskOut::Bookless { .. }));
    s.set_book(2, Book::new(STEP_SIZE, STEP_PRICE, 0));
    monitor.after_tx(&mut s, false);
    assert!(
        monitor
            .full_set()
            .iter()
            .all(|row| !matches!(row, RiskOut::Bookless { .. }))
    );
    assert_eq!(units(&monitor), 1);
}

#[test]
fn the_change_stream_says_when_a_book_drops_and_when_it_returns_after_a_full_set() {
    let mut s = two_markets();
    let mut monitor = Monitor::start(&mut s, 2);
    // `(shard, markets, full)` of each row.
    let rows = |monitor: &mut Monitor| {
        monitor
            .take_bookless()
            .into_iter()
            .map(|row| match row {
                RiskOut::Bookless {
                    shard,
                    markets,
                    full,
                    ..
                } => (shard, markets, full),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };
    s.take_book(2);
    monitor.after_tx(&mut s, false);
    assert_eq!(
        rows(&mut monitor),
        [(0, vec![2], false), (1, vec![2], false)]
    );
    // A full set taken in the window says it too, and is not a transition.
    monitor.full_set();
    assert!(monitor.after_tx(&mut s, false).is_empty());
    assert!(rows(&mut monitor).is_empty());
    // The book returns: without this row nothing in the stream would say so, every account being healthy.
    s.set_book(2, Book::new(STEP_SIZE, STEP_PRICE, 0));
    monitor.after_tx(&mut s, false);
    assert_eq!(rows(&mut monitor), [(0, vec![], false), (1, vec![], false)]);
}

#[test]
fn the_change_stream_says_each_change_of_the_markets_without_a_book() {
    let mut s = two_markets();
    add_market_apart(&mut s, 3);
    let mut monitor = Monitor::start(&mut s, 1);
    let rows = |monitor: &mut Monitor| {
        monitor
            .take_bookless()
            .into_iter()
            .map(|row| match row {
                RiskOut::Bookless { markets, .. } => markets,
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };
    // Every step moves the set, and each is a row: a consumer that applies them holds the set as the shard does.
    s.take_book(2);
    monitor.after_tx(&mut s, false);
    assert_eq!(rows(&mut monitor), [vec![2]]);
    s.take_book(3);
    monitor.after_tx(&mut s, false);
    assert_eq!(rows(&mut monitor), [vec![2, 3]]);
    s.set_book(2, Book::new(STEP_SIZE, STEP_PRICE, 0));
    monitor.after_tx(&mut s, false);
    assert_eq!(rows(&mut monitor), [vec![3]]);
    // A commit that leaves the set as it was says nothing.
    s.set_balance(USDC, 7, i(-9 * W));
    monitor.after_tx(&mut s, false);
    assert!(rows(&mut monitor).is_empty());
    s.set_book(3, Book::new(STEP_SIZE, STEP_PRICE, 0));
    monitor.after_tx(&mut s, false);
    assert_eq!(rows(&mut monitor), [Vec::<u16>::new()]);
}

#[test]
fn a_rollback_inside_the_window_of_a_dropped_book_says_each_transition_once() {
    let mut sealed = two_markets();
    sealed.set_balance(USDC, 7, i(-48 * W));
    scale_mark(&mut sealed, M, 80, 100);
    let mut s = sealed.clone();
    let mut monitor = Monitor::start(&mut s, 1);
    s.take_book(2);
    let dropped = monitor.after_tx(&mut s, false);
    assert_eq!(stream(&dropped), [(7, None, Verdict::Unknown)]);
    // Back to the sealed state, which has the book: the unit has a verdict again.
    s.restore_from(&sealed);
    let back = monitor.rolled_back(&s);
    assert_eq!(stream(&back), [(7, None, Verdict::Closeout)]);
    assert_equals_sweep(&monitor, &s);
    // The drop again, then the book returns in pending and a rollback to a sealed state without the book brings
    // the window back: the unit goes unknown once more.
    s.take_book(2);
    assert_eq!(
        stream(&monitor.after_tx(&mut s, false)),
        [(7, None, Verdict::Unknown)]
    );
    let window = s.clone();
    s.set_book(2, Book::new(STEP_SIZE, STEP_PRICE, 0));
    assert_eq!(
        stream(&monitor.after_tx(&mut s, false)),
        [(7, None, Verdict::Closeout)]
    );
    s.restore_from(&window);
    assert_eq!(
        stream(&monitor.rolled_back(&s)),
        [(7, None, Verdict::Unknown)]
    );
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_rebuild_inside_the_window_of_a_dropped_book_reports_the_return_as_a_verdict() {
    let mut s = two_markets();
    s.set_balance(USDC, 7, i(-48 * W));
    scale_mark(&mut s, M, 80, 100);
    let mut monitor = Monitor::start(&mut s, 1);
    s.take_book(2);
    assert_eq!(
        stream(&monitor.after_tx(&mut s, false)),
        [(7, None, Verdict::Unknown)]
    );
    // The rebuilt worker has nothing reported to take back, and the rebuild's own finds are not changes.
    monitor.rebuild(&s, 0, None);
    assert!(monitor.units().is_empty());
    s.set_book(2, Book::new(STEP_SIZE, STEP_PRICE, 0));
    assert_eq!(
        stream(&monitor.after_tx(&mut s, false)),
        [(7, None, Verdict::Closeout)]
    );
    assert_equals_sweep(&monitor, &s);
}

#[test]
fn a_reducer_error_marks_suspect_until_settled() {
    let mut s = base(100 * W);
    let mut monitor = Monitor::start(&mut s, 2);
    assert!(
        monitor
            .workers
            .iter()
            .all(|worker| worker.shard().suspect().is_none())
    );
    s.set_balance(USDC, USER, i(90 * W));
    monitor.after_tx(&mut s, true);
    let at = monitor.workers[0].shard().suspect().unwrap();
    assert_eq!(monitor.workers[1].shard().suspect(), Some(at));
    // A second error does not move the start of the doubt.
    monitor.after_tx(&mut s, true);
    assert_eq!(monitor.workers[0].shard().suspect(), Some(at));
    let sealed = base(100 * W);
    s.restore_from(&sealed);
    monitor.rolled_back(&s);
    assert!(
        monitor
            .workers
            .iter()
            .all(|worker| worker.shard().suspect().is_none())
    );
}

#[test]
fn a_rollback_republishes_what_the_block_touched_and_equals_a_fresh_start() {
    let sealed = two_markets();
    let mut pending = sealed.clone();
    let mut monitor = Monitor::start(&mut pending, 2);
    scale_mark(&mut pending, M, 80, 100);
    pending.set_balance(USDC, 8, i(-60 * W));
    monitor.after_tx(&mut pending, false);
    assert!(!monitor.units().is_empty());
    pending.restore_from(&sealed);
    monitor.rolled_back(&pending);
    assert_equals_sweep(&monitor, &pending);
    let mut again = pending.clone();
    let fresh = Monitor::start(&mut again, 2);
    assert_eq!(monitor.units(), fresh.units());
    // And it keeps working after it.
    scale_mark(&mut pending, M, 80, 100);
    monitor.after_tx(&mut pending, false);
    assert_equals_sweep(&monitor, &pending);
}

#[test]
fn a_fresh_start_equals_the_maintained_shard() {
    let mut s = two_markets();
    let mut monitor = Monitor::start(&mut s, 3);
    for (market, num) in [(M, 80), (2, 70), (M, 130), (2, 150)] {
        scale_mark(&mut s, market, num, 100);
        monitor.after_tx(&mut s, false);
        s.set_balance(USDC, 7, i(-(num as i128) * W / 10));
        monitor.after_tx(&mut s, false);
        let mut copy = s.clone();
        let fresh = Monitor::start(&mut copy, 3);
        assert_eq!(monitor.units(), fresh.units());
        assert_equals_sweep(&monitor, &s);
    }
}

#[test]
fn the_health_of_a_unit_is_the_views() {
    let mut s = two_markets();
    scale_mark(&mut s, 2, 80, 100);
    let monitor = Monitor::start(&mut s, 1);
    let view = account_view(&s, 8);
    assert_ne!(view.cross_health, Some(Health::Healthy));
    assert_eq!(monitor.units().len(), 1);
}

#[test]
fn a_seal_leaves_what_pending_published_for_later_blocks_to_a_rollback() {
    let mut s = two_markets();
    let before = s.clone();
    let mut monitor = Monitor::start(&mut s, 1);
    // Block 1, which seals, moves user 7's collateral.
    s.set_balance(USDC, 7, i(-7 * W));
    monitor.after_tx_at(&mut s, false, 1);
    let mut sealed = before;
    sealed.set_balance(USDC, 7, i(-7 * W));
    // Block 2 is only in pending: user 8 withdraws more than the account holds.
    s.set_balance(USDC, 8, i(-60 * W));
    monitor.after_tx_at(&mut s, false, 2);
    assert!(!monitor.units().is_empty());
    monitor.sealed(1);
    // The sealed block 2 does not hold that withdrawal: pending is put back to the sealed state.
    s.restore_from(&sealed);
    monitor.rolled_back(&s);
    assert_equals_sweep(&monitor, &s);
    assert!(monitor.units().is_empty());
}

#[test]
fn a_second_commit_sees_none_of_the_first_commits_dirty_set() {
    let mut s = two_markets();
    let mut monitor = Monitor::start(&mut s, 1);
    s.set_balance(USDC, 7, i(-60 * W));
    assert_eq!(unhealthy(&monitor.after_tx(&mut s, false)), [(7, None)]);
    // The first transaction left its users and markets in the shard's buffers; the second names only its own.
    s.set_balance(USDC, 8, i(-60 * W));
    let before = monitor.rechecks();
    assert_eq!(unhealthy(&monitor.after_tx(&mut s, false)), [(8, None)]);
    assert_eq!(
        monitor.rechecks() - before,
        1,
        "user 7 is not checked again"
    );
    assert_equals_sweep(&monitor, &s);
}
