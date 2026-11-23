//! The segment cache: least recently used out, and never over its bytes.
#![allow(clippy::unwrap_used, missing_docs)]

use std::sync::Arc;

use risex_api::cache::SegmentCache;

fn empty() -> risex_api::cache::Blocks {
    Arc::new(Vec::new())
}

#[test]
fn the_least_recently_used_segment_leaves_first() {
    let cache = SegmentCache::new(100);
    cache.insert((1, 10), empty(), 40);
    cache.insert((11, 20), empty(), 40);
    // Using the first makes the second the oldest.
    assert!(cache.get((1, 10)).is_some());
    cache.insert((21, 30), empty(), 40);
    assert!(cache.contains((1, 10)));
    assert!(!cache.contains((11, 20)));
    assert!(cache.contains((21, 30)));
    assert_eq!(cache.held(), (80, 2));
}

#[test]
fn a_segment_larger_than_the_budget_is_not_kept_and_the_rest_stays() {
    let cache = SegmentCache::new(100);
    cache.insert((1, 10), empty(), 60);
    cache.insert((11, 20), empty(), 101);
    assert_eq!(cache.held(), (60, 1));
    assert!(cache.contains((1, 10)));
}

#[test]
fn a_segment_put_again_is_counted_once() {
    let cache = SegmentCache::new(100);
    cache.insert((1, 10), empty(), 60);
    cache.insert((1, 10), empty(), 30);
    assert_eq!(cache.held(), (30, 1));
}

#[test]
fn bytes_never_pass_the_budget_whatever_is_put_in() {
    let cache = SegmentCache::new(1_000);
    for i in 0..200u64 {
        cache.insert((i * 10, i * 10 + 9), empty(), 37 + i % 91);
        assert!(cache.held().0 <= 1_000, "after {i} puts");
    }
}
