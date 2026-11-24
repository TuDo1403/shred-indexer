//! The positions the reducer could not make exact, indexed from the replay of the log.

use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

use alloy::{
    primitives::{Address, B256, Log, U256, Uint, address},
    sol_types::SolEvent,
};
use risex_abi::RisexEvents::PlaceOrder;
use risex_history::{add_anchor, record_stop};
use risex_index::{
    Index, IndexError, InexactMark, Pos, Table,
    build::{BuildReport, build},
};
use risex_log::{LoggedBlock, Meta, OpenSegment};
use risex_source::{Block, TxLogs};
use risex_state::{
    book::Book,
    state::{Contracts, Funding, Market, State},
};

const PM: Address = address!("00000000000000000000000000000000000000a1");
const OM: Address = address!("00000000000000000000000000000000000000a2");
const USDC: Address = address!("00000000000000000000000000000000000000c0");
const M: u16 = 1;
/// The reducer's code for a resting placement whose gaps are unknown.
const RESTING_GAP: u8 = 3;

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
        fee_manager: address!("00000000000000000000000000000000000000a4"),
        funding: address!("00000000000000000000000000000000000000a5"),
        account_registry: address!("00000000000000000000000000000000000000a6"),
        oracle: address!("00000000000000000000000000000000000000a7"),
        stork: address!("00000000000000000000000000000000000000a8"),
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

/// Seals blocks `first..=last` as one segment; the placements are those of `owners`.
fn segment(dir: &Path, first: u64, last: u64, owners: &[(u64, u32)]) {
    let mut open = OpenSegment::open(dir, &meta()).expect("open segment");
    for n in first..=last {
        let owner = owners.iter().find(|o| o.0 == n).map(|o| o.1);
        open.append(&LoggedBlock::from_block(&block(n, owner), &meta().tracked))
            .expect("append");
    }
    open.seal(3).expect("seal");
}

fn anchor(dir: &Path, at: u64) {
    let path = dir.join(format!("start-{at}.snap"));
    let b = block(at, None);
    risex_store::write(&path, 4153, at, b.hash, b.timestamp, &state()).expect("snapshot");
    add_anchor(dir, &path).expect("anchor");
}

fn run(dir: &Path) -> BuildReport {
    build(dir, true, Duration::ZERO, &AtomicBool::new(false)).expect("build")
}

fn reader(dir: &Path) -> Index {
    Index::open_read_only(&dir.join("index")).expect("reader")
}

const fn mark(user: u32, block: u32) -> InexactMark {
    InexactMark {
        user,
        pos: Pos { block, tx: 4 },
        market: M,
        reason: RESTING_GAP,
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
    let report = build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false))
        .expect("the build goes on");
    assert_eq!(report.blocks, 5);
    let index = reader(dir.path());
    assert_eq!(
        index.coverage(Table::Acct).expect("coverage"),
        vec![(101, 105)]
    );
    assert!(index.coverage(Table::Inex).expect("coverage").is_empty());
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

#[test]
fn a_reducer_error_leaves_no_changes_past_coverage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut open = OpenSegment::open(dir.path(), &meta()).expect("open segment");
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
    anchor(dir.path(), 100);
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
