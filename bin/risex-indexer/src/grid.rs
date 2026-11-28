use std::time::Duration;

use alloy::primitives::B256;
use rise_history::CheckVerdict;
use tracing::warn;

use crate::{glue::NodeReads, reads::retry_read};

/// A confirmation that took longer than this is logged.
const GRID_SLOW: Duration = Duration::from_secs(1);

/// Confirms that the order book stores `grid` for `market` at the block with hash `block`: an
/// `OpenMarket` event carries the grid of one argument and the contract stores another's (R§5.3). The node not
/// answering is an `Abort`, not a `Stop`: it says nothing of the grid.
pub(crate) async fn confirm_grid(
    books: &impl NodeReads,
    market: u16,
    grid: (u64, u64),
    block: B256,
) -> CheckVerdict {
    let started = tokio::time::Instant::now();
    let asked = retry_read(|| books.book_config(market, block)).await;
    let held = started.elapsed();
    if held > GRID_SLOW {
        warn!(
            market,
            ?held,
            "confirming a market's grid held the sealed side"
        );
    }
    match asked {
        Ok(stored) if stored == grid => CheckVerdict::Ok,
        Ok(stored) => CheckVerdict::Stop(format!(
            "market {market} was opened on the grid {grid:?} (step size, step price), the order \
             book stores {stored:?}"
        )),
        Err(error) => CheckVerdict::Abort(format!(
            "the order book's grid of market {market} could not be read: {error:#}"
        )),
    }
}
