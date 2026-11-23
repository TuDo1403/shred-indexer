//! The lookups a service uses answer only inside coverage: an account's transactions for a block range the
//! `acct` table covers, and a hash with the ranges `txh` covers beside the answer, so that a miss outside them
//! is never read as "no such transaction".

use alloy::primitives::B256;
use risex_index::{Index, IndexError, Pos, Table};

const fn p(block: u32, tx: u16) -> Pos {
    Pos { block, tx }
}

fn open() -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = Index::open(dir.path()).expect("open");
    (dir, index)
}

/// User 1 has a transaction at each of these; user 2 has one in the middle of them.
const ALL: [Pos; 6] = [p(5, 0), p(5, 3), p(50, 1), p(99, 0), p(100, 2), p(150, 0)];

const fn _placeholder() {}
fn with_accounts(covers: &[(u64, u64)]) -> (tempfile::TempDir, Index) {
    let (d, index) = open();
    let mut b = index.batch();
    for (i, pos) in ALL.iter().enumerate() {
        b.acct(1, *pos, i as u8 + 1);
    }
    b.acct(2, p(50, 0), 1);
    let covers: Vec<_> = covers.iter().map(|&(a, b)| (Table::Acct, a, b)).collect();
    index.write(b, &covers).expect("write");
    (d, index)
}

const fn not_covered(err: &IndexError) -> Option<(Table, u64)> {
    match err {
        IndexError::NotCovered { table, block } => Some((*table, *block)),
        _ => None,
    }
}

#[test]
fn account_txs_over_a_range_the_table_does_not_cover_is_not_covered() {
    let (_d, index) = open();
    let err = index
        .account_txs_in(1, 0, 100, None, true, 10)
        .expect_err("nothing covered");
    assert_eq!(not_covered(&err), Some((Table::Acct, 0)), "{err:?}");

    // The entries are there; the coverage is what is missing.
    let (_d, index) = with_accounts(&[(0, 99)]);
    let err = index
        .account_txs_in(1, 50, 150, None, true, 10)
        .expect_err("runs past the end of the coverage");
    assert_eq!(not_covered(&err), Some((Table::Acct, 100)), "{err:?}");
    let err = index
        .account_txs_in(1, 200, 300, None, true, 10)
        .expect_err("wholly outside");
    assert_eq!(not_covered(&err), Some((Table::Acct, 200)), "{err:?}");
}

#[test]
fn account_txs_over_a_range_that_spans_a_gap_is_not_covered() {
    let (_d, index) = with_accounts(&[(0, 9), (20, 150)]);
    let err = index
        .account_txs_in(1, 5, 100, None, false, 10)
        .expect_err("a gap at 10..=19");
    assert_eq!(not_covered(&err), Some((Table::Acct, 10)), "{err:?}");
    // Each side of the gap is answerable alone.
    assert_eq!(
        index
            .account_txs_in(1, 0, 9, None, false, 10)
            .expect("left"),
        vec![(p(5, 0), 1), (p(5, 3), 2)]
    );
    assert_eq!(
        index
            .account_txs_in(1, 20, 150, None, false, 10)
            .expect("right")
            .len(),
        4
    );
}

#[test]
fn account_txs_in_returns_only_the_range_and_pages_both_ways() {
    let (_d, index) = with_accounts(&[(0, 200)]);
    // Blocks 50..=100 hold three of user 1's transactions; user 2's, also at block 50, must never appear.
    let want = [p(50, 1), p(99, 0), p(100, 2)];
    for newest_first in [false, true] {
        let mut expected: Vec<Pos> = want.to_vec();
        if newest_first {
            expected.reverse();
        }
        let all = index
            .account_txs_in(1, 50, 100, None, newest_first, 100)
            .expect("all");
        assert_eq!(all.iter().map(|e| e.0).collect::<Vec<_>>(), expected);
        // One at a time, each page starting strictly after the cursor.
        let mut got = Vec::new();
        let mut cursor = None;
        loop {
            let page = index
                .account_txs_in(1, 50, 100, cursor, newest_first, 1)
                .expect("page");
            let Some(last) = page.last() else { break };
            cursor = Some(last.0);
            got.extend(page.iter().map(|e| e.0));
        }
        assert_eq!(got, expected, "newest_first={newest_first}");
    }
    // The count of logs rides along.
    assert_eq!(
        index
            .account_txs_in(1, 99, 99, None, true, 10)
            .expect("one block"),
        vec![(p(99, 0), 4)]
    );
}

#[test]
fn a_cursor_outside_the_range_starts_at_the_range_edge_not_beyond_it() {
    let (_d, index) = with_accounts(&[(0, 200)]);
    // Newest first with a cursor above the range: the page is the range's newest, not empty and not leaking.
    let page = index
        .account_txs_in(1, 50, 100, Some(p(150, 0)), true, 10)
        .expect("above");
    assert_eq!(
        page.iter().map(|e| e.0).collect::<Vec<_>>(),
        vec![p(100, 2), p(99, 0), p(50, 1)]
    );
    // Oldest first with a cursor below the range.
    let page = index
        .account_txs_in(1, 50, 100, Some(p(5, 0)), false, 10)
        .expect("below");
    assert_eq!(
        page.iter().map(|e| e.0).collect::<Vec<_>>(),
        vec![p(50, 1), p(99, 0), p(100, 2)]
    );
    // A cursor past the end in the direction of travel leaves nothing.
    assert!(
        index
            .account_txs_in(1, 50, 100, Some(p(100, 2)), false, 10)
            .expect("after the last")
            .is_empty()
    );
    assert!(
        index
            .account_txs_in(1, 50, 100, Some(p(50, 1)), true, 10)
            .expect("before the first")
            .is_empty()
    );
}

#[test]
fn a_hash_lookup_carries_the_ranges_txh_covers() {
    let (_d, index) = open();
    let hash = B256::repeat_byte(7);

    // Nothing covered: a miss says so, with no ranges.
    let none = index.tx_candidates_covered(hash).expect("lookup");
    assert!(none.positions.is_empty());
    assert!(none.coverage.is_empty());

    let mut b = index.batch();
    b.txh(&hash, p(10, 4));
    index
        .write(b, &[(Table::Txh, 0, 99), (Table::Txh, 200, 299)])
        .expect("write");
    let found = index.tx_candidates_covered(hash).expect("found");
    assert_eq!(found.positions, vec![p(10, 4)]);
    assert_eq!(found.coverage, vec![(0, 99), (200, 299)]);

    // A hash that is not there: empty, and the ranges tell where "not there" holds.
    let miss = index
        .tx_candidates_covered(B256::repeat_byte(8))
        .expect("miss");
    assert!(miss.positions.is_empty());
    assert_eq!(miss.coverage, vec![(0, 99), (200, 299)]);
}
