//! The history tables: an account's and a market's values by transaction, read as the newest at or before a
//! point.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{B256, I256, U256};
use risex_index::{AccountHead, BUILDER_VERSION, Index, IndexError, Pos, Table};
use risex_state::position::Position;
use risex_views::{AccountRecord, LegRecord, MarketRow, Unknown};

const USER: u32 = 7;
const MARKET: u16 = 5;

const fn p(block: u32, tx: u16) -> Pos {
    Pos { block, tx }
}

fn open() -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::open(dir.path()).unwrap();
    (dir, index)
}

fn head(stored: i64, markets: &[u16]) -> AccountHead {
    AccountHead {
        address: None,
        stored: Some(I256::try_from(stored).unwrap()),
        markets: markets.to_vec(),
    }
}

/// A leg that tells itself apart by its order notional.
fn leg(market: u16, tag: u64) -> LegRecord {
    LegRecord {
        market,
        position: Position::default(),
        buy: U256::ZERO,
        sell: U256::ZERO,
        order_notional: U256::from(tag),
        input: Err(Unknown::NoBook),
    }
}

const fn row(market: u16, funding: i128) -> MarketRow {
    MarketRow {
        market,
        mark: None,
        accumulated_funding: funding,
        maintenance_margin_factor: U256::ZERO,
        has_book: true,
    }
}

/// The record's tag: its stored collateral and the notional of its only leg.
fn tags(record: Option<AccountRecord>) -> Option<(i64, u64)> {
    let record = record?;
    Some((
        i64::try_from(record.stored.unwrap()).unwrap(),
        u64::try_from(record.legs[0].order_notional).unwrap(),
    ))
}

fn write_account(index: &Index, at: Pos, tag: u64) {
    let mut batch = index.batch();
    batch
        .head(USER, at, &head(i64::try_from(tag).unwrap(), &[MARKET]))
        .unwrap();
    batch.leg(USER, at, &leg(MARKET, tag)).unwrap();
    index.write(batch, &[]).unwrap();
}

#[test]
fn the_newest_value_at_or_before_a_point_is_read() {
    let (_dir, index) = open();
    for (at, tag) in [(p(10, 0), 1), (p(10, 5), 2), (p(12, 2), 3)] {
        write_account(&index, at, tag);
    }
    let read = |at| tags(index.record_at(USER, at, Pos::MIN).unwrap());
    assert_eq!(read(p(10, 4)), Some((1, 1)));
    assert_eq!(read(p(11, u16::MAX)), Some((2, 2)));
    assert_eq!(read(p(12, 2)), Some((3, 3)));
    assert_eq!(read(p(9, u16::MAX)), None);
    // Another user's values are not this one's.
    assert!(
        index
            .record_at(USER + 1, p(12, 2), Pos::MIN)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_value_from_an_older_range_is_not_used() {
    let (_dir, index) = open();
    write_account(&index, p(10, 0), 1);
    let at = p(20, 0);
    assert!(
        index
            .record_at(USER, at, p(15, u16::MAX))
            .unwrap()
            .is_none()
    );
    // A value at the range's start is its own.
    write_account(&index, p(15, u16::MAX), 2);
    assert_eq!(
        tags(index.record_at(USER, at, p(15, u16::MAX)).unwrap()),
        Some((2, 2))
    );
    let mut batch = index.batch();
    batch.row(p(10, 0), &row(1, 1)).unwrap();
    index.write(batch, &[]).unwrap();
    assert!(index.rows_at(at, p(15, u16::MAX)).unwrap().is_empty());
}

#[test]
fn rows_at_reads_every_market() {
    let (_dir, index) = open();
    let mut batch = index.batch();
    for (at, market, funding) in [
        (p(10, 0), 1, 1),
        (p(10, 3), 2, 2),
        (p(11, 0), 57, 3),
        (p(13, 0), 2, 4),
        (p(20, 0), 57, 5),
    ] {
        batch.row(at, &row(market, funding)).unwrap();
    }
    index.write(batch, &[]).unwrap();
    let funding = |at| -> Vec<(u16, i128)> {
        index
            .rows_at(at, Pos::MIN)
            .unwrap()
            .iter()
            .map(|r| (r.market, r.accumulated_funding))
            .collect()
    };
    assert_eq!(funding(p(12, 0)), [(1, 1), (2, 2), (57, 3)]);
    assert_eq!(funding(p(10, 2)), [(1, 1)]);
    assert_eq!(funding(p(20, 0)), [(1, 1), (2, 4), (57, 5)]);
    assert!(funding(p(9, 0)).is_empty());
}

#[test]
fn a_listed_leg_that_is_missing_is_corrupt() {
    let (_dir, index) = open();
    let mut batch = index.batch();
    batch.head(USER, p(10, 0), &head(1, &[3])).unwrap();
    index.write(batch, &[]).unwrap();
    assert!(matches!(
        index.record_at(USER, p(10, 0), Pos::MIN),
        Err(IndexError::Corrupt("hleg"))
    ));
}

#[test]
fn a_header_is_read_by_its_block() {
    let (_dir, index) = open();
    let mut batch = index.batch();
    batch.header(10, &B256::repeat_byte(7), 1_700_000_000);
    index.write(batch, &[]).unwrap();
    assert_eq!(
        index.header(10).unwrap(),
        Some((B256::repeat_byte(7), 1_700_000_000))
    );
    assert_eq!(index.header(11).unwrap(), None);
}

/// Fills every history table and covers `10..=12` as the replay pass would.
fn fill(index: &Index) {
    let mut batch = index.batch();
    batch.head(USER, p(10, 0), &head(1, &[MARKET])).unwrap();
    batch.leg(USER, p(10, 0), &leg(MARKET, 1)).unwrap();
    batch.row(p(10, 0), &row(MARKET, 1)).unwrap();
    batch.header(10, &B256::ZERO, 1);
    index.write(batch, &[(Table::Inex, 10, 12)]).unwrap();
}

fn is_empty(index: &Index) -> bool {
    index.record_at(USER, p(12, 0), Pos::MIN).unwrap().is_none()
        && index.rows_at(p(12, 0), Pos::MIN).unwrap().is_empty()
        && index.header(10).unwrap().is_none()
}

#[test]
fn drop_inex_drops_the_history_tables() {
    let (_dir, index) = open();
    fill(&index);
    assert!(!is_empty(&index));
    index.drop_inex().unwrap();
    assert!(is_empty(&index));
    assert!(index.coverage(Table::Inex).unwrap().is_empty());
}

#[test]
fn a_new_builder_version_drops_the_history_tables_with_inex() {
    let dir = tempfile::tempdir().unwrap();
    {
        let old = Index::open_versioned(dir.path(), BUILDER_VERSION - 1).unwrap();
        fill(&old);
    }
    let index = Index::open(dir.path()).unwrap();
    assert!(index.drop_stale().unwrap());
    assert!(is_empty(&index));
}
