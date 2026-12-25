//! The positions the reducer could not make exact, indexed from the replay of the log.

mod common;

use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use alloy::{
    primitives::{Address, B256, Log, U256, Uint, address},
    sol_types::SolEvent,
};
use common::build;
use rise_history::{add_anchor, record_stop};
use rise_log::{LoggedBlock, Meta, OpenSegment, Reader, write_segment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::PlaceOrder;
use risex_dapp::Risex;
use risex_index::{
    Index, IndexError, InexactMark, Pos, Table,
    build::{BuildReport, index_pass},
};
use risex_state::{
    book::Book,
    reduce::Inexact,
    state::{Contracts, Funding, Market, State},
};

const PM: Address = address!("00000000000000000000000000000000000000a1");
const OM: Address = address!("00000000000000000000000000000000000000a2");
const USDC: Address = address!("00000000000000000000000000000000000000c0");
const M: u16 = 1;

fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![OM],
    }
}

/// One market with a book and no oracle, users 7 and 9: a resting placement is reported inexact.
fn state() -> State {
    let mut s = State::new(Contracts {
        perps_manager: PM,
        orders_manager: OM,
        collateral_manager: address!("00000000000000000000000000000000000000a3"),
        collateral_limit_keeper: address!("00000000000000000000000000000000000000a9"),
        fee_manager: address!("00000000000000000000000000000000000000a4"),
        funding: address!("00000000000000000000000000000000000000a5"),
        account_registry: address!("00000000000000000000000000000000000000a6"),
        oracle: address!("00000000000000000000000000000000000000a7"),
        stork: address!("00000000000000000000000000000000000000a8"),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    s.set_market(
        M,
        Market {
            step_size: 1_000_000_000_000_000,
            step_price: 10_000_000_000_000,
            max_leverage: 20,
            maintenance_margin_factor: U256::ZERO,
            quote_token: USDC,
            open_interest: 0,
            funding: Funding::default(),
        },
    );
    s.set_book(M, Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0));
    s.register(Address::repeat_byte(7), 7);
    s.register(Address::repeat_byte(9), 9);
    s.set_token_decimals(USDC, 6);
    s
}

fn place(owner: u32) -> Log {
    let id = (u64::from(owner) << 2) | 1;
    let mut e = PlaceOrder {
        protocol: PM,
        marketId: M,
        orderId: Uint::from(id),
        ..Default::default()
    };
    e.orderParams.sizeSteps = 2;
    e.orderParams.priceTicks = Uint::from(103 * 100_000u32);
    Log {
        address: OM,
        data: e.encode_log_data(),
    }
}

/// Block `number`; a resting placement of `owner` in its transaction 4 when given.
fn block(number: u64, owner: Option<u32>) -> Block {
    Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: owner
            .map(|o| TxLogs {
                tx_index: 4,
                tx_hash: B256::repeat_byte(0x40),
                from: Address::repeat_byte(1),
                first_log_index: 0,
                logs: vec![place(o)],
            })
            .into_iter()
            .collect(),
    }
}

/// Seals blocks `first..=last` as one segment; the placements are those of `owners`. Written in one go: an
/// open segment syncs at every block, which a test of thousands of blocks cannot wait for.
fn segment(dir: &Path, first: u64, last: u64, owners: &[(u64, u32)]) {
    let blocks: Vec<_> = (first..=last)
        .map(|n| {
            let owner = owners.iter().find(|o| o.0 == n).map(|o| o.1);
            LoggedBlock::from_block(&block(n, owner), &meta().tracked)
        })
        .collect();
    write_segment(dir, &meta(), &blocks, 3).expect("segment");
}

fn anchor(dir: &Path, at: u64) {
    let path = dir.join(format!("start-{at}.snap"));
    let b = block(at, None);
    rise_store::write(
        &path,
        &risex_state::reducer_version(),
        4153,
        at,
        b.hash,
        b.timestamp,
        &state(),
    )
    .expect("snapshot");
    add_anchor::<Risex>(dir, &path).expect("anchor");
}

fn run(dir: &Path) -> BuildReport {
    build(dir, &AtomicBool::new(false)).expect("build")
}

fn reader(dir: &Path) -> Index {
    Index::open_read_only(&dir.join("index")).expect("reader")
}

const fn mark(user: u32, block: u32) -> InexactMark {
    InexactMark {
        user,
        pos: Pos { block, tx: 4 },
        market: M,
        reason: Inexact::RestingGap,
    }
}

#[test]
fn inex_is_written_only_inside_state_ranges() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Blocks 90 to 100 have events and no state; the anchor is block 100.
    segment(dir.path(), 90, 100, &[(95, 7)]);
    segment(dir.path(), 101, 110, &[(103, 7), (107, 9)]);
    anchor(dir.path(), 100);
    let report = run(dir.path());
    assert_eq!((report.inexact_blocks, report.inexact), (10, 2));

    let index = reader(dir.path());
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        vec![(101, 110)]
    );
    assert_eq!(
        index.inexact(7, 101, 110).expect("user 7"),
        vec![mark(7, 103)]
    );
    assert_eq!(
        index.inexact(9, 101, 110).expect("user 9"),
        vec![mark(9, 107)]
    );
    // The placement of block 95 is before the anchor: nothing is said about it.
    assert!(matches!(
        index.inexact(7, 90, 110),
        Err(IndexError::NotCovered {
            table: Table::Inex,
            block: 90
        })
    ));
}

/// Each reason is stored under the byte a store written before this test already holds, and reads back as it was
/// written.
#[test]
fn every_reason_keeps_its_byte_and_reads_back_as_written() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = Index::open(dir.path()).expect("index");
    let reasons = [
        Inexact::TakerFlip,
        Inexact::IsolatedMakerCredit,
        Inexact::RestingGap,
    ];
    let marks: Vec<_> = reasons
        .iter()
        .zip(1..)
        .map(|(&reason, block)| InexactMark {
            reason,
            ..mark(7, block)
        })
        .collect();
    let mut batch = index.batch();
    for &m in &marks {
        batch.inex(m);
    }
    index.write(batch, &[(Table::Inex, 1, 3)]).expect("write");
    let mut bytes = Vec::new();
    index
        .visit("inex", |k, _| bytes.push(k[12]))
        .expect("visit");
    assert_eq!(bytes, [1, 2, 3]);
    assert_eq!(index.inexact(7, 1, 3).expect("read"), marks);
}

#[test]
fn inex_coverage_stops_at_a_stop() {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 110, &[(103, 7), (107, 9)]);
    anchor(dir.path(), 100);
    // State ended at block 106: a replay of the log would stop there.
    record_stop(dir.path(), 106, "a reducer error").expect("stop");
    run(dir.path());
    let index = reader(dir.path());
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        vec![(101, 105)]
    );
    assert_eq!(
        index.inexact(7, 101, 105).expect("user 7"),
        vec![mark(7, 103)]
    );
    assert!(matches!(
        index.inexact(9, 101, 110),
        Err(IndexError::NotCovered { block: 106, .. })
    ));
}

#[test]
fn inex_resumes_after_what_it_covered_and_a_second_run_does_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 105, &[(103, 7)]);
    anchor(dir.path(), 100);
    assert_eq!(run(dir.path()).inexact_blocks, 5);
    assert_eq!(
        run(dir.path()).inexact_blocks,
        0,
        "nothing new: nothing replayed"
    );

    segment(dir.path(), 106, 110, &[(107, 9)]);
    let report = run(dir.path());
    assert_eq!(
        (report.inexact_blocks, report.inexact),
        (5, 1),
        "only the blocks past the coverage are replayed"
    );
    let index = reader(dir.path());
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        vec![(101, 110)]
    );
    assert_eq!(
        index.inexact(9, 101, 110).expect("user 9"),
        vec![mark(9, 107)]
    );
}

#[test]
fn a_log_without_an_anchor_has_no_inex_and_builds_the_rest() {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 105, &[(103, 7)]);
    let report = run(dir.path());
    assert_eq!(report.blocks, 5);
    assert!(
        reader(dir.path())
            .coverage(Table::Inex)
            .expect("coverage")
            .is_empty()
    );
}

#[test]
fn a_new_builder_version_drops_the_inexact_marks_too() {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 105, &[(103, 7)]);
    anchor(dir.path(), 100);
    run(dir.path());
    let mut reader = reader(dir.path());
    assert_eq!(reader.inexact(7, 101, 105).expect("marks").len(), 1);

    let newer = Index::open_versioned(&dir.path().join("index"), risex_index::BUILDER_VERSION + 1)
        .expect("open");
    assert!(newer.drop_stale().expect("drop"));
    reader.refresh().expect("refresh");
    assert!(matches!(
        reader.inexact(7, 101, 105),
        Err(IndexError::NotCovered {
            table: Table::Inex,
            ..
        })
    ));
}

#[test]
fn inex_coverage_is_dropped_when_an_anchor_arrives_inside_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 110, &[(103, 7), (107, 9)]);
    anchor(dir.path(), 100);
    run(dir.path());
    assert_eq!(
        reader(dir.path()).coverage(Table::Inex).expect("coverage"),
        vec![(101, 110)]
    );

    // An anchor at block 105: blocks 106 on now start from the imported state, not from block 100's.
    anchor(dir.path(), 105);
    let report = run(dir.path());
    assert_eq!(
        report.inexact_blocks, 9,
        "everything is replayed from the anchors that stand now"
    );
    let index = reader(dir.path());
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        vec![(101, 104), (106, 110)]
    );
    assert_eq!(
        index.inexact(7, 101, 104).expect("user 7"),
        vec![mark(7, 103)]
    );
}

/// A log of three segments, 101-110, 111-120 and 121-125, with anchors at 100 and at `second`, indexed once.
fn two_anchors_over_three_segments(second: u64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 110, &[(103, 7)]);
    segment(dir.path(), 111, 120, &[(113, 8)]);
    segment(dir.path(), 121, 125, &[(123, 9)]);
    anchor(dir.path(), 100);
    anchor(dir.path(), second);
    run(dir.path());
    dir
}

/// Section 19 of `docs/operations.md`: a hole inside what `inex` covers drops the whole index, and the replay takes in
/// the range of an earlier anchor as well as the part from the hole's anchor to the hole.
#[test]
fn a_hole_drops_inex_whole_and_replays_an_earlier_anchors_range_too() {
    let dir = two_anchors_over_three_segments(105);
    assert_eq!(
        reader(dir.path()).coverage(Table::Inex).expect("coverage"),
        vec![(101, 104), (106, 125)]
    );

    std::fs::remove_file(dir.path().join("segments/111-120.rxl")).expect("move out");
    let report = run(dir.path());
    // 101-104 are the range of the anchor at 100, which holds no hole; 106-110 run from the anchor at 105 to the hole.
    assert_eq!(report.inexact_blocks, 9, "4 + 5, not the 5 up to the hole");
    assert_eq!(
        reader(dir.path()).coverage(Table::Inex).expect("coverage"),
        vec![(101, 104), (106, 110)]
    );
}

/// Section 19: with a later anchor the first replay takes in that anchor's range at once, and after the hole is filled
/// the second replay ends at that anchor, not at the head.
#[test]
fn a_hole_before_a_later_anchor_replays_its_range_at_once_and_the_second_replay_ends_at_it() {
    let dir = two_anchors_over_three_segments(122);
    assert_eq!(
        reader(dir.path()).coverage(Table::Inex).expect("coverage"),
        vec![(101, 121), (123, 125)]
    );

    let file = dir.path().join("segments/111-120.rxl");
    let bytes = std::fs::read(&file).expect("read");
    std::fs::remove_file(&file).expect("move out");
    let report = run(dir.path());
    assert_eq!(report.inexact_blocks, 13, "101-110, and 123-125 at once");
    assert_eq!(
        reader(dir.path()).coverage(Table::Inex).expect("coverage"),
        vec![(101, 110), (123, 125)]
    );

    std::fs::write(&file, bytes).expect("written back");
    let report = run(dir.path());
    assert_eq!(
        report.inexact_blocks, 11,
        "111-121: up to the anchor at 122"
    );
    assert_eq!(
        reader(dir.path()).coverage(Table::Inex).expect("coverage"),
        vec![(101, 121), (123, 125)]
    );
}

#[test]
fn an_unreadable_anchor_does_not_stop_the_other_tables() {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 105, &[(103, 7)]);
    std::fs::create_dir_all(dir.path().join("anchors")).expect("anchors");
    std::fs::write(
        dir.path().join("anchors").join("100.snap"),
        b"not a snapshot",
    )
    .expect("write");
    let report = build(dir.path(), &AtomicBool::new(false)).expect("the build goes on");
    assert_eq!(report.blocks, 5);
    let index = reader(dir.path());
    assert_eq!(
        index.coverage(Table::Acct).expect("coverage"),
        vec![(101, 105)]
    );
    assert!(index.coverage(Table::Inex).expect("coverage").is_empty());
}

/// An anchor of the log's blocks `at` that another state revision wrote, kept under its block by hand: `add_anchor`
/// refuses it, as a log that outlived a release holds one.
fn anchor_of_another_revision(dir: &Path, at: u64) {
    let b = block(at, None);
    rise_store::write(
        &rise_history::anchor_path(dir, at),
        "0.0.1+contracts-v0.1.30+state-3",
        4153,
        at,
        b.hash,
        b.timestamp,
        &state(),
    )
    .expect("anchor");
}

/// The range of an anchor this build cannot read has no state to replay from, and the builder cannot change that:
/// it goes on to the ranges after it, whose marks are the same whether or not an older range is there.
#[test]
fn a_range_whose_anchor_another_reducer_wrote_is_set_aside_and_the_next_one_is_built() {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 110, &[(103, 7)]);
    segment(dir.path(), 121, 130, &[(125, 9)]);
    anchor_of_another_revision(dir.path(), 100);
    anchor(dir.path(), 120);
    let report = run(dir.path());
    assert_eq!((report.inexact_blocks, report.inexact), (10, 1));

    let index = reader(dir.path());
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        vec![(121, 130)]
    );
    assert_eq!(
        index.inexact(9, 121, 130).expect("user 9"),
        vec![mark(9, 125)]
    );
    // The event index does not wait for state: both segments are in it.
    assert_eq!(
        index.coverage(Table::Acct).expect("coverage"),
        vec![(101, 110), (121, 130)]
    );
    // The range stays set aside at every pass: nothing more is built, and nothing fails.
    assert_eq!(run(dir.path()).inexact_blocks, 0);
}

/// A damaged anchor is damage, and still fails the pass; the ranges after it are built first.
#[test]
fn a_damaged_anchor_does_not_keep_the_ranges_after_it_from_being_built() {
    let dir = tempfile::tempdir().expect("tempdir");
    segment(dir.path(), 101, 110, &[(103, 7)]);
    segment(dir.path(), 121, 130, &[(125, 9)]);
    std::fs::create_dir_all(dir.path().join("anchors")).expect("anchors");
    std::fs::write(dir.path().join("anchors").join("100.snap"), b"junk").expect("write");
    anchor(dir.path(), 120);
    run(dir.path());
    let index = reader(dir.path());
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        vec![(121, 130)]
    );
}

/// A placement of `owner` in market `market`, which the state may not have.
fn place_in(market: u16, owner: u32) -> Log {
    let mut e = PlaceOrder::decode_log_data(&place(owner).data).expect("a placement");
    e.marketId = market;
    Log {
        address: OM,
        data: e.encode_log_data(),
    }
}

/// Block `number` with two transactions: a placement of user 7 in the market, then one in market 99, which
/// the state does not have: a reducer error.
fn failing_block(number: u64) -> Block {
    let tx = |tx_index, log| TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(0x40 + tx_index as u8),
        from: Address::repeat_byte(1),
        first_log_index: 0,
        logs: vec![log],
    };
    Block {
        txs: vec![tx(2, place_in(M, 7)), tx(3, place_in(99, 7))],
        ..block(number, None)
    }
}

/// Blocks 101 to 105 of one sealed segment, the anchor at 100, and a reducer error in block 103.
fn log_failing_at_103(dir: &Path) {
    let mut open = OpenSegment::open(dir, &meta()).expect("open segment");
    for n in 101..=105 {
        let b = if n == 103 {
            failing_block(n)
        } else {
            block(n, (n == 102).then_some(7))
        };
        open.append(&LoggedBlock::from_block(&b, &meta().tracked))
            .expect("append");
    }
    open.seal(3).expect("seal");
    anchor(dir, 100);
}

/// The log and the replay disagree there, which is a failure of the pass and is in its report, not a warning that
/// the report does not hold.
#[test]
fn a_reducer_error_is_the_inexact_pass_failing_and_the_report_says_where() {
    let dir = tempfile::tempdir().expect("tempdir");
    log_failing_at_103(dir.path());
    let report = run(dir.path());
    let failed = report.inexact_failed.expect("the pass failed");
    assert!(failed.contains("block 103, transaction 2"), "{failed}");
    // A pass that has nothing to fail on reports none.
    let clean = tempfile::tempdir().expect("tempdir");
    segment(clean.path(), 101, 105, &[(103, 7)]);
    anchor(clean.path(), 100);
    assert_eq!(run(clean.path()).inexact_failed, None);
}

#[test]
fn a_reducer_error_leaves_no_changes_past_coverage() {
    let dir = tempfile::tempdir().expect("tempdir");
    log_failing_at_103(dir.path());
    run(dir.path());

    let index = reader(dir.path());
    // The error is in block 103: covered through 102, and nothing of 103 or after it is stored.
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        vec![(101, 102)]
    );
    let mut seen = 0;
    for (table, from) in [("hacc", 4), ("hleg", 6), ("hmkt", 2), ("hblk", 0)] {
        index
            .visit(table, |k, _| {
                let block = u32::from_be_bytes(k[from..from + 4].try_into().expect("a block"));
                seen += 1;
                assert!(block <= 102, "{table} holds block {block}");
            })
            .expect("visit");
    }
    // The values at the anchor and those of block 102 are there.
    assert!(seen > 0);
    assert!(index.header(102).expect("header").is_some());
    assert!(index.header(103).expect("header").is_none());
}

/// One state range over one sealed segment of 2,500 blocks (two full `inex` batches and a part), with the
/// placements `owners`. An owner places once: its order id is the same every time.
fn long_log(dir: &Path, owners: &[(u64, u32)]) {
    segment(dir, 101, 2600, owners);
    anchor(dir, 100);
}

/// A once-through build of `dir` on the open store `index`, calling `progress` after each range the event pass indexes
/// and after each `inex` batch.
fn run_with(
    index: &Index,
    dir: &Path,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(&Index),
) -> BuildReport {
    index_pass(index, dir, stop, &mut None, progress).expect("build")
}

fn open_index(dir: &Path) -> Index {
    Index::open(&dir.join("index")).expect("index")
}

/// The sums that must not depend on where a build was interrupted.
const fn sums(r: &BuildReport) -> [u64; 4] {
    [r.inexact_blocks, r.inexact, r.changes, r.change_bytes]
}

/// The event pass reports after each range it indexes, oldest first, so that the covered block of a long rebuild climbs
/// before the replay begins (a log with no anchor has no replay): one call for each of three sealed segments, each
/// seeing the event index through that segment and no further.
#[test]
fn the_event_pass_reports_progress_after_each_range() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (first, last) in [(101, 110), (111, 120), (121, 130)] {
        segment(dir.path(), first, last, &[]);
    }
    let index = open_index(dir.path());
    let mut covered = Vec::new();
    run_with(&index, dir.path(), &AtomicBool::new(false), &mut |index| {
        covered.push(index.coverage(Table::Txh).expect("coverage"));
    });
    assert_eq!(covered, [[(101, 110)], [(101, 120)], [(101, 130)]]);
}

/// `progress` as the tests of the replay's batches count it: only the calls after a batch of `inex` was written. The
/// event pass calls it too, for each range it indexes before the replay begins (the test above).
fn on_batches<'a>(index: &'a Index, mut batch: impl FnMut(&Index) + 'a) -> impl FnMut(&Index) + 'a {
    let mut written = index.coverage(Table::Inex).expect("coverage");
    move |index| {
        let now = index.coverage(Table::Inex).expect("coverage");
        if now != written {
            written = now;
            batch(index);
        }
    }
}

#[test]
fn a_stop_after_a_batch_ends_the_replay_there_and_a_resume_stores_the_same() {
    let dir = tempfile::tempdir().expect("tempdir");
    long_log(dir.path(), &[(103, 7), (2550, 9)]);
    let index = open_index(dir.path());
    let stop = AtomicBool::new(false);
    let first = run_with(
        &index,
        dir.path(),
        &stop,
        &mut on_batches(&index, |_| stop.store(true, Ordering::Relaxed)),
    );
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        [(101, 1100)]
    );
    assert_eq!(first.inexact_blocks, 1000);

    let second = run_with(&index, dir.path(), &AtomicBool::new(false), &mut |_| {});
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        [(101, 2600)]
    );

    let whole_dir = tempfile::tempdir().expect("tempdir");
    long_log(whole_dir.path(), &[(103, 7), (2550, 9)]);
    let whole_index = open_index(whole_dir.path());
    let whole = run_with(
        &whole_index,
        whole_dir.path(),
        &AtomicBool::new(false),
        &mut |_| {},
    );
    let summed: Vec<u64> = sums(&first)
        .iter()
        .zip(sums(&second))
        .map(|(a, b)| a + b)
        .collect();
    assert_eq!(summed, sums(&whole));
    assert_eq!(
        index.inexact(9, 101, 2600).expect("resumed"),
        whole_index.inexact(9, 101, 2600).expect("whole")
    );
}

#[test]
fn a_segment_sealed_mid_replay_is_indexed_before_the_replay_ends() {
    let dir = tempfile::tempdir().expect("tempdir");
    long_log(dir.path(), &[(103, 7)]);
    let index = open_index(dir.path());
    let (mut calls, mut seen) = (0, None);
    let mut report = on_batches(&index, |index| {
        calls += 1;
        match calls {
            1 => segment(dir.path(), 2601, 2610, &[(2605, 9)]),
            2 => {
                seen = Some((
                    index.coverage(Table::Acct).expect("acct"),
                    index.coverage(Table::Inex).expect("inex"),
                ));
            }
            _ => {}
        }
    });
    run_with(&index, dir.path(), &AtomicBool::new(false), &mut report);
    drop(report);
    // The second batch's catch-up ran before the second report: the new segment has its event index while
    // the replay has not reached the end of its own range.
    assert_eq!(seen, Some((vec![(101, 2610)], vec![(101, 2100)])));
    // The replay's range is what was sealed when it began.
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        [(101, 2600)]
    );
    run_with(&index, dir.path(), &AtomicBool::new(false), &mut |_| {});
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        [(101, 2610)]
    );
    assert_eq!(
        index.inexact(9, 2601, 2610).expect("marks"),
        vec![mark(9, 2605)]
    );
}

/// A backfill writes an older gap's segment, so the new name is not the last of the list.
#[test]
fn an_older_segment_sealed_mid_replay_is_indexed_before_the_replay_ends() {
    let dir = tempfile::tempdir().expect("tempdir");
    long_log(dir.path(), &[(103, 7), (2550, 9)]);
    segment(dir.path(), 2700, 2710, &[]);
    let index = open_index(dir.path());
    let (mut calls, mut seen) = (0, None);
    let mut report = on_batches(&index, |index| {
        calls += 1;
        match calls {
            1 => segment(dir.path(), 2601, 2699, &[]),
            2 => seen = Some(index.coverage(Table::Acct).expect("acct")),
            _ => {}
        }
    });
    run_with(&index, dir.path(), &AtomicBool::new(false), &mut report);
    drop(report);
    assert_eq!(seen, Some(vec![(101, 2710)]));
}

/// The catch-up comes first, then the progress call, then the `stop` check.
#[test]
fn a_stop_with_a_new_segment_waiting_ends_the_replay_at_its_batch() {
    let dir = tempfile::tempdir().expect("tempdir");
    long_log(dir.path(), &[(103, 7), (2550, 9)]);
    let index = open_index(dir.path());
    let stop = AtomicBool::new(false);
    run_with(
        &index,
        dir.path(),
        &stop,
        &mut on_batches(&index, |_| {
            segment(dir.path(), 2601, 2610, &[]);
            stop.store(true, Ordering::Relaxed);
        }),
    );
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        [(101, 1100)]
    );
}

/// A damaged segment found by the catch-up fails the build, as it fails the event pass at the
/// top of a pass, so `serve` counts a failed pass. The `inex` batches already written stay.
#[test]
fn a_damaged_segment_sealed_mid_replay_fails_the_build_and_keeps_its_batches() {
    let dir = tempfile::tempdir().expect("tempdir");
    long_log(dir.path(), &[(103, 7)]);
    let index = open_index(dir.path());
    let mut calls = 0;
    let mut progress = on_batches(&index, |_| {
        calls += 1;
        if calls == 1 {
            segment(dir.path(), 2601, 2610, &[]);
            // Its name no longer says what its head says.
            let segments = dir.path().join("segments");
            std::fs::rename(
                segments.join("2601-2610.rxl"),
                segments.join("2601-2620.rxl"),
            )
            .expect("rename");
        }
    });
    let result = index_pass(
        &index,
        dir.path(),
        &AtomicBool::new(false),
        &mut None,
        &mut progress,
    );
    assert!(
        matches!(result, Err(IndexError::Log(_))),
        "the damaged segment is the build's error: {result:?}"
    );
    // Batch 2 was written before its catch-up met the damaged name; no batch follows.
    assert_eq!(
        index.coverage(Table::Inex).expect("coverage"),
        [(101, 2100)]
    );
    assert_eq!(
        index.coverage(Table::Acct).expect("coverage"),
        [(101, 2600)]
    );
}

/// One pass of the builder as `serve` runs it: the listing kept from the pass before is refreshed.
fn try_pass(
    index: &Index,
    dir: &Path,
    kept: &mut Option<Reader>,
) -> Result<BuildReport, IndexError> {
    let stop = AtomicBool::new(false);
    index_pass(index, dir, &stop, kept, &mut |_| {})
}

/// Two sealed segments (101-105 with a placement, 106-110), the anchor at 100, and an open segment of 111-113.
fn live_log(dir: &Path) {
    segment(dir, 101, 105, &[(103, 7)]);
    segment(dir, 106, 110, &[]);
    anchor(dir, 100);
    let mut open = OpenSegment::open(dir, &meta()).expect("open segment");
    for n in 111..=113 {
        let block = LoggedBlock::from_block(&block(n, None), &meta().tracked);
        open.append(&block).expect("append");
    }
}

/// A pass over a log the index already covers lists it again and does nothing else: `serve` runs one every
/// minute, and opening the log whole reads the head of every sealed segment (280 to 390 ms for 19,000 of them).
/// The proof is a head the pass must not read: a sealed segment's first bytes are overwritten in place (the same
/// inode, so a refresh reuses the head it has), and a fresh open of the log fails on it. A pass that opened the
/// log whole would fail with it.
#[test]
fn an_idle_pass_refreshes_the_listing_it_kept_and_opens_nothing() {
    use std::{fs::OpenOptions, io::Write};
    let dir = tempfile::tempdir().expect("tempdir");
    live_log(dir.path());
    let index = open_index(dir.path());
    let mut kept = None;
    let first = try_pass(&index, dir.path(), &mut kept).expect("first pass");
    assert_eq!((first.blocks, first.inexact_blocks), (10, 10));
    let head = dir.path().join("segments/101-105.rxl");
    let mut file = OpenOptions::new().write(true).open(&head).expect("segment");
    file.write_all(b"ruined").expect("overwrite");
    drop(file);
    assert!(
        Reader::open(dir.path()).is_err(),
        "a fresh open reads the head"
    );
    let idle = try_pass(&index, dir.path(), &mut kept).expect("the idle pass opened the log");
    assert_eq!((idle.blocks, idle.inexact_blocks), (0, 0));
}

/// What a pass leaves that a listing can change: the coverage of both tables and what it did.
type Left = (Vec<(u64, u64)>, Vec<(u64, u64)>, Result<[u64; 3], String>);

/// A pass that sees `change` after a first one gives the same store when it refreshes the listing the first
/// kept as when it opens the log afresh: a refresh lists the directory again (a sealed segment is a new name,
/// a removed one is gone, an open file is read again), and the history takes its anchors from the directory
/// at each pass. Returns what the pass left, once for each way.
fn same_as_a_fresh_open(change: impl Fn(&Path)) -> Left {
    let mut left: Vec<Left> = Vec::new();
    for refresh in [true, false] {
        let dir = tempfile::tempdir().expect("tempdir");
        live_log(dir.path());
        let index = open_index(dir.path());
        let mut kept = None;
        try_pass(&index, dir.path(), &mut kept).expect("first pass");
        change(dir.path());
        if !refresh {
            kept = None;
        }
        let report = try_pass(&index, dir.path(), &mut kept);
        left.push((
            index.coverage(Table::Acct).expect("acct"),
            index.coverage(Table::Inex).expect("inex"),
            report
                .map(|r| [r.blocks, r.inexact_blocks, r.remaining_blocks])
                .map_err(|e| e.to_string()),
        ));
    }
    assert_eq!(left[0], left[1]);
    left.swap_remove(0)
}

/// The open file sealed between passes is a sealed segment now: the refresh finds the new name and reads its head.
#[test]
fn a_segment_sealed_between_passes_is_indexed_as_after_a_fresh_open() {
    let left = same_as_a_fresh_open(|dir| {
        let open = OpenSegment::open(dir, &meta()).expect("open segment");
        open.seal(3).expect("seal");
    });
    assert_eq!(left, (vec![(101, 113)], vec![(101, 113)], Ok([3, 3, 0])));
}

/// A segment removed by hand between passes is gone from the listing: the state range ends before it, and the
/// inexact index, which was built through it, is built again.
#[test]
fn a_segment_removed_between_passes_is_left_out_as_after_a_fresh_open() {
    let left = same_as_a_fresh_open(|dir| {
        std::fs::remove_file(dir.join("segments/106-110.rxl")).expect("remove");
    });
    assert_eq!(left, (vec![(101, 110)], vec![(101, 105)], Ok([0, 5, 0])));
}

/// An anchor added between passes is in the history of the next one, which finds the inexact index built from
/// the anchors that stood before and builds it again: not block 103, which holds the imported state.
#[test]
fn an_anchor_added_between_passes_is_seen_as_after_a_fresh_open() {
    let left = same_as_a_fresh_open(|dir| anchor(dir, 103));
    let inex = vec![(101, 102), (104, 110)];
    assert_eq!(left, (vec![(101, 110)], inex, Ok([0, 9, 0])));
}
