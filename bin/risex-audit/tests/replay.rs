//! Comparing a mirrored book with the one imported from storage, and what replay carries between
//! transactions.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use std::path::Path as FsPath;

use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData, U256, aliases::I192},
    sol_types::SolEvent,
};
use common::{LAYOUT_JSON, MAINNET_TOML, ROOTS_TOML};
use risex_abi::{RisexEvents as E, ValueUpdate};
use risex_audit::{
    collect::PrestateDiff,
    ctx::{ChainArgs, VerifyCtx},
    diff::{BookDiff, GapDiff, diff_books, diff_gaps},
    replay::{ReplayArgs, ReplayTotals, run},
    verify::{Carried, PreState, TxVerdict, verify_tx},
};
use risex_config::Emitters;
use risex_layout::layout::Layout;
use risex_layout::roots::Roots;
use risex_state::{
    book::{Book, Level, Order, Segment},
    gaps::Gaps,
    ids::RestingOrderId,
};

const A: RestingOrderId = RestingOrderId(3);
const B: RestingOrderId = RestingOrderId(5);
const M: u16 = 7;

fn order(queued: u32, tick: u32, seq_id: u16) -> Order {
    Order {
        size_steps: queued,
        filled_steps: 0,
        claimed: 0,
        fee_ppm: 10,
        tick,
        seq_id,
        reduce_only: false,
    }
}

/// A at tick 100 with one pending segment, B at tick 200.
fn book(change: impl FnOnce(&mut Level, &mut Order)) -> Book {
    let mut level = Level {
        entries: vec![A.0],
        claimable: 6,
        segments: [Segment {
            size_steps: 6,
            match_seq: 4,
            funding: -9,
            taker_fee_ppm: Some(300),
        }]
        .into(),
        ..Level::default()
    };
    let mut a = order(8, 100, 1);
    change(&mut level, &mut a);
    let mut book = Book::new(1, 1, 4);
    book.seed_level(100, level, &[(A, a)]).unwrap();
    let other = Level {
        entries: vec![B.0],
        ..Level::default()
    };
    book.seed_level(200, other, &[(B, order(2, 200, 1))])
        .unwrap();
    book
}

fn unchanged() -> Book {
    book(|_, _| {})
}

fn diff(field: &'static str, order: Option<&str>, mirrored: &str, storage: &str) -> BookDiff {
    BookDiff {
        market: M,
        tick: 100,
        order: order.map(str::to_owned),
        field,
        mirrored: mirrored.to_owned(),
        storage: storage.to_owned(),
    }
}

#[test]
fn equal_books_have_no_diff() {
    assert_eq!(diff_books(M, &unchanged(), &unchanged()), []);
}

#[test]
fn diff_names_the_level_field() {
    let mirrored = book(|level, _| level.claimable = 7);
    assert_eq!(
        diff_books(M, &mirrored, &unchanged()),
        [diff("totalClaimableSteps", None, "7", "6")]
    );
    let mirrored = book(|level, _| {
        level.settled = 1;
        level.segment_offset = 2;
    });
    assert_eq!(
        diff_books(M, &mirrored, &unchanged()),
        [
            diff("totalSettledSteps", None, "1", "0"),
            diff("segmentOffset", None, "2", "0")
        ]
    );
}

#[test]
fn diff_names_an_order_field() {
    let mirrored = book(|_, a| a.claimed = 3);
    assert_eq!(
        diff_books(M, &mirrored, &unchanged()),
        [diff("claimedSteps", Some("0x3"), "3", "0")]
    );
}

#[test]
fn diff_names_a_missing_order_and_a_missing_level() {
    // The mirror lost the level at tick 200 and, with it, order B.
    let mut mirrored = unchanged();
    mirrored.cancel(B).unwrap();
    let missing = |field, order: Option<&str>| BookDiff {
        tick: 200,
        ..diff(field, order, "absent", "present")
    };
    assert_eq!(
        diff_books(M, &mirrored, &unchanged()),
        [missing("level", None), missing("order", Some("0x5"))]
    );
    // And the other way round.
    let found = diff_books(M, &unchanged(), &mirrored);
    assert_eq!(found.len(), 2);
    assert!(
        found
            .iter()
            .all(|d| d.mirrored == "present" && d.storage == "absent")
    );
}

#[test]
fn diff_names_the_entries() {
    // The mirror has a trailing tombstone storage trimmed.
    let mirrored = book(|level, _| level.entries.push(0));
    assert_eq!(
        diff_books(M, &mirrored, &unchanged()),
        [diff("orderIds.length", None, "2", "1")]
    );
}

#[test]
fn diff_ignores_nothing() {
    let mirrored = book(|level, _| level.segments[0].taker_fee_ppm = None);
    assert_eq!(
        diff_books(M, &mirrored, &unchanged()),
        [diff(
            "segment.takerFeeBps",
            Some("segment 0"),
            "None",
            "Some(300)"
        )]
    );
    let mirrored = book(|level, _| level.segments[0].funding = -8);
    assert_eq!(
        diff_books(M, &mirrored, &unchanged()),
        [diff(
            "segment.fundingSnapshotX128",
            Some("segment 0"),
            "-8",
            "-9"
        )]
    );
    // Grid and match sequence are compared too, under tick 0.
    let found = diff_books(M, &Book::new(1, 2, 5), &Book::new(1, 1, 4));
    let fields: Vec<_> = found.iter().map(|d| (d.tick, d.field)).collect();
    assert_eq!(fields, [(0, "config.stepPrice"), (0, "nextMatchSeq")]);
}

// What replay carries.

const INDEX: B256 = B256::repeat_byte(1);
const MARK: B256 = B256::repeat_byte(2);
const NS: u64 = 1_000_000_000;

fn e18(n: u64) -> U256 {
    U256::from(n) * U256::from(10u64.pow(18))
}

/// Applies one synthetic transaction of `logs` at block time 1000, with nothing in its pre-state.
fn apply(logs: &[Log], carried: &mut Carried) -> TxVerdict {
    let emitters = Emitters::load(FsPath::new(MAINNET_TOML)).unwrap();
    let tokens = emitters.token_decimals();
    let roots = Roots::load(FsPath::new(ROOTS_TOML)).unwrap();
    let layout = Layout::load(FsPath::new(LAYOUT_JSON)).unwrap();
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    verify_tx(
        B256::ZERO,
        "synthetic",
        logs,
        &PreState::default(),
        &PrestateDiff::default(),
        &[],
        &ctx,
        carried,
        1000,
    )
}

fn emitter(name: &str) -> Address {
    Emitters::load(FsPath::new(MAINNET_TOML))
        .unwrap()
        .address(name)
        .unwrap()
}
fn log(from: &str, event: &impl SolEvent) -> Log {
    Log {
        address: emitter(from),
        data: event.encode_log_data(),
    }
}
fn stork(id: B256, price: u64) -> Log {
    let event = ValueUpdate {
        id,
        timestampNs: 900 * NS,
        quantizedValue: I192::try_from(i128::from(price) * 10i128.pow(18)).unwrap(),
    };
    log("stork", &event)
}
fn oracle_data(mark: U256) -> Log {
    let event = E::OracleData {
        marketId: M,
        markPrice: mark,
        indexPrice: e18(100),
    };
    log("oracle", &event)
}

/// Market `M` bound to two feeds with no observation yet, as an import would leave it.
fn bound() -> Carried {
    let mut carried = Carried::default();
    let market = carried.oracle.market_mut(M);
    market.index_feed = Some(INDEX);
    market.mark_feed = Some(MARK);
    carried.oracle.feed_mut(INDEX);
    carried.oracle.feed_mut(MARK);
    carried
}

#[test]
fn carried_oracle_survives_between_transactions() {
    let mut carried = bound();
    let first = apply(&[stork(INDEX, 100), stork(MARK, 100)], &mut carried);
    assert!(
        first.error.is_none() && first.mark_errors.is_empty(),
        "{first:?}"
    );
    assert_eq!(carried.oracle.prices(M, 1000).unwrap().mark, e18(100));

    // The second transaction's checkpoint is checked against what the first one left.
    let second = apply(&[oracle_data(e18(100))], &mut carried);
    assert!(
        second.error.is_none() && second.mark_errors.is_empty(),
        "{second:?}"
    );
    assert_eq!(
        (second.oracle_checkpoints, second.oracle_checkpoints_ignored),
        (1, 0)
    );
}

/// A known event of a tracked contract with its data cut short is an error of the transaction, and the
/// books it names are dropped, not a log that is silently skipped as undecodable.
#[test]
fn a_malformed_known_event_is_an_error() {
    let mut carried = bound();
    carried.books.insert(M, unchanged());
    let mut cut = oracle_data(e18(100));
    cut.data = LogData::new_unchecked(cut.data.topics().to_vec(), Bytes::from_static(&[1]));
    let v = apply(&[cut], &mut carried);
    assert!(
        v.error.as_deref().is_some_and(|e| e.contains("malformed")),
        "{v:?}"
    );
}

#[test]
fn a_checkpoint_of_an_unseeded_market_is_counted_apart() {
    // Nothing was imported for the market: its `OracleData` is not a comparison and must not count as one.
    let mut carried = Carried::default();
    let v = apply(&[oracle_data(e18(100))], &mut carried);
    assert!(v.error.is_none() && v.mark_errors.is_empty(), "{v:?}");
    assert_eq!((v.oracle_checkpoints, v.oracle_checkpoints_ignored), (0, 1));
}

#[test]
fn mark_checkpoint_error_does_not_drop_the_oracle() {
    let mut carried = bound();
    apply(&[stork(INDEX, 100), stork(MARK, 100)], &mut carried);
    carried.books.insert(M, unchanged());

    // A wrong checkpoint is reported, and the events after it in the transaction are still applied.
    let impact = E::PerpsImpactPricesUpdated {
        marketId: M,
        impactBidPrice: e18(99),
        impactAskPrice: e18(101),
    };
    let wrong = e18(100) + U256::from(1);
    let v = apply(&[oracle_data(wrong), log("oracle", &impact)], &mut carried);
    assert!(v.error.is_none(), "{:?}", v.error);
    let [error] = v.mark_errors.as_slice() else {
        panic!("{:?}", v.mark_errors)
    };
    assert!(error.contains("mark of market 7"), "{error}");
    assert_eq!(v.oracle_checkpoints, 1);
    let market = carried.oracle.market(M).unwrap();
    assert_eq!((market.impact_bid, market.impact_ask), (e18(99), e18(101)));
    assert_eq!(carried.oracle.prices(M, 1000).unwrap().mark, e18(100));
    assert!(carried.books.contains_key(&M));
}

#[test]
fn gap_diff_reports_a_differing_side() {
    let mut carried = Carried::default();
    carried.gaps.set_complete(M);
    carried.gaps.seed(M, 1, Gaps { bid: 5, ask: 7 });
    carried.gaps.seed(M, 2, Gaps { bid: 1, ask: 0 });
    carried.gaps.seed(M, 5, Gaps { bid: 3, ask: 3 });
    carried.gaps.set_unknown(M, 3);
    // Another market's entries are not this market's.
    carried.gaps.seed(M + 1, 1, Gaps { bid: 9, ask: 9 });
    let stored = [
        (1, Gaps { bid: 5, ask: 8 }), // the ask differs
        (3, Gaps { bid: 9, ask: 9 }), // unknown to the mirror: not a difference
        (4, Gaps { bid: 2, ask: 2 }), // the mirror holds zero
        (5, Gaps { bid: 3, ask: 3 }), // equal
    ];
    let diff = |user, mirrored: (u128, u128), stored: (u128, u128)| GapDiff {
        market: M,
        user,
        mirrored,
        stored,
    };
    assert_eq!(
        diff_gaps(M, &carried.gaps, &stored),
        [
            diff(1, (5, 7), (5, 8)),
            diff(2, (1, 0), (0, 0)), // storage holds zero
            diff(4, (0, 0), (2, 2)),
        ]
    );
}

// The command's exit code: `ReplayTotals::failed`.

/// Two listed markets, both books held to the end, nothing wrong.
fn clean_totals() -> ReplayTotals {
    ReplayTotals {
        markets: 2,
        books_held: 2,
        margin_compared: 1,
        ..ReplayTotals::default()
    }
}

#[test]
fn replay_with_nothing_wrong_passes() {
    assert!(!clean_totals().failed());
}

#[test]
fn replay_fails_on_each_kind_of_finding() {
    let one = |set: fn(&mut ReplayTotals)| {
        let mut totals = clean_totals();
        set(&mut totals);
        totals.failed()
    };
    assert!(one(|t| t.mismatching = 1), "mismatch");
    assert!(one(|t| t.errors = 1), "reducer error");
    assert!(one(|t| t.book_errors = 1), "book error");
    assert!(one(|t| t.mark_errors = 1), "mark error");
    assert!(one(|t| t.book_diffs = 1), "book field");
    assert!(one(|t| t.gap_diffs = 1), "gap");
    assert!(one(|t| t.oracle_diffs = 1), "oracle field");
    assert!(one(|t| t.mark_differing = 1), "end-of-window mark");
    assert!(one(|t| t.margin_differing = 1), "margin");
    assert!(one(|t| t.projection_differing = 1), "projection");
}

#[test]
fn replay_fails_when_no_account_was_compared() {
    let totals = ReplayTotals {
        margin_compared: 0,
        ..clean_totals()
    };
    assert!(totals.failed());
}

#[test]
fn replay_fails_when_a_listed_book_was_not_held_to_the_end() {
    let totals = ReplayTotals {
        books_held: 1,
        ..clean_totals()
    };
    assert!(totals.failed());
}

/// A window over chain files that are not there and a node that is never reached: the checks of the window come
/// first, or a test would fail on the missing file instead.
fn window(from: u64, to: u64, dir: &FsPath) -> ReplayArgs {
    ReplayArgs {
        chain: ChainArgs {
            config: dir.join("missing.toml"),
            roots: dir.join("missing-roots.toml"),
            layout: dir.join("missing-layout.json"),
            rpc: "http://127.0.0.1:1".parse().unwrap(),
        },
        versions: dir.join("missing-versions.toml"),
        dir: dir.join("recorded"),
        from,
        to,
        markets: vec![1],
        out: dir.join("out"),
    }
}

/// The start state is read at the block before `--from`, so `--from 0` panicked on the subtraction.
#[tokio::test]
async fn a_window_from_block_zero_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let error = run(window(0, 10, dir.path())).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "--from must be at least 1: the window starts from the state at the block before it"
    );
    assert!(!dir.path().join("out").exists());
}

/// A `--to` below `--from` replayed nothing and failed on the end comparison, after the start state was imported.
#[tokio::test]
async fn a_window_that_ends_before_it_starts_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let error = run(window(10, 9, dir.path())).await.unwrap_err();
    assert_eq!(error.to_string(), "--from 10 is after --to 9");
    assert!(!dir.path().join("out").exists());
}

/// A block missing from `--dir` is found before the start state is imported: the node is never reached here, so an
/// import first would fail on that instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_block_missing_from_the_window_is_found_before_the_imports() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("recorded")).unwrap();
    let args = ReplayArgs {
        chain: ChainArgs {
            config: MAINNET_TOML.into(),
            roots: ROOTS_TOML.into(),
            layout: LAYOUT_JSON.into(),
            rpc: "http://127.0.0.1:1".parse().unwrap(),
        },
        versions: "../../config/versions.toml".into(),
        ..window(5, 6, dir.path())
    };
    let said = format!("{:#}", run(args).await.unwrap_err());
    assert!(said.contains("reading a recorded block"), "{said}");
}
