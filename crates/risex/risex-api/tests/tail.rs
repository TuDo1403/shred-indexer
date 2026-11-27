//! When a request reads the open segment, and when it does not.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::time::Duration;

use common::{ALICE, Fixture, S2, ids, tx_hash};
use risex_api::{AccountId, ApiError, Limits, PageQuery, Source};

const ALICE_USER: AccountId = AccountId::User(common::ALICE_ID);

/// A source on the fixture whose one heavy permit a test can hold, with the segment cache warm and the open
/// segment grown since: a request that reads the open segment now has to read it again.
fn warm_with_a_stale_tail(f: &Fixture) -> Source {
    let source = f.source_with(Limits {
        heavy_concurrency: 1,
        request_timeout: Duration::from_millis(300),
        ..Limits::default()
    });
    assert_eq!(source.tx(tx_hash(S2.0 + 1, 0)).unwrap().block, S2.0 + 1);
    f.append(126);
    source.refresh().unwrap();
    source
}

#[test]
fn a_hash_the_index_holds_is_found_without_reading_the_open_segment() {
    let f = Fixture::new(false);
    let source = warm_with_a_stale_tail(&f);
    let _held = source.try_heavy().unwrap();
    assert_eq!(source.tx(tx_hash(S2.0 + 1, 0)).unwrap().block, S2.0 + 1);
    // A hash that only the open segment holds needs it, and with no permit that waits out the request.
    assert_eq!(source.tx(tx_hash(125, 0)).unwrap_err(), ApiError::Timeout);
}

#[test]
fn a_page_wholly_in_the_index_is_read_without_reading_the_open_segment() {
    let f = Fixture::new(false);
    let source = warm_with_a_stale_tail(&f);
    let _held = source.try_heavy().unwrap();
    let before_the_tail = PageQuery {
        limit: Some(4),
        to_block: Some(S2.1),
        ..PageQuery::default()
    };
    let page = source.account_txs(ALICE_USER, before_the_tail).unwrap();
    assert_eq!(ids(&page.items)[0], (S2.1, 2));
    // The newest page starts in the open segment, which with no permit waits out the request.
    let newest = PageQuery {
        limit: Some(4),
        ..PageQuery::default()
    };
    assert_eq!(
        source.account_txs(ALICE_USER, newest).unwrap_err(),
        ApiError::Timeout
    );
}

#[test]
fn an_address_the_index_resolves_needs_no_open_segment_for_an_old_page() {
    let f = Fixture::new(false);
    let source = warm_with_a_stale_tail(&f);
    let _held = source.try_heavy().unwrap();
    let page = source
        .account_txs(
            AccountId::Address(ALICE),
            PageQuery {
                limit: Some(2),
                to_block: Some(S2.1),
                ..PageQuery::default()
            },
        )
        .unwrap();
    assert_eq!(page.items.len(), 2);
}

/// A tail that grew by blocks written after it was read answers as one read whole: the page, and a block of the
/// new piece found by its hash.
#[test]
fn a_tail_read_on_as_the_segment_grows_answers_as_one_read_whole() {
    let f = Fixture::new(false);
    let source = f.source();
    let newest = || PageQuery {
        limit: Some(6),
        ..PageQuery::default()
    };
    // The first page reads the open segment; two more blocks are written, and the next page reads on from there.
    source.account_txs(ALICE_USER, newest()).unwrap();
    f.append(126);
    f.append(127);
    source.refresh().unwrap();
    let page = source.account_txs(ALICE_USER, newest()).unwrap();
    assert_eq!(ids(&page.items)[0], (127, 2));
    assert_eq!(source.tx(tx_hash(126, 0)).unwrap().block, 126);
    let whole = f.source().account_txs(ALICE_USER, newest()).unwrap();
    assert_eq!(ids(&page.items), ids(&whole.items));
}
