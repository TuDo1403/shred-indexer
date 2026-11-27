use std::{future::Future, time::Duration};

use alloy::primitives::B256;
use rise_history::CheckVerdict;
use tracing::warn;

use crate::glue::BookConfigs;
use rise_engine::drive::FETCH_TIMEOUT;

/// Attempts of a call to the node before it counts as unanswered.
const GRID_ATTEMPTS: u32 = 5;

/// The most one confirmation or read holds its caller, all attempts together: in a run, the sealed blocks queue up
/// behind it.
const GRID_TOTAL: Duration = Duration::from_secs(10);

/// A confirmation that took longer than this is logged.
const GRID_SLOW: Duration = Duration::from_secs(1);

/// Asks the node until `ask` answers, at most [`GRID_ATTEMPTS`] times and [`GRID_TOTAL`] altogether, waiting 200 ms
/// and then twice as long between attempts. In a run the sealed side waits for this, and the pending side only
/// through a full queue or a rollback: a call that is never answered must not hold them for ever, and one attempt
/// never takes the whole budget (a call that hangs is asked again). The last failure when none answered.
pub(crate) async fn retry_bounded<T, Fut: Future<Output = eyre::Result<T>>>(
    mut ask: impl FnMut() -> Fut,
) -> eyre::Result<T> {
    let deadline = tokio::time::Instant::now() + GRID_TOTAL;
    let mut delay = Duration::from_millis(200);
    let mut last = eyre::eyre!("no attempt was made");
    for attempt in 0..GRID_ATTEMPTS {
        if attempt != 0 {
            tokio::time::sleep(
                delay.min(deadline.saturating_duration_since(tokio::time::Instant::now())),
            )
            .await;
            delay *= 2;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let limit = FETCH_TIMEOUT.min(GRID_TOTAL / 3).min(left);
        match tokio::time::timeout(limit, ask()).await {
            Ok(Ok(answer)) => return Ok(answer),
            Ok(Err(error)) => last = error,
            Err(_) => last = eyre::eyre!("no answer within {limit:?}"),
        }
    }
    Err(last)
}

/// Confirms that the order book stores `grid` for `market` at the block with hash `block`: an
/// `OpenMarket` event carries the grid of one argument and the contract stores another's (R§5.3). The node not
/// answering is an `Abort`, not a `Stop`: it says nothing of the grid.
pub(crate) async fn confirm_grid(
    books: &impl BookConfigs,
    market: u16,
    grid: (u64, u64),
    block: B256,
) -> CheckVerdict {
    let started = tokio::time::Instant::now();
    let asked = retry_bounded(|| books.book_config(market, block)).await;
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
