use std::time::Duration;

use alloy::primitives::B256;
use tracing::warn;

use crate::glue::BookConfigs;
use rise_engine::drive::FETCH_TIMEOUT;

/// Attempts of the `getBookConfig` call before a grid counts as unconfirmed.
pub(crate) const GRID_ATTEMPTS: u32 = 5;

/// The most the confirmation of one grid holds its caller, all attempts together: in a run, the sealed
/// blocks queue up behind it.
pub(crate) const GRID_TOTAL: Duration = Duration::from_secs(10);

/// A confirmation that took longer than this is logged.
const GRID_SLOW: Duration = Duration::from_secs(1);

/// Confirms that the order book stores `grid` for `market` at the block with hash `block`: an
/// `OpenMarket` event carries the grid of one argument and the contract stores another's (R§5.3).
pub(crate) async fn confirm_grid(
    books: &impl BookConfigs,
    market: u16,
    grid: (u64, u64),
    block: B256,
) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    let deadline = started + GRID_TOTAL;
    let mut delay = Duration::from_millis(200);
    let mut last = String::new();
    let mut outcome = None;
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
        // In a run the sealed side waits for this, and the pending side only through a full queue or a
        // rollback: a call that is never answered must not hold them for ever.
        // One attempt never takes the whole budget: a call that hangs is asked again.
        let limit = FETCH_TIMEOUT.min(GRID_TOTAL / 3).min(left);
        let answer = tokio::time::timeout(limit, books.book_config(market, block))
            .await
            .unwrap_or_else(|_| Err(eyre::eyre!("no answer within {limit:?}")));
        match answer {
            Ok(stored) if stored == grid => {
                outcome = Some(Ok(()));
                break;
            }
            Ok(stored) => {
                outcome = Some(Err(format!(
                    "market {market} was opened on the grid {grid:?} (step size, step price), the order \
                     book stores {stored:?}"
                )));
                break;
            }
            Err(error) => last = format!("{error:#}"),
        }
    }
    let held = started.elapsed();
    if held > GRID_SLOW {
        warn!(
            market,
            ?held,
            "confirming a market's grid held the sealed side"
        );
    }
    outcome.unwrap_or_else(|| {
        Err(format!(
            "the order book's grid of market {market} could not be read: {last}"
        ))
    })
}
