//! The read layer on small log directories made by hand.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    sync::{Arc, Barrier},
    thread::JoinHandle,
    time::Duration,
};

use alloy::primitives::{B256, I256};
use common::{
    ALICE, ALICE_ID, ANCHOR, BIG, BOB, BOB_ID, CAROL, Fixture, H1, H2, H3, OPEN, S1, S2, TOKEN,
    alice_all, amount, build_index, ids, seal_blocks, tx_hash,
};
use risex_api::{
    AccountId, ApiError, Limits, Page, PageQuery, Point, Replay, Source, TxOut, parse_cursor,
};
use risex_index::{BUILDER_VERSION, Index, Pos, Table};
use risex_state::reduce::Inexact;

const ALICE_USER: AccountId = AccountId::User(ALICE_ID);

fn newest(limit: usize) -> PageQuery {
    PageQuery {
        limit: Some(limit),
        ..PageQuery::default()
    }
}

fn oldest(limit: usize) -> PageQuery {
    PageQuery {
        newest_first: false,
        ..newest(limit)
    }
}

/// Every page of an account's timeline, until there is no next one.
fn all_pages(source: &Source, id: AccountId, first: PageQuery) -> Vec<(u64, u32)> {
    let mut got = Vec::new();
    let mut query = first;
    loop {
        let page = source.account_txs(id, query).unwrap();
        got.extend(ids(&page.items));
        match page.next {
            Some(cursor) => query.cursor = Some(parse_cursor(&cursor).unwrap()),
            None => return got,
        }
    }
}

fn reversed(mut v: Vec<(u64, u32)>) -> Vec<(u64, u32)> {
    v.reverse();
    v
}

#[test]
fn the_tail_is_in_an_accounts_newest_page() {
    let f = Fixture::new(false);
    let source = f.source();
    let page = source.account_txs(ALICE_USER, newest(3)).unwrap();
    assert_eq!(ids(&page.items), vec![(125, 2), (125, 0), (124, 2)]);
    assert_eq!(page.as_of.block, 125);
    assert_eq!(page.covered, vec![(S1.0, OPEN.1)]);
    assert!(page.gaps.is_empty());
    assert!(page.next.is_some());
    let first = &page.items[0];
    assert_eq!(first.logs[0].name, Some("DepositedCollateral"));
    assert_eq!(
        first.account_logs,
        Some(1),
        "one log names the account, twice, and counts once"
    );
}

#[test]
fn a_page_across_the_tail_and_the_index_has_each_tx_once() {
    let f = Fixture::new(false);
    let source = f.source();
    for limit in [1, 4, 7, 50] {
        assert_eq!(
            all_pages(&source, ALICE_USER, newest(limit)),
            alice_all(),
            "limit {limit}"
        );
        assert_eq!(
            all_pages(&source, ALICE_USER, oldest(limit)),
            reversed(alice_all()),
            "limit {limit}, oldest first"
        );
    }
}

#[test]
fn a_page_across_the_tail_and_the_index_has_each_tx_once_when_the_segment_seals_between_pages() {
    let f = Fixture::new(false);
    let source = f.source();
    let first = source.account_txs(ALICE_USER, newest(6)).unwrap();
    assert_eq!(ids(&first.items)[0], (125, 2), "the first page is the tail");

    // The open segment seals and the builder indexes it, between two pages.
    f.seal_open();
    build_index(f.path());
    source.refresh().unwrap();

    let mut got = ids(&first.items);
    let mut query = newest(6);
    query.cursor = first.next.as_deref().map(|c| parse_cursor(c).unwrap());
    loop {
        let page = source.account_txs(ALICE_USER, query).unwrap();
        got.extend(ids(&page.items));
        match page.next {
            Some(c) => query.cursor = Some(parse_cursor(&c).unwrap()),
            None => break,
        }
    }
    assert_eq!(got, alice_all());
}

#[test]
fn a_segment_sealed_and_not_indexed_is_a_stated_gap_not_a_silent_one() {
    // The builder is behind the log.
    let f = Fixture::new(false);
    f.seal_open();
    let source = f.source();
    let page = source.account_txs(ALICE_USER, newest(2)).unwrap();
    assert_eq!(
        ids(&page.items),
        vec![(120, 2), (120, 0)],
        "only the covered part answers"
    );
    assert_eq!(page.covered, vec![(S1.0, S2.1)]);
    assert_eq!(page.gaps, vec![OPEN]);
    assert_eq!(page.as_of.block, OPEN.1);

    // A cursor inside the gap is refused, not answered from what is around it.
    let mut query = newest(2);
    query.cursor = Some(Pos { block: 124, tx: 2 });
    let err = source.account_txs(ALICE_USER, query).unwrap_err();
    assert!(
        matches!(err, ApiError::NotCovered { block: 124, .. }),
        "{err:?}"
    );

    // Once the builder has caught up, the gap is gone.
    build_index(f.path());
    source.refresh().unwrap();
    let page = source.account_txs(ALICE_USER, newest(2)).unwrap();
    assert!(page.gaps.is_empty());
    assert_eq!(ids(&page.items), vec![(125, 2), (125, 0)]);
}

#[test]
fn a_hole_in_the_log_is_a_gap_on_every_page_and_a_log_without_one_has_none() {
    let f = Fixture::new(false);
    let source = f.source();
    for query in [newest(4), oldest(4)] {
        assert!(
            source
                .account_txs(ALICE_USER, query)
                .unwrap()
                .gaps
                .is_empty(),
            "a log with no hole has no gap"
        );
    }

    // A sealed segment is moved out of the log (the repair of the operator's docs), which leaves a hole in it.
    std::fs::remove_file(rise_log::sealed_path(f.path(), S2.0, S2.1)).unwrap();
    source.refresh().unwrap();
    for first in [newest(4), oldest(4)] {
        let mut got = Vec::new();
        let mut query = first;
        loop {
            let page = source.account_txs(ALICE_USER, query).unwrap();
            assert_eq!(page.gaps, vec![S2], "the page that skips the hole says so");
            assert!(!page.partial, "partial is the cold-segment cap alone");
            got.extend(ids(&page.items));
            match page.next {
                Some(c) => query.cursor = Some(parse_cursor(&c).unwrap()),
                None => break,
            }
        }
        let mut whole: Vec<_> = alice_all()
            .into_iter()
            .filter(|&(block, _)| !(S2.0..=S2.1).contains(&block))
            .collect();
        if !first.newest_first {
            whole.reverse();
        }
        assert_eq!(got, whole, "the walk holds what the log holds, and no more");
    }
}

/// What a set says of the log: the log, the open segment, the state ranges and the stops.
type Held = (
    Vec<(u64, u64)>,
    Option<(u64, u64)>,
    Vec<(u64, u64)>,
    Vec<(u64, String)>,
);

fn held(source: &Source) -> Held {
    let s = source.status().unwrap();
    (s.log, s.open, s.state, s.stops)
}

#[test]
fn a_refreshed_set_holds_what_a_fresh_open_holds_after_a_seal_and_a_stop() {
    // A set's history takes a copy of the listing the set holds, and its stops are the ones the history loaded:
    // what a block appended and sealed, and a stop recorded, between two refreshes show is what a fresh open shows.
    // The block is what a history over the previous listing would lack (a seal alone moves no range).
    let f = Fixture::new(false);
    let source = f.source();
    assert_eq!(held(&source).1, Some(OPEN));

    f.append(OPEN.1 + 1);
    f.seal_open();
    source.refresh().unwrap();
    assert_eq!(held(&source), held(&f.source()));
    assert_eq!(
        held(&source),
        (
            vec![(S1.0, OPEN.1 + 1)],
            None,
            vec![(ANCHOR, OPEN.1 + 1)],
            vec![]
        )
    );

    rise_history::record_stop(f.path(), 123, "a reducer error").unwrap();
    source.refresh().unwrap();
    assert_eq!(held(&source), held(&f.source()));
    assert_eq!(
        held(&source),
        (
            vec![(S1.0, OPEN.1 + 1)],
            None,
            vec![(ANCHOR, 122)],
            vec![(123, "a reducer error".to_owned())]
        )
    );
}

#[test]
fn the_next_page_starts_strictly_after_the_cursor_both_orders() {
    let f = Fixture::new(false);
    let source = f.source();
    let at = |block, tx| Some(Pos { block, tx });
    let page = |q: PageQuery| ids(&source.account_txs(ALICE_USER, q).unwrap().items);
    let mut q = newest(2);
    q.cursor = at(110, 2);
    assert_eq!(page(q), vec![(110, 0), (109, 2)]);
    q.cursor = at(110, 1); // between two of the account's transactions
    assert_eq!(page(q), vec![(110, 0), (109, 2)]);
    let mut q = oldest(2);
    q.cursor = at(110, 2);
    assert_eq!(page(q), vec![(111, 0), (111, 2)]);
    q.cursor = at(110, 1);
    assert_eq!(page(q), vec![(110, 2), (111, 0)]);
    // A cursor at the very end in the direction of travel leaves an empty last page, without a next.
    let mut q = oldest(2);
    q.cursor = at(125, 2);
    let last = source.account_txs(ALICE_USER, q).unwrap();
    assert!(last.items.is_empty() && last.next.is_none());
}

#[test]
fn a_cursor_or_a_range_outside_coverage_is_not_covered() {
    let f = Fixture::new(false);
    let source = f.source();
    for block in [50u32, 100, 126, 1_000] {
        let mut q = newest(2);
        q.cursor = Some(Pos { block, tx: 0 });
        let err = source.account_txs(ALICE_USER, q).unwrap_err();
        match err {
            ApiError::NotCovered { block: b, covered } => {
                assert_eq!(b, u64::from(block));
                assert_eq!(covered, vec![(S1.0, OPEN.1)]);
            }
            other => panic!("{other:?}"),
        }
    }
    let q = PageQuery {
        from_block: Some(90),
        ..newest(2)
    };
    assert!(matches!(
        source.account_txs(ALICE_USER, q).unwrap_err(),
        ApiError::NotCovered { block: 90, .. }
    ));
    // A range inside coverage is answered, and only from it.
    let q = PageQuery {
        from_block: Some(110),
        to_block: Some(111),
        ..oldest(10)
    };
    assert_eq!(
        ids(&source.account_txs(ALICE_USER, q).unwrap().items),
        vec![(110, 0), (110, 2), (111, 0), (111, 2)]
    );
    // An explicit range the other way round, or a limit of 0, is a bad request.
    let q = PageQuery {
        from_block: Some(120),
        to_block: Some(110),
        ..newest(2)
    };
    assert!(matches!(
        source.account_txs(ALICE_USER, q),
        Err(ApiError::BadRequest(_))
    ));
    assert!(matches!(
        source.account_txs(ALICE_USER, newest(0)),
        Err(ApiError::BadRequest(_))
    ));
}

#[test]
fn a_range_with_only_an_upper_end_starts_at_the_log_s_first_block() {
    let f = Fixture::new(false);
    let source = f.source();
    let upto = PageQuery {
        to_block: Some(111),
        ..oldest(10)
    };
    let both = PageQuery {
        from_block: Some(S1.0),
        ..upto
    };
    let page = source.account_txs(ALICE_USER, upto).unwrap();
    assert!(!page.items.is_empty());
    assert_eq!(
        ids(&page.items),
        ids(&source.account_txs(ALICE_USER, both).unwrap().items)
    );
    // An upper end before the log holds anything has nothing to answer from.
    let before = PageQuery {
        to_block: Some(S1.0 - 1),
        ..upto
    };
    assert!(matches!(
        source.account_txs(ALICE_USER, before).unwrap_err(),
        ApiError::NotCovered { block, .. } if block == S1.0 - 1
    ));
}

#[test]
fn a_limit_above_the_maximum_is_clamped_and_said() {
    let f = Fixture::new(false);
    let source = f.source_with(Limits {
        page_max: 5,
        ..Limits::default()
    });
    let page = source.account_txs(ALICE_USER, newest(1_000)).unwrap();
    assert_eq!(
        (page.items.len(), page.limit, page.limit_clamped),
        (5, 5, true)
    );
    let page = source.account_txs(ALICE_USER, newest(3)).unwrap();
    assert!(!page.limit_clamped);
}

/// A page reads one position past its end to know whether another follows; at the largest limit that is not a sum
/// that fits, and the page must still answer: everything there is, and no next page.
#[test]
fn a_limit_of_usize_max_answers_with_no_next_page() {
    let f = Fixture::new(false);
    let source = f.source_with(Limits {
        page_default: usize::MAX,
        page_max: usize::MAX,
        ..Limits::default()
    });
    for query in [
        newest(usize::MAX),
        PageQuery {
            limit: None,
            ..newest(1)
        },
    ] {
        let page = source.account_txs(ALICE_USER, query).unwrap();
        assert!(page.items.len() > 5 && page.next.is_none() && !page.limit_clamped);
        assert_eq!(page.limit, usize::MAX);
    }
}

#[test]
fn an_unresolved_address_is_not_found_with_its_pending_count() {
    let f = Fixture::new(true);
    let source = f.source();
    // CAROL is named in a sealed segment (103) and in the open one (123), and no registration is in the log
    // or in the anchor.
    let err = source
        .account_txs(AccountId::Address(CAROL), newest(5))
        .unwrap_err();
    match err {
        ApiError::NotFound {
            pending, covered, ..
        } => {
            assert_eq!(pending, Some(2));
            assert_eq!(covered, vec![(S1.0, OPEN.1)]);
        }
        other => panic!("{other:?}"),
    }
    // A registered address is its user.
    let by_address = all_pages(&source, AccountId::Address(ALICE), newest(50));
    assert_eq!(by_address, all_pages(&source, ALICE_USER, newest(50)));
    assert_eq!(
        all_pages(&source, AccountId::Address(BOB), newest(50)),
        all_pages(&source, AccountId::User(BOB_ID), newest(50))
    );
}

fn state_at(
    source: &Source,
    block: u64,
    tx: Option<u32>,
) -> Result<risex_api::AccountStateOut, ApiError> {
    source.account_state(ALICE_USER, Point { block, tx })
}

fn stored(state: &risex_api::AccountStateOut) -> String {
    state.view["stored"].as_str().unwrap().to_owned()
}

/// What ALICE holds after blocks `from..=to` whole, and the transactions of `last` up to `upto`, in WAD.
fn wad_after(to: u64, upto: Option<(u64, u32)>) -> String {
    let mut total: u128 = (S1.0..=to)
        .map(|n| u128::from(amount(n, 0) + amount(n, 2)))
        .sum();
    if let Some((n, tx)) = upto {
        total += (0..=tx)
            .filter(|t| [0, 2].contains(t))
            .map(|t| u128::from(amount(n, t)))
            .sum::<u128>();
    }
    (total * 1_000_000_000_000).to_string()
}

#[test]
fn account_state_is_the_reducers_state_at_the_point() {
    let f = Fixture::new(false);
    let source = f.source();
    let s = state_at(&source, 110, None).unwrap();
    assert_eq!(stored(&s), wad_after(110, None));
    // Block 110 is indexed, so it is read and not replayed.
    assert_eq!(
        (s.user, s.as_of.block, s.replay),
        (
            ALICE_ID,
            110,
            Replay {
                from: 110,
                blocks: 0
            }
        )
    );
    assert_eq!(s.address, format!("{ALICE:#x}"));
    // Inside a block: after transaction 0 only, and by address.
    let mid = source
        .account_state(
            AccountId::Address(ALICE),
            Point {
                block: 110,
                tx: Some(0),
            },
        )
        .unwrap();
    assert_eq!(stored(&mid), wad_after(109, Some((110, 0))));
    assert_eq!(mid.as_of.tx, Some(0));
    // A block in the open segment is reachable too, by a replay from the anchor.
    let open = state_at(&source, 125, None).unwrap();
    assert_eq!(stored(&open), wad_after(125, None));
    assert_eq!((open.replay.from, open.replay.blocks), (ANCHOR, 25));
}

#[test]
fn a_tx_past_the_last_is_the_whole_block() {
    let f = Fixture::new(false);
    let source = f.source();
    let whole = state_at(&source, 110, None).unwrap();
    let past = state_at(&source, 110, Some(99)).unwrap();
    assert_eq!(stored(&past), stored(&whole));
    let between = state_at(&source, 110, Some(1)).unwrap();
    assert_eq!(
        stored(&between),
        wad_after(109, Some((110, 0))),
        "transaction 1 does not deposit for ALICE"
    );
}

#[test]
fn state_before_an_anchor_in_a_gap_after_a_stop_and_past_the_head_is_not_covered() {
    let f = Fixture::new(false);
    let source = f.source();
    let covered = vec![(ANCHOR, OPEN.1)];
    // Before the anchor.
    match state_at(&source, ANCHOR - 1, None).unwrap_err() {
        ApiError::NotCovered { block, covered: c } => {
            assert_eq!((block, c), (ANCHOR - 1, covered.clone()));
        }
        other => panic!("{other:?}"),
    }
    // Past the head: the first block the log lacks.
    match state_at(&source, 130, None).unwrap_err() {
        ApiError::NotCovered { block, covered: c } => assert_eq!((block, c), (OPEN.1 + 1, covered)),
        other => panic!("{other:?}"),
    }
    // At a stop.
    rise_history::record_stop(f.path(), 115, "a reducer error").unwrap();
    source.refresh().unwrap();
    match state_at(&source, 118, None).unwrap_err() {
        ApiError::NotCovered { block, covered: c } => {
            assert_eq!((block, c), (118, vec![(ANCHOR, 114)]))
        }
        other => panic!("{other:?}"),
    }
    assert!(state_at(&source, 114, None).is_ok());
    assert_eq!(
        source.status().unwrap().stops,
        vec![(115, "a reducer error".to_owned())]
    );

    // In a gap of the log: blocks 106 to 110 are missing.
    let dir = tempfile::tempdir().unwrap();
    seal_blocks(dir.path(), 101, 105, false);
    seal_blocks(dir.path(), 111, 115, false);
    common::anchor(dir.path());
    build_index(dir.path());
    let gappy = Source::open(dir.path(), Limits::default()).unwrap();
    match state_at(&gappy, 112, None).unwrap_err() {
        ApiError::NotCovered { block, covered: c } => {
            assert_eq!((block, c), (106, vec![(ANCHOR, 105)]))
        }
        other => panic!("{other:?}"),
    }
    assert!(state_at(&gappy, 105, None).is_ok());
}

/// A log that outlived a release: the range of the anchor at `ANCHOR` was written by another state revision, which
/// this build cannot read, and the range of the anchor at `S1.1` is its own. A block in the first has no state for
/// this build, which is what the API says of any block with none; and the ranges it lists are those that have some.
#[test]
fn state_in_a_range_whose_anchor_another_reducer_wrote_is_not_covered() {
    let dir = tempfile::tempdir().unwrap();
    seal_blocks(dir.path(), S1.0, S1.1, false);
    seal_blocks(dir.path(), S2.0, S2.1, false);
    let old = common::block(ANCHOR, false);
    rise_store::write(
        &rise_history::anchor_path(dir.path(), ANCHOR),
        "0.0.1+contracts-v0.1.30+state-3",
        4153,
        ANCHOR,
        old.hash,
        old.timestamp,
        &common::start(),
    )
    .unwrap();
    let new = common::block(S1.1, false);
    let snapshot = dir.path().join("new.snap");
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        S1.1,
        new.hash,
        new.timestamp,
        &common::start(),
    )
    .unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(dir.path(), &snapshot).unwrap();
    build_index(dir.path());
    let source = Source::open(
        dir.path(),
        Limits {
            heavy_concurrency: 1,
            ..Limits::default()
        },
    )
    .unwrap();
    let covered = vec![(S1.1, S2.1)];
    // The answer is the same with every heavy permit held: no replay is tried for it.
    let held = source.try_heavy().unwrap();
    match state_at(&source, 105, None).unwrap_err() {
        ApiError::NotCovered { block, covered: c } => {
            assert_eq!((block, c), (105, covered.clone()))
        }
        other => panic!("{other:?}"),
    }
    drop(held);
    assert!(state_at(&source, 115, None).is_ok());
    assert_eq!(source.status().unwrap().state, covered);
}

/// What the index's history tables hold for the old range is another revision's values: this build does not stand
/// behind them, so a point they hold answers as one they do not.
#[test]
fn a_point_the_history_tables_hold_in_a_set_aside_range_is_not_covered_too() {
    let f = Fixture::new(false);
    let held = state_at(&f.source(), 110, None).unwrap();
    assert_eq!(held.replay.blocks, 0, "the tables hold block 110");
    rise_store::write(
        &rise_history::anchor_path(f.path(), ANCHOR),
        "0.0.1+contracts-v0.1.30+state-3",
        4153,
        ANCHOR,
        common::block(ANCHOR, false).hash,
        1_100,
        &common::start(),
    )
    .unwrap();
    match state_at(&f.source(), 110, None).unwrap_err() {
        ApiError::NotCovered { block, covered } => assert_eq!((block, covered), (110, vec![])),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_account_that_is_not_registered_at_the_point_is_not_found() {
    let f = Fixture::new(false);
    let source = f.source();
    let err = source
        .account_state(
            AccountId::User(777),
            Point {
                block: 110,
                tx: None,
            },
        )
        .unwrap_err();
    assert!(matches!(err, ApiError::NotFound { .. }), "{err:?}");
    assert!(matches!(
        source.account_state(
            AccountId::User(0),
            Point {
                block: 110,
                tx: None
            }
        ),
        Err(ApiError::BadRequest(_))
    ));
}

#[test]
fn a_page_ends_early_after_the_cold_segment_cap() {
    let f = Fixture::new(false);
    let source = f.source_with(Limits {
        cold_segments_per_request: 1,
        ..Limits::default()
    });
    // Oldest first, 30 transactions: 20 in the first sealed segment, then the second would be a second
    // cold segment for the request.
    let page = source.account_txs(ALICE_USER, oldest(30)).unwrap();
    assert_eq!(page.items.len(), 20);
    assert!(page.partial);
    assert_eq!(page.next.as_deref(), Some("110:2"));
    assert_eq!(source.status().unwrap().cold_loads, 1);

    // Following the cursors reaches everything, once.
    assert_eq!(
        all_pages(&source, ALICE_USER, oldest(30)),
        reversed(alice_all())
    );
    assert_eq!(
        source.status().unwrap().cache.1,
        2,
        "both sealed segments are cached now"
    );
}

#[test]
fn the_cache_stays_inside_its_bytes() {
    let f = Fixture::new(false);
    // What one decoded segment costs here, measured.
    let probe = f.source();
    probe.account_txs(ALICE_USER, oldest(5)).unwrap();
    let (one, held) = probe.status().unwrap().cache;
    assert_eq!(held, 1);

    // A budget for one and a half: reading both keeps one, inside the budget.
    let source = f.source_with(Limits {
        segment_cache_bytes: one + one / 2,
        ..Limits::default()
    });
    assert_eq!(
        all_pages(&source, ALICE_USER, oldest(50)),
        reversed(alice_all())
    );
    let (bytes, held) = source.status().unwrap().cache;
    assert!(
        bytes <= one + one / 2 && held == 1,
        "{bytes} bytes in {held} segments"
    );

    // No budget: nothing is kept, and the answers are the same.
    let none = f.source_with(Limits {
        segment_cache_bytes: 0,
        ..Limits::default()
    });
    assert_eq!(
        all_pages(&none, ALICE_USER, oldest(50)),
        reversed(alice_all())
    );
    assert_eq!(none.status().unwrap().cache, (0, 0));
}

#[test]
fn a_tx_by_hash_checks_all_32_bytes() {
    let f = Fixture::new(true);
    let source = f.source();
    // H1 and H2 share their first 8 bytes, so the index lists both for either.
    let one = source.tx(H1).unwrap();
    assert_eq!(
        (one.block, one.tx_index, one.hash.as_str()),
        (105, 7, format!("{H1:#x}").as_str())
    );
    let two = source.tx(H2).unwrap();
    assert_eq!((two.block, two.tx_index), (106, 7));
    // A third with that prefix is in neither.
    match source.tx(H3).unwrap_err() {
        ApiError::NotFound { covered, .. } => assert_eq!(covered, vec![(S1.0, OPEN.1)]),
        other => panic!("{other:?}"),
    }
    // A hash in the open segment, and one in the second sealed segment.
    assert_eq!(source.tx(tx_hash(123, 0)).unwrap().block, 123);
    assert_eq!(source.tx(tx_hash(115, 2)).unwrap().tx_index, 2);
}

#[test]
fn an_undecodable_log_has_a_null_name_and_its_raw_bytes() {
    let f = Fixture::new(true);
    let source = f.source();
    let tx = source.tx(tx_hash(107, 8)).unwrap();
    let log = &tx.logs[0];
    assert_eq!((log.name, log.fields.as_ref()), (None, None));
    assert_eq!(log.topics, vec![format!("{:#x}", B256::repeat_byte(0x77))]);
    assert_eq!(log.data, "0x");
    let json = serde_json::to_value(log).unwrap();
    assert!(json["name"].is_null() && json["fields"].is_null());
}

#[test]
fn amounts_are_decimal_strings_and_small_numbers_are_numbers() {
    let f = Fixture::new(true);
    let source = f.source();
    let tx = source.tx(tx_hash(109, 9)).unwrap();
    let fields = tx.logs[0].fields.as_ref().unwrap();
    assert_eq!(fields["amount"], serde_json::json!(BIG.to_string()));
    assert_eq!(fields["token"], serde_json::json!(format!("{TOKEN:#x}")));
    assert_eq!(fields["payer"], serde_json::json!(format!("{ALICE:#x}")));
    // A small unsigned field is a JSON number; a struct field is an object named by its components.
    let place = source.tx(tx_hash(109, 11)).unwrap();
    assert_eq!(place.logs[0].name, Some("PlaceOrder"));
    let fields = place.logs[0].fields.as_ref().unwrap();
    assert_eq!(fields["marketId"], serde_json::json!(3));
    assert!(fields["orderParams"].is_object());
    // The state's amounts are strings too.
    let s = state_at(&f.source(), 110, None);
    assert!(
        s.is_err(),
        "the extras fixture has an unregistered depositor, which the reducer refuses"
    );
}

#[test]
fn a_refresh_sees_a_new_block_and_a_request_in_flight_keeps_its_set() {
    let f = Fixture::new(false);
    let source = f.source();
    let pinned = source.view();
    f.append(OPEN.1 + 1);
    source.refresh().unwrap();

    let old = pinned.account_txs(ALICE_USER, newest(1)).unwrap();
    assert_eq!((old.as_of.block, old.items[0].block), (125, 125));
    let new = source.account_txs(ALICE_USER, newest(1)).unwrap();
    assert_eq!((new.as_of.block, new.items[0].block), (126, 126));
    assert_eq!(source.status().unwrap().head, Some(126));
    // The state engine's set moves with it.
    assert!(state_at(&source, 126, None).is_ok());
    assert!(
        pinned
            .account_state(
                ALICE_USER,
                Point {
                    block: 126,
                    tx: None
                }
            )
            .is_err()
    );
}

#[test]
fn a_request_over_its_time_is_a_timeout() {
    let f = Fixture::new(false);
    let source = f.source_with(Limits {
        request_timeout: Duration::ZERO,
        ..Limits::default()
    });
    // The first sealed segment has to be decompressed, which the clock has already passed.
    assert_eq!(
        source.account_txs(ALICE_USER, oldest(5)).unwrap_err(),
        ApiError::Timeout
    );
}

#[test]
fn no_file_is_written() {
    use std::{fs, path::PathBuf};
    fn files(dir: &std::path::Path, out: &mut Vec<(PathBuf, u64, std::time::SystemTime)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            // The index reader's own bookkeeping, which RocksDB keeps in a directory of its own.
            if path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("secondary-"))
            {
                continue;
            }
            let meta = fs::metadata(&path).unwrap();
            if meta.is_dir() {
                files(&path, out);
            } else {
                out.push((path, meta.len(), meta.modified().unwrap()));
            }
        }
    }
    let f = Fixture::new(true);
    let source = f.source();
    let mut before = Vec::new();
    files(f.path(), &mut before);
    before.sort();
    source.account_txs(ALICE_USER, newest(500)).unwrap();
    source.account_txs(ALICE_USER, oldest(500)).unwrap();
    let _ = source.tx(H1);
    let _ = source.tx(H3);
    let _ = source.account_txs(AccountId::Address(CAROL), newest(5));
    let _ = source.account_state(
        AccountId::User(BOB_ID),
        Point {
            block: 100,
            tx: None,
        },
    );
    source.refresh().unwrap();
    source.status().unwrap();
    let mut after = Vec::new();
    files(f.path(), &mut after);
    after.sort();
    assert_eq!(before, after);
}

#[test]
fn the_status_says_what_is_held_and_counts_requests_and_errors() {
    let f = Fixture::new(false);
    let source = f.source();
    source.account_txs(ALICE_USER, newest(2)).unwrap();
    let _ = source.tx(H1);
    let _ = source.account_state(ALICE_USER, Point { block: 5, tx: None });
    let status = source.status().unwrap();
    assert_eq!(status.head, Some(125));
    assert_eq!(status.log, vec![(101, 125)]);
    assert_eq!(status.open, Some(OPEN));
    assert_eq!(status.state, vec![(ANCHOR, 125)]);
    let acct = status.index.iter().find(|t| t.table == "acct").unwrap();
    assert_eq!(acct.ranges, vec![(101, 120)]);
    assert_eq!(status.counts["requests.account_txs"], 1);
    assert_eq!(status.counts["errors.not_found"], 1);
    assert_eq!(status.counts["errors.not_covered"], 1);
}

#[test]
fn work_over_the_permits_is_busy_and_the_permit_comes_back() {
    use std::sync::{Arc, Barrier};

    let f = Fixture::new(false);
    let source = Arc::new(f.source_with(Limits {
        heavy_concurrency: 1,
        ..Limits::default()
    }));
    let barrier = Arc::new(Barrier::new(4));
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let (source, barrier) = (Arc::clone(&source), Arc::clone(&barrier));
            std::thread::spawn(move || {
                barrier.wait();
                (0..60)
                    .map(|i| state_at(&source, 101 + i % 20, None))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut ok = 0;
    for t in threads {
        for result in t.join().unwrap() {
            match result {
                Ok(_) => ok += 1,
                Err(ApiError::Busy) => {}
                Err(other) => panic!("only an answer or busy is allowed: {other:?}"),
            }
        }
    }
    assert!(ok >= 1);
    // Nothing is still holding the one permit.
    assert!(state_at(&source, 110, None).is_ok());
}

#[test]
fn a_held_permit_makes_a_replay_busy_and_a_decompression_wait_until_the_request_times_out() {
    let f = Fixture::new(false);
    let source = f.source_with(Limits {
        heavy_concurrency: 1,
        request_timeout: Duration::from_millis(300),
        ..Limits::default()
    });
    let held = source.try_heavy().unwrap();
    assert!(matches!(source.try_heavy(), Err(ApiError::Busy)));
    // A state replay is refused at once. Block 125 is in the open segment, which no index covers.
    assert_eq!(state_at(&source, 125, None).unwrap_err(), ApiError::Busy);
    // A point the index covers is read, and needs no permit.
    assert!(state_at(&source, 110, None).is_ok());
    // Decompressing a segment (the cache is empty here) waits for a permit, and gives up with the request.
    let began = std::time::Instant::now();
    assert_eq!(
        source.account_txs(ALICE_USER, oldest(5)).unwrap_err(),
        ApiError::Timeout
    );
    assert!(
        began.elapsed() >= Duration::from_millis(250),
        "{:?}",
        began.elapsed()
    );
    drop(held);
    assert!(state_at(&source, 110, None).is_ok());
    assert!(source.account_txs(ALICE_USER, oldest(5)).is_ok());
}

/// Asks `account_txs` of Alice on a thread, while the caller holds every permit for heavy work, so that the request
/// waits for one. The thread passes a barrier first, so it is running, and the request has 200 ms after it to reach its
/// wait. The source counts no waiters, so a host that holds the thread longer than that lets the caller's change
/// come before the request has planned, and the test then passes without having shown the request meet the change: the
/// request is answered either way, and this cannot tell the two apart.
fn request_waiting(
    source: &Arc<Source>,
    q: PageQuery,
) -> JoinHandle<Result<Page<TxOut>, ApiError>> {
    let barrier = Arc::new(Barrier::new(2));
    let waiting = {
        let (source, barrier) = (Arc::clone(source), Arc::clone(&barrier));
        std::thread::spawn(move || {
            barrier.wait();
            source.account_txs(ALICE_USER, q)
        })
    };
    barrier.wait();
    std::thread::sleep(Duration::from_millis(200));
    waiting
}

#[test]
fn a_decompression_that_waits_gets_the_permit_when_it_comes_back() {
    let f = Fixture::new(false);
    let source = std::sync::Arc::new(f.source_with(Limits {
        heavy_concurrency: 1,
        request_timeout: Duration::from_secs(10),
        ..Limits::default()
    }));
    let held = source.try_heavy().unwrap();
    let waiting = request_waiting(&source, oldest(5));
    drop(held);
    assert!(waiting.join().unwrap().is_ok());
}

#[test]
fn a_set_whose_open_segment_sealed_under_it_still_answers() {
    // The writer seals the open segment, which removes its file, between two refreshes: a request on the set
    // opened before that must not fail on the missing file.
    let f = Fixture::new(false);
    let source = f.source();
    f.seal_open();
    build_index(f.path());

    let page = source.account_txs(ALICE_USER, newest(3)).unwrap();
    assert_eq!(ids(&page.items), vec![(125, 2), (125, 0), (124, 2)]);
    assert_eq!(source.tx(tx_hash(123, 0)).unwrap().block, 123);
    assert!(state_at(&source, 124, None).is_ok());
}

#[test]
fn a_set_whose_open_segment_sealed_at_once_still_answers() {
    // The seal comes right after the listing: the set's age does not decide whether it is opened again.
    let f = Fixture::new(false);
    let source = f.source();
    f.seal_open();
    build_index(f.path());

    let page = source.account_txs(ALICE_USER, newest(3)).unwrap();
    assert_eq!(ids(&page.items), vec![(125, 2), (125, 0), (124, 2)]);
}

#[test]
fn a_request_whose_set_was_replaced_by_one_listed_before_the_seal_still_answers() {
    // The request holds the set it started with and waits; a refresh replaces the set in use with another one
    // that lists the open segment; the writer seals it. The request fails on its own set, and the set in use
    // is as stale: it must be listed again, not asked the same question.
    let f = Fixture::new(false);
    let source = std::sync::Arc::new(f.source_with(Limits {
        heavy_concurrency: 1,
        request_timeout: Duration::from_secs(10),
        ..Limits::default()
    }));
    let held = source.try_heavy().unwrap();
    let waiting = request_waiting(&source, oldest(60));
    source.refresh().unwrap();
    f.seal_open();
    build_index(f.path());
    drop(held);
    let page = waiting.join().unwrap().unwrap();
    assert_eq!(ids(&page.items), reversed(alice_all()));
}

#[test]
fn a_request_that_planned_under_coverage_an_index_drop_took_still_answers() {
    // A builder of another version drops the index's tables while a request waits for a permit, and the source
    // is refreshed under it. The request fails its coverage check on its own set, which no seal moved: it is
    // answered from a new set, with what the index lost as gaps.
    let f = Fixture::new(false);
    let source = std::sync::Arc::new(f.source_with(Limits {
        heavy_concurrency: 1,
        request_timeout: Duration::from_secs(10),
        ..Limits::default()
    }));
    let held = source.try_heavy().unwrap();
    let waiting = request_waiting(&source, newest(3));
    let newer = Index::open_versioned(&f.path().join("index"), BUILDER_VERSION + 1).unwrap();
    assert!(newer.drop_stale().unwrap());
    drop(newer);
    source.refresh().unwrap();
    drop(held);
    let page = waiting.join().unwrap().unwrap();
    assert!(!page.gaps.is_empty(), "{:?}", page.covered);
}

#[test]
fn a_request_still_answers_when_the_set_in_use_lists_another_change_but_not_the_seal() {
    // A backfill's segment lands and the source is refreshed while a request waits: the set in use lists other
    // sealed segments than the request's own, yet still names the open file. The writer then seals it. The
    // request must be answered from a set listed after the seal, not from the one in use.
    let f = Fixture::new(false);
    let source = std::sync::Arc::new(f.source_with(Limits {
        heavy_concurrency: 1,
        request_timeout: Duration::from_secs(10),
        ..Limits::default()
    }));
    let held = source.try_heavy().unwrap();
    let waiting = request_waiting(&source, newest(3));
    seal_blocks(f.path(), 91, 100, false);
    source.refresh().unwrap();
    f.seal_open();
    drop(held);
    assert!(waiting.join().unwrap().is_ok());
}

#[test]
fn a_failure_that_is_the_logs_own_is_still_internal() {
    // A segment that cannot be read is the service's failure, not a stale set's: the files did not move, so
    // the error comes back as it is.
    let f = Fixture::new(false);
    let source = f.source();
    let sealed = std::fs::read_dir(f.path().join("segments"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains("101-110"))
        .unwrap();
    let good = std::fs::read(&sealed).unwrap();
    std::fs::write(&sealed, &good[..good.len() / 2]).unwrap();
    assert!(matches!(
        source.account_txs(ALICE_USER, oldest(5)),
        Err(ApiError::Internal(_))
    ));
}

/// The marks listed with a state are those up to the point asked for: a mark made later in the same block
/// is not a reason that this state is inexact.
#[test]
fn the_inexact_list_stops_at_the_point() {
    let f = Fixture::new(false);
    {
        let writer = risex_index::Index::open(&f.path().join("index")).unwrap();
        let mut batch = writer.batch();
        batch.inex(risex_index::InexactMark {
            user: ALICE_ID,
            pos: Pos { block: 105, tx: 2 },
            market: 1,
            reason: Inexact::TakerFlip,
        });
        writer.write(batch, &[]).unwrap();
    }
    let source = f.source();
    let marks = |tx: Option<u32>| {
        source
            .account_state(ALICE_USER, Point { block: 105, tx })
            .unwrap()
            .inexact
            .unwrap()
            .iter()
            .map(|m| (m.block, m.tx))
            .collect::<Vec<_>>()
    };
    assert!(
        marks(Some(0)).is_empty(),
        "the mark is made by a later transaction"
    );
    assert_eq!(marks(Some(2)), vec![(105, 2)]);
    assert_eq!(marks(None), vec![(105, 2)]);
}

/// Each reason the reducer gives is listed under its own name: a mark is never answered as another reason.
#[test]
fn the_inexact_list_names_each_reason() {
    let f = Fixture::new(false);
    {
        let writer = risex_index::Index::open(&f.path().join("index")).unwrap();
        let mut batch = writer.batch();
        for (tx, reason) in [
            Inexact::TakerFlip,
            Inexact::IsolatedMakerCredit,
            Inexact::RestingGap,
        ]
        .into_iter()
        .enumerate()
        {
            batch.inex(risex_index::InexactMark {
                user: ALICE_ID,
                pos: Pos {
                    block: 105,
                    tx: tx as u16,
                },
                market: 1,
                reason,
            });
        }
        writer.write(batch, &[]).unwrap();
    }
    let state = f
        .source()
        .account_state(
            ALICE_USER,
            Point {
                block: 105,
                tx: None,
            },
        )
        .unwrap();
    let names: Vec<_> = state.inexact.unwrap().iter().map(|m| m.reason).collect();
    assert_eq!(
        names,
        ["taker_flip", "isolated_maker_credit", "resting_gap"]
    );
}

/// A reason code that no builder wrote is damage: the state answer is the service's own failure (a 500), not a
/// mark answered as another reason.
#[test]
fn an_inexact_mark_with_a_reason_no_builder_wrote_is_an_internal_error() {
    let f = Fixture::new(false);
    {
        let mut options = rocksdb::Options::default();
        options.create_missing_column_families(true);
        let db =
            rocksdb::DB::open_cf(&options, f.path().join("index"), risex_index::TABLES).unwrap();
        let key = risex_index::keys::inex(ALICE_ID, Pos { block: 105, tx: 2 }, 1, 4);
        db.put_cf(db.cf_handle(Table::Inex.name()).unwrap(), key, [])
            .unwrap();
    }
    let state = f.source().account_state(
        ALICE_USER,
        Point {
            block: 105,
            tx: None,
        },
    );
    assert!(matches!(state, Err(ApiError::Internal(_))), "{state:?}");
}

#[test]
fn the_default_permits_do_not_scale_with_the_cores() {
    // Each permit holds about a gigabyte while it decompresses: the default is a constant, not half the cores.
    assert_eq!(Limits::default().heavy_concurrency, 4);
}

/// The answer without what only the way of getting it changes: how it was reached, and whether `inex` covers it.
fn answer(state: &risex_api::AccountStateOut) -> serde_json::Value {
    let mut json = serde_json::to_value(state).unwrap();
    for key in ["replay", "inexact"] {
        json.as_object_mut().unwrap().remove(key);
    }
    json
}

/// The same log without the history tables: every state is a replay.
fn without_history(f: &Fixture) -> Source {
    risex_index::Index::open(&f.path().join("index"))
        .unwrap()
        .drop_inex()
        .unwrap();
    f.source()
}

#[test]
fn a_stored_answer_equals_the_replayed_answer() {
    let f = Fixture::new(false);
    let stored_source = f.source();
    // Users 9 and 10 by id and by address, and the points of the sealed blocks, in and between transactions.
    let ids = [
        AccountId::User(ALICE_ID),
        AccountId::Address(ALICE),
        AccountId::User(BOB_ID),
        AccountId::Address(BOB),
    ];
    let mut seed = 7u64;
    let mut next = |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) % n
    };
    let points: Vec<(AccountId, Point)> = (0..100)
        .map(|_| {
            let tx = [None, Some(0), Some(1), Some(2), Some(5)][next(5) as usize];
            let block = S1.0 + next(S2.1 - S1.0 + 1);
            (ids[next(4) as usize], Point { block, tx })
        })
        .collect();
    let answers: Vec<_> = points
        .iter()
        .map(|&(id, at)| stored_source.account_state(id, at))
        .collect();
    let replayed = without_history(&f);
    let (mut read, mut replays) = (0, 0);
    for ((id, at), got) in points.iter().zip(&answers) {
        let want = replayed.account_state(*id, *at);
        match (got, &want) {
            (Ok(got), Ok(want)) => {
                assert_eq!(answer(got), answer(want), "{id:?} at {at:?}");
                if got.replay.blocks == 0 {
                    read += 1;
                } else {
                    replays += 1;
                }
            }
            (got, want) => assert_eq!(got, want, "{id:?} at {at:?}"),
        }
    }
    // Most points are read; the ones before an account's first record are replayed, with the same answer.
    assert!(read > replays, "{read} read, {replays} replayed");
}

#[test]
fn a_stored_answer_takes_no_heavy_permit() {
    let f = Fixture::new(false);
    let source = f.source_with(Limits {
        heavy_concurrency: 1,
        ..Limits::default()
    });
    let held = source.try_heavy().unwrap();
    let read = state_at(&source, 110, None).unwrap();
    assert_eq!(
        (read.replay.blocks, stored(&read)),
        (0, wad_after(110, None))
    );
    // The open segment is not indexed: its points replay, and are refused while the permit is out.
    assert_eq!(state_at(&source, 125, None).unwrap_err(), ApiError::Busy);
    drop(held);
    assert!(state_at(&source, 125, None).unwrap().replay.blocks > 0);
}

/// A burst of replays that holds every permit does not turn the answer for a point no range holds into `Busy`: nothing
/// is replayed for it, so it takes no permit, whichever way the range's end is told (before the anchor, past the head,
/// at a stop, a transaction of an anchor block).
#[test]
fn a_point_no_range_holds_is_not_covered_while_every_heavy_permit_is_held() {
    let f = Fixture::new(false);
    let source = f.source_with(Limits {
        heavy_concurrency: 1,
        ..Limits::default()
    });
    let held = source.try_heavy().unwrap();
    let not_covered = |source: &Source, asked, tx| match state_at(source, asked, tx).unwrap_err() {
        ApiError::NotCovered { block, covered } => (block, covered),
        other => panic!("block {asked}: {other:?}"),
    };
    let covered = vec![(ANCHOR, OPEN.1)];
    assert_eq!(
        not_covered(&source, ANCHOR - 1, None),
        (ANCHOR - 1, covered.clone())
    );
    assert_eq!(
        not_covered(&source, 130, None),
        (OPEN.1 + 1, covered.clone())
    );
    // A transaction of an anchor block has no state: only the state at its end exists.
    assert_eq!(not_covered(&source, ANCHOR, Some(0)), (ANCHOR, covered));
    // A block a range holds that only a replay answers is refused while the permit is out.
    assert_eq!(state_at(&source, 125, None).unwrap_err(), ApiError::Busy);
    rise_history::record_stop(f.path(), 115, "a reducer error").unwrap();
    source.refresh().unwrap();
    assert_eq!(not_covered(&source, 118, None), (118, vec![(ANCHOR, 114)]));
    drop(held);
    assert!(state_at(&source, 114, None).is_ok());
}

#[test]
fn a_bookless_market_falls_back_to_replay() {
    // A market with no book is a leg of every account in a view, which a stored record does not follow.
    let dir = tempfile::tempdir().unwrap();
    seal_blocks(dir.path(), S1.0, S1.1, false);
    let mut state = common::start();
    state.set_market(
        1,
        risex_state::state::Market {
            step_size: 1_000_000_000_000_000,
            step_price: 100_000_000_000_000_000,
            max_leverage: 20,
            maintenance_margin_factor: alloy::primitives::U256::from(75u128 * 10u128.pow(18)),
            quote_token: TOKEN,
            open_interest: 0,
            funding: risex_state::state::Funding::default(),
        },
    );
    let path = dir.path().join("start.snap");
    let b = common::block(ANCHOR, false);
    rise_store::write(
        &path,
        &risex_state::reducer_version(),
        4153,
        ANCHOR,
        b.hash,
        b.timestamp,
        &state,
    )
    .unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(dir.path(), &path).unwrap();
    build_index(dir.path());
    let source = Source::open(dir.path(), Limits::default()).unwrap();
    let s = state_at(&source, 105, None).unwrap();
    assert_eq!((s.replay.from, s.replay.blocks), (ANCHOR, 5));
    // Alice has the market as a leg, without a book.
    assert_eq!(s.view["markets"].as_array().unwrap().len(), 1);
}

#[test]
fn an_account_without_a_stored_record_falls_back_to_replay() {
    let f = Fixture::new(false);
    let source = f.source();
    let at = |block| Point { block, tx: None };
    // Bob holds nothing before block 105: no record, so the replay gives his empty view.
    let early = source
        .account_state(AccountId::User(BOB_ID), at(102))
        .unwrap();
    assert_eq!((early.replay.from, early.replay.blocks), (ANCHOR, 2));
    assert_eq!(stored(&early), "0");
    assert!(early.view["markets"].as_array().unwrap().is_empty());
    // After his first deposit he has one.
    let later = source
        .account_state(AccountId::User(BOB_ID), at(105))
        .unwrap();
    assert_eq!(later.replay.blocks, 0);
    // An address nobody registered is the replay's 404, with the replay's text.
    let stored_err = source
        .account_state(AccountId::Address(CAROL), at(110))
        .unwrap_err();
    let replayed_err = without_history(&f)
        .account_state(AccountId::Address(CAROL), at(110))
        .unwrap_err();
    assert!(
        matches!(stored_err, ApiError::NotFound { .. }),
        "{stored_err:?}"
    );
    assert_eq!(stored_err, replayed_err);
}

#[test]
fn a_new_anchor_inside_covered_blocks_is_replayed_until_the_index_is_built_again() {
    let f = Fixture::new(false);
    // An anchor at block 105, which the index (replayed from block 100) has not been rebuilt for.
    let path = f.path().join("mid.snap");
    let b = common::block(105, false);
    rise_store::write(
        &path,
        &risex_state::reducer_version(),
        4153,
        105,
        b.hash,
        b.timestamp,
        &common::start(),
    )
    .unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(f.path(), &path).unwrap();
    let source = f.source();
    // The values stored for block 110 were made by the replay from block 100, not from this anchor.
    assert!(state_at(&source, 110, None).unwrap().replay.blocks > 0);
    build_index(f.path());
    let source = f.source();
    assert_eq!(state_at(&source, 110, None).unwrap().replay.blocks, 0);
}

/// `null` where the state does not follow spot; from an anchor that does, each token or `[]`, the same read or replayed.
#[test]
fn an_answer_lists_spot_only_where_the_state_follows_it() {
    let f = Fixture::new(false);
    let mut spot = risex_state::spot::Spot::new([(common::TOKEN, 6)]);
    spot.set_balance(common::TOKEN, ALICE_ID, I256::try_from(7).unwrap());
    let mut state = common::start();
    state.set_spot(Some(spot));
    let path = f.path().join("mid.snap");
    let b = common::block(105, false);
    let version = risex_state::reducer_version();
    rise_store::write(&path, &version, 4153, 105, b.hash, b.timestamp, &state).unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(f.path(), &path).unwrap();
    build_index(f.path());

    let alice = serde_json::json!([{
        "token": format!("{:#x}", common::TOKEN),
        "stored": "7", "balance": "7", "locked": "0", "available": "7",
    }]);
    let expected = [
        (ALICE_ID, 104, serde_json::Value::Null),
        // Two blocks: a second replay to one block starts from the state the first kept there, and applies none.
        (ALICE_ID, 108, alice),
        (BOB_ID, 110, serde_json::json!([])),
    ];
    let read = |source: &Source| {
        expected.clone().map(|(user, block, _)| {
            let at = Point { block, tx: None };
            let out = source.account_state(AccountId::User(user), at).unwrap();
            (out.replay.blocks == 0, out.view["spot"].clone())
        })
    };
    let want = |stored| expected.clone().map(|(_, _, spot)| (stored, spot));
    assert_eq!(read(&f.source()), want(true));
    assert_eq!(read(&without_history(&f)), want(false));
}
