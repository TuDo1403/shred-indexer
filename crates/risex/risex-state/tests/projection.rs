//! Projected chunks of a user and the projected position (Q§4.1, Q§4.2).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_state::{
    book::{Book, Level, ProjectedChunk, Segment},
    gaps::Gaps,
    ids::{
        RestingOrderId,
        Side::{self, Sell},
    },
    position::{MarginMode, Position},
    projection::project,
    sol::{
        LibOrderBookQuote::quoteMakerFill, LibPerpsFee::tradingFee,
        LibPerpsMarginMath::isolatedFillCredit,
    },
};

const STEP: u64 = 1_000_000_000_000_000;
const STEP_PRICE: u64 = 10_000_000_000_000;
/// User 1's second sell order (slot 1).
const A2: RestingOrderId = RestingOrderId((1 << 33) | A.0);

/// A (user 1) 5, B (user 2) 3, A2 (user 1) 4, each with its own maker rate.
fn book() -> Book {
    let level = Level {
        entries: vec![A.0, B.0, A2.0],
        ..Level::default()
    };
    let rate = |queued, seq_id, fee_ppm| risex_state::book::Order {
        fee_ppm,
        ..order(queued, seq_id)
    };
    book_of(
        level,
        &[
            (A, rate(5, 1, 10)),
            (B, rate(3, 2, 20)),
            (A2, rate(4, 3, 30)),
        ],
    )
}

const fn projected(steps: u32, funding: i128, fee_ppm: i16, match_seq: u32) -> ProjectedChunk {
    ProjectedChunk {
        side: Sell,
        tick: TICK,
        steps,
        funding,
        fee_ppm,
        match_seq,
    }
}

#[test]
fn projected_chunks_are_the_users_share_of_the_walk() {
    let mut book = book();
    book.take(TICK, 6, 7).unwrap();
    book.take(TICK, 4, 9).unwrap();
    assert_eq!(
        book.projected_chunks(1),
        Ok(vec![projected(5, 7, 10, 1), projected(2, 9, 30, 2)])
    );
    assert_eq!(
        book.projected_chunks(2),
        Ok(vec![projected(1, 7, 20, 1), projected(2, 9, 20, 2)])
    );
    assert_eq!(book.projected_chunks(3), Ok(vec![]));
}

#[test]
fn projection_does_not_change_the_book() {
    let mut book = book();
    book.take(TICK, 6, 7).unwrap();
    let before = book.clone();
    book.projected_chunks(1).unwrap();
    assert_eq!(book, before);
}

#[test]
fn fully_claimed_unfinalized_order_projects_nothing() {
    // A budget-stopped call left A claimed in full with its segment still at the head.
    let mut orders = abc_orders();
    orders[0].1.claimed = 5;
    let level = Level {
        segment_offset: 5,
        segments: [Segment {
            size_steps: 5,
            match_seq: 1,
            funding: 0,
            taker_fee_ppm: Some(0),
        }]
        .into(),
        ..abc_level(5, 0)
    };
    let book = book_of(level, &orders);
    assert_eq!(book.projected_chunks(1), Ok(vec![]));
}

fn long() -> Position {
    Position {
        size: 2 * W,
        quote: -200 * W,
        last_funding: 3,
        ..Position::default()
    }
}

#[test]
fn projected_position_applies_each_chunk_as_a_fill() {
    let chunks = [projected(500, 7, 100, 1), projected(700, 9, -20, 2)];
    let p = project(long(), &chunks, STEP, STEP_PRICE, 20, None, false).unwrap();

    let mut expected = Position {
        leverage: 20,
        ..long()
    };
    let mut pnl = alloy::primitives::I256::ZERO;
    for c in chunks {
        let size = u(i128::from(c.steps) * i128::from(STEP));
        let quote = quoteMakerFill(
            Side::Sell,
            size,
            u(i128::from(TICK) * i128::from(STEP_PRICE)),
        )
        .unwrap();
        let fees = tradingFee(quote, i32::from(c.fee_ppm)).unwrap();
        pnl += expected
            .apply_fill(c.funding, size, quote, fees, Sell, 20, false)
            .unwrap()
            .pnl;
    }
    assert_eq!(
        (p.position, p.pnl, p.credit_unknown),
        (expected, pnl, false)
    );
    assert_eq!(p.position.size, 2 * W - 1200 * i128::from(STEP));
    assert_eq!(p.position.last_funding, 9);
}

#[test]
fn projection_defaults_the_leverage() {
    let p = project(long(), &[], STEP, STEP_PRICE, 20, None, false).unwrap();
    assert_eq!(p.position.leverage, 20);
    let set = Position {
        leverage: 5,
        ..long()
    };
    assert_eq!(
        project(set, &[], STEP, STEP_PRICE, 20, None, false)
            .unwrap()
            .position
            .leverage,
        5
    );
}

#[test]
fn projection_without_gaps_flags_the_credit() {
    let isolated = Position {
        margin_mode: MarginMode::Isolated,
        isolated_balance: 10 * W as u128,
        ..long()
    };
    let p = project(
        isolated,
        &[projected(500, 7, 0, 1)],
        STEP,
        STEP_PRICE,
        20,
        None,
        false,
    )
    .unwrap();
    assert!(p.credit_unknown);
    let none = project(isolated, &[], STEP, STEP_PRICE, 20, None, false).unwrap();
    assert!(!none.credit_unknown);
}

#[test]
fn projection_adds_the_credit_per_chunk() {
    let isolated = Position {
        margin_mode: MarginMode::Isolated,
        isolated_balance: 10 * W as u128,
        ..long()
    };
    // A gap of 3 wei shows the rounding is per chunk: ceil(1.5) + ceil(2.1) = 5, not ceil(3.6) = 4.
    let gaps = Gaps { bid: 7, ask: 3 };
    let chunks = [projected(500, 7, 0, 1), projected(700, 9, 0, 2)];
    let p = project(isolated, &chunks, STEP, STEP_PRICE, 20, Some(gaps), false).unwrap();

    let mut expected = Position {
        leverage: 20,
        ..isolated
    };
    let mut credits = 0;
    for c in chunks {
        let size = u(i128::from(c.steps) * i128::from(STEP));
        let price = u(i128::from(TICK) * i128::from(STEP_PRICE));
        let quote = quoteMakerFill(Side::Sell, size, price).unwrap();
        let before = expected.size;
        expected
            .apply_fill(c.funding, size, quote, i(0), Sell, 20, false)
            .unwrap();
        let credit: u128 = isolatedFillCredit(before, expected.size, size, gaps.ask, i(0))
            .unwrap()
            .to();
        expected.isolated_balance += credit;
        credits += credit;
    }
    assert_eq!(credits, 5);
    assert_eq!((p.position, p.credit_unknown), (expected, false));
}

#[test]
fn no_chunks_returns_the_stored_position() {
    let p = project(long(), &[], STEP, STEP_PRICE, 20, None, false).unwrap();
    let stored = Position {
        leverage: 20,
        ..long()
    };
    assert_eq!((p.position, p.credit_unknown), (stored, false));
    assert!(p.pnl.is_zero());
}

#[test]
fn projected_fills_name_every_maker_in_dispatch_order() {
    let mut book = book();
    book.take(TICK, 6, 7).unwrap();
    book.take(TICK, 4, 9).unwrap();
    assert_eq!(
        book.projected_fills(),
        Ok(vec![
            (A, projected(5, 7, 10, 1)),
            (B, projected(1, 7, 20, 1)),
            (B, projected(2, 9, 20, 2)),
            (A2, projected(2, 9, 30, 2)),
        ])
    );
}
