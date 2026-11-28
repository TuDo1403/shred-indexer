//! A read from the node at a block's hash is asked again when it fails or hangs, within a budget: the grid's
//! confirmation (`grid.rs`) and the mark's storage words (`storage.rs`) both go through [`retry_read`].

use std::{future::Future, time::Duration};

use rise_engine::drive::FETCH_TIMEOUT;

/// Attempts of a call to the node before it counts as unanswered.
const READ_ATTEMPTS: u32 = 5;

/// The most one confirmation or read holds its caller, all attempts together: in a run, the sealed blocks queue up
/// behind it.
const READ_TOTAL: Duration = Duration::from_secs(10);

/// Asks the node until `ask` answers, at most [`READ_ATTEMPTS`] times and [`READ_TOTAL`] altogether, waiting 200 ms
/// and then twice as long between attempts. In a run the sealed side waits for this, and the pending side only
/// through a full queue or a rollback: a call that is never answered must not hold them for ever, and one attempt
/// never takes the whole budget (a call that hangs is asked again). The last failure when none answered.
pub(crate) async fn retry_read<T, Fut: Future<Output = eyre::Result<T>>>(
    mut ask: impl FnMut() -> Fut,
) -> eyre::Result<T> {
    let deadline = tokio::time::Instant::now() + READ_TOTAL;
    let mut delay = Duration::from_millis(200);
    let mut last = eyre::eyre!("no attempt was made");
    for attempt in 0..READ_ATTEMPTS {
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
        let limit = FETCH_TIMEOUT.min(READ_TOTAL / 3).min(left);
        match tokio::time::timeout(limit, ask()).await {
            Ok(Ok(answer)) => return Ok(answer),
            Ok(Err(error)) => last = error,
            Err(_) => last = eyre::eyre!("no answer within {limit:?}"),
        }
    }
    Err(last)
}
