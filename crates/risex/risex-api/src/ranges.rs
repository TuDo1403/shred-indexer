//! Where a block lies among the sealed segments. The arithmetic on coverage is `risex_index::ranges`.

/// The segment of `sealed` (ascending by first block, and possibly overlapping) that holds `block`: the last one
/// that starts at or before it, or, where segments overlap, the next one back that reaches it.
pub(crate) fn segment_of(sealed: &[(u64, u64)], block: u64) -> Option<(u64, u64)> {
    let starts = sealed.partition_point(|r| r.0 <= block);
    sealed[..starts]
        .iter()
        .rev()
        .find(|r| block <= r.1)
        .copied()
}

#[cfg(test)]
mod tests {
    use super::segment_of;

    #[test]
    fn a_block_is_found_in_its_segment_also_where_segments_overlap_or_leave_a_gap() {
        let sealed = [(10, 19), (20, 29), (25, 27), (40, 49)];
        assert_eq!(segment_of(&sealed, 10), Some((10, 19)));
        assert_eq!(segment_of(&sealed, 19), Some((10, 19)));
        assert_eq!(segment_of(&sealed, 20), Some((20, 29)));
        // The last segment that starts before block 28 does not reach it; the one before it does.
        assert_eq!(segment_of(&sealed, 28), Some((20, 29)));
        assert_eq!(segment_of(&sealed, 26), Some((25, 27)));
        assert_eq!(segment_of(&sealed, 30), None);
        assert_eq!(segment_of(&sealed, 9), None);
        assert_eq!(segment_of(&sealed, 50), None);
        assert_eq!(segment_of(&[], 1), None);
    }
}
