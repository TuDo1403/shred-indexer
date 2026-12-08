//! The arithmetic on coverage.

use risex_index::ranges::{first_outside, intersect, merge, span, subtract};

#[test]
fn merge_joins_what_overlaps_or_touches_and_sorts() {
    assert_eq!(
        merge(vec![(20, 29), (1, 5), (6, 9), (25, 40), (50, 50)]),
        vec![(1, 9), (20, 40), (50, 50)]
    );
    assert_eq!(merge(vec![(0, u64::MAX), (3, 4)]), vec![(0, u64::MAX)]);
    assert!(merge(Vec::new()).is_empty());
}

#[test]
fn subtract_keeps_the_parts_the_other_list_lacks() {
    let covered = [(5, 9), (20, 29)];
    assert_eq!(
        subtract(&[(1, 40)], &covered),
        vec![(1, 4), (10, 19), (30, 40)]
    );
    assert_eq!(subtract(&[(5, 9)], &covered), vec![]);
    assert_eq!(subtract(&[(7, 25)], &covered), vec![(10, 19)]);
    assert_eq!(
        subtract(&[(1, 3), (31, 33)], &covered),
        vec![(1, 3), (31, 33)]
    );
    assert_eq!(subtract(&[(1, 4)], &[]), vec![(1, 4)]);
}

#[test]
fn a_covered_range_that_ends_at_the_top_leaves_nothing_after_it() {
    assert_eq!(subtract(&[(10, u64::MAX)], &[(0, u64::MAX)]), vec![]);
    assert_eq!(subtract(&[(0, u64::MAX)], &[(10, u64::MAX)]), vec![(0, 9)]);
}

#[test]
fn intersect_lists_the_parts_in_both() {
    assert_eq!(
        intersect(&[(1, 10), (20, 30)], &[(5, 25)]),
        vec![(5, 10), (20, 25)]
    );
    assert!(intersect(&[(1, 2)], &[(3, 4)]).is_empty());
}

#[test]
fn first_outside_names_the_first_block_a_range_does_not_hold() {
    let covered = [(10, 19), (30, 39)];
    assert_eq!(first_outside(&covered, 10, 19), None);
    assert_eq!(first_outside(&covered, 12, 25), Some(20));
    assert_eq!(first_outside(&covered, 5, 12), Some(5));
    assert_eq!(first_outside(&covered, 25, 26), Some(25));
    assert_eq!(first_outside(&[], 1, 1), Some(1));
}

#[test]
fn span_less_the_ranges_lists_the_holes_between_them() {
    let held = [(1, 3), (7, 9), (20, 20)];
    assert_eq!(span(&held), Some((1, 20)));
    assert_eq!(
        subtract(span(&held).as_slice(), &held),
        vec![(4, 6), (10, 19)]
    );
    assert_eq!(subtract(span(&[(5, 8)]).as_slice(), &[(5, 8)]), vec![]);
    assert_eq!(span(&[]), None);
}
