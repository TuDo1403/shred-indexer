//! The storage words a mark needs, read from the node at a sealed block.
//!
//! The sealed side sees receipts and no storage, so a mark it raises is settled from the contracts' storage
//! at the end of the block. The block is named by hash, so the words are those of the block that was applied
//! and never of another; a node that does not serve it yet is asked again, as the grid check does, and when
//! it never does the mark stays.

use std::collections::HashMap;

use alloy::primitives::{Address, B256, U256};
use futures_util::future::try_join_all;

use crate::{glue::BookConfigs, grid::retry_bounded};

/// The word of every slot in `wanted` at the block with hash `block`. One slot that cannot be read fails
/// the lot, since a patch from some of the words of a field is no better than none.
pub(crate) async fn read_words(
    books: &impl BookConfigs,
    wanted: &[(Address, U256)],
    block: B256,
) -> eyre::Result<HashMap<(Address, U256), U256>> {
    retry_bounded(|| {
        try_join_all(wanted.iter().map(|&(contract, slot)| async move {
            Ok::<_, eyre::Report>((
                (contract, slot),
                books.storage_word(contract, slot, block).await?,
            ))
        }))
    })
    .await
    .map(|words| words.into_iter().collect())
}
