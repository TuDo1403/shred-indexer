//! The state query of [`View`]: an account's state at a point, from the index's history tables or by replay.

use rise_history::HistoryError;
use rise_log::LogError;
use risex_index::{IndexError, Pos, tx_in_block};
use risex_state::reduce::Inexact;

use crate::{
    AccountId, AccountStateOut, ApiError, InexactOut, Point, Replay,
    json::{account_view_json, address_text},
    source::{View, index_error, internal},
    stored,
    work::Work,
};

impl View {
    /// An account's state at the end of `at.block`, or after transaction `at.tx` of it, from the state
    /// engine: exact, or [`ApiError::NotCovered`] naming the block and listing the ranges this build holds.
    ///
    /// # Errors
    /// `BadRequest` for user 0; `NotCovered` before an anchor, from a hole in the log to the next anchor or the head (a
    /// state range ends at a hole), at or after a stop, past the head, in the range of an anchor another reducer wrote
    /// (this build cannot read it), or for a transaction of an anchor block (only the state at its end exists);
    /// `NotFound` when the account is not registered at that point; `Busy` or `Internal`.
    pub fn account_state(&self, id: AccountId, at: Point) -> Result<AccountStateOut, ApiError> {
        if id == AccountId::User(0) {
            return Err(ApiError::BadRequest("user ids start at 1".to_owned()));
        }
        // A point the history tables cover is read: no replay, so no heavy permit.
        // The lock is released before `inexact` takes it again.
        let stored = stored::read(&*self.index()?, &self.set.state, id, at).map_err(index_error)?;
        if let Some(stored) = stored {
            return Ok(AccountStateOut {
                as_of: at,
                block_hash: format!("{:#x}", stored.hash),
                timestamp: stored.timestamp,
                user: stored.user,
                address: address_text(&stored.address),
                replay: Replay {
                    from: at.block,
                    blocks: 0,
                },
                view: account_view_json(&stored.view, stored.spot.as_ref()),
                inexact: self.inexact(stored.user, at)?,
            });
        }
        // A block no held range holds is answered before the permit, which only a replay needs: a burst of replays that
        // took every permit would otherwise turn this answer into `Busy`, which a client retries.
        let range = self
            .set
            .history
            .range_for(at.block, at.tx)
            .map_err(|e| self.refused(e, at.block))?;
        if !self
            .set
            .state
            .iter()
            .any(|held| held.anchor == range.anchor)
        {
            return Err(self.not_covered(at.block));
        }
        let mut work = Work::new(&self.shared, usize::MAX);
        work.heavy()?;
        let reached = self
            .set
            .history
            .state_at_in(range, at.block, at.tx)
            .map_err(|e| self.refused(e, at.block))?;
        let state = &reached.state;
        let missing = |what: String| ApiError::NotFound {
            what,
            covered: self.covered(),
            pending: None,
        };
        let (user, address) = match id {
            AccountId::User(user) => (
                user,
                state.account(user).ok_or_else(|| {
                    missing(format!(
                        "user {user} is not registered at block {}",
                        at.block
                    ))
                })?,
            ),
            AccountId::Address(a) => (
                state.user_id(&a).ok_or_else(|| {
                    missing(format!(
                        "{} is not registered at block {}",
                        address_text(&a),
                        at.block
                    ))
                })?,
                a,
            ),
        };
        let view = risex_views::account_view(state, user);
        let spot = risex_views::spot_amounts(state, user);
        Ok(AccountStateOut {
            as_of: Point {
                block: reached.block,
                tx: reached.tx_index,
            },
            block_hash: format!("{:#x}", reached.hash),
            timestamp: reached.timestamp,
            user,
            address: address_text(&address),
            replay: Replay {
                from: reached.from,
                blocks: reached.replayed,
            },
            view: account_view_json(&view, spot.as_ref()),
            inexact: self.inexact(user, at)?,
        })
    }

    /// The held ranges, as the answers list them.
    fn covered(&self) -> Vec<(u64, u64)> {
        self.set.state.iter().map(|r| (r.anchor, r.last)).collect()
    }

    /// The answer for a point no held range answers, naming `block` and listing the held ranges.
    fn not_covered(&self, block: u64) -> ApiError {
        ApiError::NotCovered {
            block,
            covered: self.covered(),
        }
    }

    /// What the engine's refusal of the state at `asked` is to a client: no state there, or a fault.
    fn refused(&self, error: HistoryError, asked: u64) -> ApiError {
        match error {
            HistoryError::NoState { block, .. } | HistoryError::Log(LogError::Gap { block }) => {
                self.not_covered(block)
            }
            // An anchor this build cannot read leaves its range with no state to answer from, as no range does.
            other if other.other_reducer().is_some() => self.not_covered(asked),
            other => internal(other),
        }
    }

    /// The positions of `user` the reducer could not make exact from the anchor of the state range of `at` up
    /// to `at` itself (a mark made later in the same block is not a reason this state is inexact); `None`
    /// when `inex` does not cover them.
    fn inexact(&self, user: u32, at: Point) -> Result<Option<Vec<InexactOut>>, ApiError> {
        let Some(range) = self.set.state.iter().rev().find(|r| r.anchor <= at.block) else {
            return Ok(None);
        };
        let end = Pos {
            block: u32::try_from(at.block).unwrap_or(u32::MAX),
            tx: tx_in_block(at.tx),
        };
        let marks = match self.index()?.inexact(user, range.anchor + 1, at.block) {
            Ok(marks) => marks,
            Err(IndexError::NotCovered { .. }) => return Ok(None),
            Err(e) => return Err(index_error(e)),
        };
        Ok(Some(
            marks
                .iter()
                .filter(|m| m.pos <= end)
                .map(|m| InexactOut {
                    block: m.pos.block,
                    tx: m.pos.tx,
                    market: m.market,
                    reason: match m.reason {
                        Inexact::TakerFlip => "taker_flip",
                        Inexact::IsolatedMakerCredit => "isolated_maker_credit",
                        Inexact::RestingGap => "resting_gap",
                    },
                })
                .collect(),
        ))
    }
}
