//! Inclusive block ranges: what coverage is kept, asked and combined with. The lists these take are ascending
//! and disjoint, as a table's coverage is; [`merge`] makes any list so.

/// The parts that lie in both lists.
#[must_use]
pub fn intersect(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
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
#[must_use]
pub fn merge(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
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

/// The one range from the first block of `ranges` to its last, or none when `ranges` is empty. It is an `Option` so
/// that no list is made: `Option::as_slice` is the one-element list `subtract` takes, so
/// `subtract(span(r).as_slice(), r)` is the holes between the ranges of `r`, as the read layer and
/// `risex-audit log stat` list those of the log. The backfill's gaps are wider: it subtracts the log from its floor
/// and ceiling.
#[must_use]
pub fn span(ranges: &[(u64, u64)]) -> Option<(u64, u64)> {
    Some((ranges.first()?.0, ranges.last()?.1))
}

/// The parts of `a` that `b` lacks.
#[must_use]
pub fn subtract(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    'ranges: for &(from, to) in a {
        let mut next = from;
        for &(b0, b1) in b {
            if b1 < next || b0 > to {
                continue;
            }
            if b0 > next {
                out.push((next, b0 - 1));
            }
            // A covered range that ends at the top leaves nothing after it.
            match b1.checked_add(1) {
                Some(after) if after <= to => next = after,
                _ => continue 'ranges,
            }
        }
        if next <= to {
            out.push((next, to));
        }
    }
    out
}

/// The first block of `from..=to` that `covered` lacks, or `None` when one range of it holds all of it.
#[must_use]
pub fn first_outside(covered: &[(u64, u64)], from: u64, to: u64) -> Option<u64> {
    match covered.iter().find(|r| r.0 <= from && from <= r.1) {
        None => Some(from),
        Some(r) if r.1 < to => Some(r.1 + 1),
        Some(_) => None,
    }
}
