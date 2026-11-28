//! An account's state at a point the index's history tables cover, read instead of replayed: a few lookups
//! where the state engine replays up to a segment of blocks under a heavy permit. The answer is the replay's:
//! wherever the tables cannot say so, [`read`] says nothing and the caller replays.

use alloy::primitives::{Address, B256};
use rise_history::StateRange;
use risex_index::{Index, IndexError, Table, tx_in_block};
use risex_views::AccountView;

use crate::{AccountId, Point};

/// What the history tables answer for an account at a point.
pub(crate) struct Stored {
    pub(crate) hash: B256,
    pub(crate) timestamp: u64,
    pub(crate) user: u32,
    pub(crate) address: Address,
    pub(crate) view: AccountView,
}

/// The transaction index a point names: one past the last is the whole block, as it is for the replay.
pub(crate) fn tx_of(at: Point) -> u16 {
    tx_in_block(at.tx)
}

/// The account's state at `at`, or `None` where the tables are not enough and the replay must answer:
///
/// - the point is not inside a state range, or is the range's anchor block (an import, not a replayed block),
///   or `inex`, whose coverage the tables share, does not cover it from this range's anchor on (the open segment is
///   never indexed; a covered piece that predates a newer anchor waits for the builder to replay it again);
/// - a market has no book at the point: a view lists every such market as a leg of every account, which a
///   record does not follow;
/// - the account has no record at the point (never touched since the range's anchor, or an address not yet
///   registered), where only the replay can tell an empty account from an unknown one.
pub(crate) fn read(
    index: &Index,
    ranges: &[StateRange],
    id: AccountId,
    at: Point,
) -> Result<Option<Stored>, IndexError> {
    let Some(range) = ranges
        .iter()
        .rev()
        .find(|r| r.anchor < at.block && at.block <= r.last)
    else {
        return Ok(None);
    };
    let covered = index
        .coverage(Table::Inex)?
        .iter()
        // The piece must start after the anchor: one that spans a newer anchor was replayed from an older one.
        .any(|&(from, to)| range.anchor < from && from <= at.block && at.block <= to);
    let user = match id {
        AccountId::User(0) => None,
        AccountId::User(user) => Some(user),
        AccountId::Address(address) => index.user_of(address)?,
    };
    let (true, Some(user)) = (covered, user) else {
        return Ok(None);
    };
    let result = (|| {
        let (hash, timestamp) = index.header(at.block)?.ok_or(IndexError::NotCovered {
            table: Table::Inex,
            block: at.block,
        })?;
        // Values older than the anchor were made by the state range before it.
        let Some((record, view)) = index.view_at(user, at.block, at.tx, range.anchor)? else {
            return Ok(None);
        };
        let Some(address) = record.address else {
            return Ok(None);
        };
        if matches!(id, AccountId::Address(asked) if asked != address) {
            return Ok(None);
        }
        Ok(Some(Stored {
            hash,
            timestamp,
            user,
            address,
            view,
        }))
    })();
    // A block the replay pass has not been through yet is the replay's to answer, not an error.
    match result {
        Err(IndexError::NotCovered { .. }) => Ok(None),
        other => other,
    }
}
