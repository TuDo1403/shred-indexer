//! The generic event-log history for RISEx: its reducer, its contracts label, and what the reducer reports
//! per transaction while a block is applied.

use std::path::Path;

use rise_source::Block;
use risex_history::HistoryError;
use risex_state::{CONTRACTS_TAG, reduce::Inexact};

use crate::Risex;

/// The history of a log of RISEx blocks.
pub type History = risex_history::History<Risex>;

/// Opens the history of the log directory `dir`: only the segments of the contracts version the RISEx state
/// implements carry state, so that label is the one place the pairing of reducer and label is made.
pub fn open(dir: &Path) -> Result<History, HistoryError> {
    History::open(dir, CONTRACTS_TAG)
}

/// A position the reducer could not make exact, and the transaction that made it so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InexactAt {
    /// The transaction's index in its block.
    pub tx_index: u32,
    /// The market.
    pub market: u16,
    /// The user whose position it is.
    pub user: u32,
    /// Why it is not exact.
    pub why: Inexact,
}

/// What the reducer reported while a block was applied.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BlockReport {
    /// The reducer's errors, each with its transaction's index.
    pub errors: Vec<(u32, String)>,
    /// The positions it could not make exact, in transaction order.
    pub inexact: Vec<InexactAt>,
}

/// Applies `block` as the live reducer does, and returns the reducer's errors, each with its transaction's
/// index, and the positions it could not make exact, each with its transaction. What the live reducer reads
/// off the state after each transaction, the markets it opened and those positions, is taken here too: both
/// are part of the encoded state, so a state that kept them would differ from the one the live run wrote.
/// It works on the state directly, not through `Dapp::apply`, whose rows are capped.
pub fn apply_block_reporting(risex: &mut Risex, block: &Block, upto: Option<u32>) -> BlockReport {
    let mut report = BlockReport::default();
    risex_history::apply_block_with(risex, block, upto, |risex, tx| {
        let state = &mut risex.state;
        report.errors.extend(
            state
                .apply_tx(&tx.logs)
                .errors
                .into_iter()
                .map(|error| (tx.tx_index, error.to_string())),
        );
        state.opened_markets();
        report
            .inexact
            .extend(
                state
                    .take_inexact()
                    .into_iter()
                    .map(|(market, user, why)| InexactAt {
                        tx_index: tx.tx_index,
                        market,
                        user,
                        why,
                    }),
            );
    });
    report
}
