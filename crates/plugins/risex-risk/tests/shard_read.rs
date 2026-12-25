//! What a shard can be asked about its inputs: the record of an account and the row of a market it holds.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, U256};
use rise_plugin::{At, Frame};
use risex_risk::{RiskItem, RiskRecord, Shard};
use risex_views::MarketRow;

const fn record(user: u32) -> RiskRecord {
    RiskRecord {
        user,
        address: Address::repeat_byte(user as u8),
        active: true,
        stored: None,
        margin_scale: 0,
        legs: Vec::new(),
    }
}

fn row(market: u16) -> MarketRow {
    MarketRow {
        market,
        mark: Some(U256::from(1_000u64 + u64::from(market))),
        accumulated_funding: 7,
        maintenance_margin_factor: U256::from(5u64),
        has_book: true,
        trading_halted: false,
    }
}

const fn record_frame(record: RiskRecord) -> Frame<RiskItem> {
    Frame::Record(RiskItem::Record(record))
}

fn row_frame(market: u16) -> Frame<RiskItem> {
    Frame::Record(RiskItem::Market(row(market)))
}

#[test]
fn a_record_set_is_read_back_and_an_unknown_id_is_none() {
    let mut shard = Shard::new();
    let mut changes = Vec::new();
    assert_eq!(shard.record(7), None);
    shard.apply(record_frame(record(7)), &mut changes);
    assert_eq!(shard.record(7), Some(&record(7)));
    assert_eq!(shard.record(8), None);
    let mut newer = record(7);
    newer.active = false;
    shard.apply(record_frame(newer.clone()), &mut changes);
    assert_eq!(shard.record(7), Some(&newer), "the latest record wins");
}

#[test]
fn a_market_row_set_is_read_back_and_an_unknown_market_is_none() {
    let mut shard = Shard::new();
    let mut changes = Vec::new();
    assert_eq!(shard.row(3), None);
    shard.apply(row_frame(3), &mut changes);
    assert_eq!(shard.row(3), Some(&row(3)));
    assert_eq!(shard.row(4), None);
    assert_eq!(shard.row(u16::MAX), None);
}

#[test]
fn the_table_holds_the_rows_applied() {
    let mut shard = Shard::new();
    let mut changes = Vec::new();
    assert!(shard.table().is_empty());
    shard.apply(row_frame(3), &mut changes);
    assert_eq!(shard.table().get(3), Some(&row(3)));
}

#[test]
fn a_reset_forgets_both() {
    let mut shard = Shard::new();
    let mut changes = Vec::new();
    shard.apply(record_frame(record(7)), &mut changes);
    shard.apply(row_frame(3), &mut changes);
    shard.apply(Frame::Reset, &mut changes);
    assert_eq!((shard.record(7), shard.row(3)), (None, None));
}

#[test]
fn a_commit_with_nothing_dirty_checks_nothing_and_leaves_nothing_rechecked() {
    let at = At { block: 1, tx: 0 };
    let mut shard = Shard::with_wake(true).keep_rechecked();
    let mut changes = Vec::new();
    shard.apply(row_frame(3), &mut changes);
    shard.apply(record_frame(record(7)), &mut changes);
    shard.apply(Frame::Commit(at), &mut changes);
    assert_eq!(
        shard.rechecked().map(|(user, _)| user).collect::<Vec<_>>(),
        [7],
        "its Cross unit is unknown, which is not healthy"
    );
    let (rechecks, computes) = (shard.rechecks(), shard.leg_computes());
    changes.clear();
    shard.apply(Frame::Commit(at), &mut changes);
    assert!(changes.is_empty());
    assert_eq!(
        (shard.rechecks(), shard.leg_computes()),
        (rechecks, computes)
    );
    assert_eq!(
        shard.rechecked().count(),
        0,
        "the last commit rechecked none"
    );
}

#[test]
fn an_account_that_is_healthy_before_and_after_is_rechecked_and_not_listed() {
    let at = At { block: 1, tx: 0 };
    let mut shard = Shard::new().keep_rechecked();
    let mut changes = Vec::new();
    let mut healthy = record(8);
    healthy.stored = Some(alloy::primitives::I256::ZERO);
    shard.apply(record_frame(healthy.clone()), &mut changes);
    shard.apply(Frame::Commit(at), &mut changes);
    assert_eq!(shard.rechecks(), 1);
    assert_eq!(shard.rechecked().count(), 0, "healthy, and it was healthy");
    // It turns unknown, then comes back: listed both times, the second because it had a unit that was not.
    shard.apply(record_frame(record(8)), &mut changes);
    shard.apply(Frame::Commit(at), &mut changes);
    assert_eq!(shard.rechecked().count(), 1);
    shard.apply(record_frame(healthy), &mut changes);
    shard.apply(Frame::Commit(at), &mut changes);
    assert_eq!(shard.rechecked().count(), 1);
    assert_eq!(shard.rechecked().next().unwrap().1.len(), 1);
}

#[test]
fn a_shard_lists_what_it_rechecked_only_when_asked_and_a_reset_keeps_the_ask() {
    let at = At { block: 1, tx: 0 };
    let mut changes = Vec::new();
    let mut plain = Shard::new();
    plain.apply(record_frame(record(8)), &mut changes);
    plain.apply(Frame::Commit(at), &mut changes);
    assert_eq!(
        plain.rechecked().count(),
        0,
        "unknown units, and nobody asked"
    );
    assert_eq!(changes.len(), 1, "the verdicts are the same");
    let mut kept = Shard::new().keep_rechecked();
    kept.apply(Frame::Reset, &mut changes);
    kept.apply(record_frame(record(8)), &mut changes);
    kept.apply(Frame::Commit(at), &mut changes);
    assert_eq!(kept.rechecked().count(), 1);
}
