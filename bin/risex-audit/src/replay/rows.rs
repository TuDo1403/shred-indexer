use alloy::primitives::{Address, B256};
use serde::Serialize;

/// One market's prices at the end of the window: the mirror against `getPerpsPrices`, each as
/// `[index, mark, bid, ask]`. `None` is "no mark": the view reverted.
#[derive(Debug, Serialize)]
pub(super) struct MarkRow {
    pub(super) market: u16,
    pub(super) mirrored: Option<[String; 4]>,
    pub(super) view: Option<[String; 4]>,
    pub(super) equal: bool,
}

/// How many of `marks` differ from the view: the count that `ReplayTotals::mark_differing` carries.
pub(super) fn marks_differing(marks: &[MarkRow]) -> u64 {
    marks.iter().filter(|m| !m.equal).count() as u64
}

/// One account's margin numbers at the end of the window, the mirror against the views.
#[derive(Debug, Serialize)]
pub(super) struct MarginRow {
    pub(super) block: u64,
    pub(super) user: u32,
    pub(super) account: Address,
    /// The account's active markets.
    pub(super) markets: Vec<u16>,
    /// Why nothing was compared: an input the mirror does not hold.
    pub(super) skipped: Option<String>,
    /// `[name, mirrored, view]` of each compared number.
    pub(super) numbers: Vec<[String; 3]>,
    /// The liquidation predicate on the mirrored Cross balance and maintenance margin. No view returns it.
    pub(super) health: String,
    /// How many of `numbers` differ.
    pub(super) differing: usize,
}

/// A book the reducer dropped: the transaction and the error it reported.
#[derive(Debug, Serialize)]
pub(super) struct BookFailure {
    pub(super) tx: B256,
    pub(super) block: u64,
    pub(super) market: u16,
    pub(super) error: String,
}

/// One user's projection in one market, mirror against the contract's views.
#[derive(Debug, Serialize)]
pub(super) struct ProjectionRow {
    /// The block whose end state was compared.
    pub(super) block: u64,
    pub(super) market: u16,
    pub(super) user: u32,
    /// Chunks the mirror projects.
    pub(super) chunks: usize,
    /// Chunks `getProjectedFillChunksV2` returned.
    pub(super) view_chunks: usize,
    pub(super) chunks_equal: bool,
    /// `None` when neither side has a chunk: the position was not fetched.
    pub(super) position_equal: Option<bool>,
    /// False for an Isolated position whose resting gaps the mirror does not know: its margin balance was
    /// left out of the comparison.
    pub(super) exact: bool,
    pub(super) differences: Vec<String>,
}

/// The counts that decide the `replay` command's exit code.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReplayTotals {
    /// Transactions with a settled-state value that differs from storage.
    pub mismatching: u64,
    /// Transactions with a reducer error or a missing slot.
    pub errors: u64,
    /// Books the reducer dropped.
    pub book_errors: u64,
    /// `OracleData` checkpoints the mirrored mark failed.
    pub mark_errors: u64,
    /// Book fields that differ from storage at the end block.
    pub book_diffs: u64,
    /// Accounts whose gaps differ from storage at the end block.
    pub gap_diffs: u64,
    /// Oracle parts that differ from storage at the end block.
    pub oracle_diffs: u64,
    /// Markets whose end-of-window prices differ from `getPerpsPrices`.
    pub mark_differing: u64,
    /// Sampled accounts whose margin numbers were compared: a run that compared none checked no margin.
    pub margin_compared: u64,
    /// Margin numbers that differ from the views.
    pub margin_differing: u64,
    /// Projections whose chunk list or position differs from the views.
    pub projection_differing: u64,
    /// Markets listed.
    pub markets: u64,
    /// Of those, the ones whose book was held to the end. The book of any other was never compared.
    pub books_held: u64,
}

impl ReplayTotals {
    /// Whether the command exits non-zero.
    pub const fn failed(&self) -> bool {
        self.mismatching != 0
            || self.errors != 0
            || self.book_errors != 0
            || self.mark_errors != 0
            || self.book_diffs != 0
            || self.gap_diffs != 0
            || self.oracle_diffs != 0
            || self.mark_differing != 0
            || self.margin_compared == 0
            || self.margin_differing != 0
            || self.projection_differing != 0
            || self.books_held < self.markets
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(market: u16, equal: bool) -> MarkRow {
        MarkRow {
            market,
            mirrored: None,
            view: None,
            equal,
        }
    }

    /// The totals as `replay` builds them from its mark rows, with every other count clean.
    fn totals(marks: &[MarkRow]) -> ReplayTotals {
        ReplayTotals {
            mark_differing: marks_differing(marks),
            margin_compared: 1,
            ..ReplayTotals::default()
        }
    }

    #[test]
    fn a_mark_that_differs_from_the_view_fails_the_run() {
        let both = [mark(1, true), mark(2, false)];
        assert_eq!(totals(&both).mark_differing, 1);
        assert!(totals(&both).failed());
        let equal = [mark(1, true), mark(2, true)];
        assert_eq!(totals(&equal).mark_differing, 0);
        assert!(!totals(&equal).failed());
    }
}
