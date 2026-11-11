//! Comparing a mirrored book with the one imported from storage.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

use risex_audit::replay::{BookDiff, diff_books};
use risex_state::{
    book::{Book, Level, Order, Segment},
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
