//! The storage words a mark needs, read from the node at a sealed block.
//!
//! The sealed side sees receipts and no storage, so a mark it raises is settled from the contracts' storage
//! at the end of the block. The block is named by hash, so the words are those of the block that was applied
//! and never of another; a node that does not serve it yet is asked again, as the grid check does, and when
//! it never does the mark stays.

use std::{collections::HashMap, time::Duration};

use alloy::primitives::{Address, B256, U256};
use futures_util::future::try_join_all;

use crate::{
    glue::BookConfigs,
    grid::{GRID_ATTEMPTS, GRID_TOTAL},
};
use rise_engine::drive::FETCH_TIMEOUT;

/// The word of every slot in `wanted` at the block with hash `block`. One slot that cannot be read fails
/// the lot, since a patch from some of the words of a field is no better than none.
pub(crate) async fn read_words(
    books: &impl BookConfigs,
    wanted: &[(Address, U256)],
    block: B256,
) -> eyre::Result<HashMap<(Address, U256), U256>> {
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
        let reads = try_join_all(wanted.iter().map(|&(contract, slot)| async move {
            Ok::<_, eyre::Report>((
                (contract, slot),
                books.storage_word(contract, slot, block).await?,
            ))
        }));
        match tokio::time::timeout(limit, reads).await {
            Ok(Ok(words)) => return Ok(words.into_iter().collect()),
            Ok(Err(error)) => last = error,
            Err(_) => last = eyre::eyre!("no answer within {limit:?}"),
        }
    }
    Err(last)
}
