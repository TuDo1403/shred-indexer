//! A malformed request is refused before any work is done for it.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::Fixture;
use risex_api::{AccountId, ApiError, Limits, PageQuery, Point};

#[test]
fn user_zero_is_refused_before_a_replay_asks_for_a_permit() {
    let f = Fixture::new(false);
    let source = f.source_with(Limits {
        heavy_concurrency: 1,
        ..Limits::default()
    });
    let _held = source.try_heavy().unwrap();
    // Block 125 is in the open segment, which only a replay can answer: with the permit out it is `Busy`.
    let at = Point {
        block: 125,
        tx: None,
    };
    assert!(matches!(
        source.account_state(AccountId::User(9), at),
        Err(ApiError::Busy)
    ));
    assert!(matches!(
        source.account_state(AccountId::User(0), at),
        Err(ApiError::BadRequest(_))
    ));
    assert!(matches!(
        source.account_txs(AccountId::User(0), PageQuery::default()),
        Err(ApiError::BadRequest(_))
    ));
}
