//! Inclusive block ranges: the three operations coverage needs, on ascending, disjoint lists.

/// The parts that lie in both lists.
pub(crate) fn intersect(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for &(a0, a1) in a {
        for &(b0, b1) in b {
            let (from, to) = (a0.max(b0), a1.min(b1));
            if from <= to {
                out.push((from, to));
            }
        }
    }
    out.sort_unstable();
    out
}

/// Ranges that overlap or touch, merged, ascending.
pub(crate) fn merge(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (from, to) in ranges {
        match out.last_mut() {
            Some((_, end)) if from <= end.saturating_add(1) => *end = (*end).max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// The parts of `a` that `b` (merged) lacks.
pub(crate) fn subtract(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for &(from, to) in a {
        let mut next = from;
        for &(b0, b1) in b {
            if b1 < next || b0 > to {
                continue;
            }
            if b0 > next {
                out.push((next, b0 - 1));
            }
            next = b1.saturating_add(1);
            if next > to {
                break;
            }
        }
        if next <= to && next >= from {
            out.push((next, to));
        }
    }
    out
}

/// The first block of `from..=to` that the merged `covered` lacks, or `None` when one range holds all of it.
pub(crate) fn first_outside(covered: &[(u64, u64)], from: u64, to: u64) -> Option<u64> {
    match covered.iter().find(|r| r.0 <= from && from <= r.1) {
        None => Some(from),
        Some(r) if r.1 < to => Some(r.1 + 1),
        Some(_) => None,
    }
}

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
