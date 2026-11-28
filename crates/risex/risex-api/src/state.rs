//! The state queries of [`View`]: an account's state at a point (from the index's history tables, or by replay),
//! and the walk over the covered pieces of the timeline that finds an account's transactions.

use rise_history::HistoryError;
use rise_log::LogError;
use risex_index::{IndexError, Pos, tx_in_block};

use crate::{
    AccountId, AccountStateOut, ApiError, InexactOut, PageQuery, Point, Replay,
    json::{account_view_json, address_text},
    source::{Plan, View, asked, index_error, internal},
    stored,
    tail::{Tail, from_tail},
    work::Work,
};

impl View {
    /// An account's state at the end of `at.block`, or after transaction `at.tx` of it, from the state
    /// engine: exact, or [`ApiError::NotCovered`] naming the block and listing the ranges that have state.
    ///
    /// # Errors
    /// `NotCovered` before an anchor, in a gap, at or after a stop or past the head; `NotFound` when the
    /// account is not registered at that point; `Busy` or `Internal`.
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
                view: account_view_json(&stored.view),
                inexact: self.inexact(stored.user, at)?,
            });
        }
        let mut work = Work::new(&self.shared, usize::MAX);
        work.heavy()?;
        let covered = || {
            self.set
                .state
                .iter()
                .map(|r| (r.anchor, r.last))
                .collect::<Vec<_>>()
        };
        let reached = self
            .set
            .history
            .state_at(at.block, at.tx)
            .map_err(|e| match e {
                HistoryError::NoState { block, .. }
                | HistoryError::Log(LogError::Gap { block }) => ApiError::NotCovered {
                    block,
                    covered: covered(),
                },
                other => internal(other),
            })?;
        let state = &reached.state;
        let missing = |what: String| ApiError::NotFound {
            what,
            covered: covered(),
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
            view: account_view_json(&view),
            inexact: self.inexact(user, at)?,
        })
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
                        1 => "taker_flip",
                        2 => "isolated_maker_credit",
                        _ => "resting_gap",
                    },
                })
                .collect(),
        ))
    }

    /// `want` positions of `user` after the cursor in the order asked for, walking the covered pieces from the
    /// newest (or the oldest) and the tail in its place among them.
    pub(crate) fn positions(
        &self,
        user: u32,
        q: &PageQuery,
        (lo, hi): (u64, u64),
        plan: &Plan,
        tail: Option<&Tail>,
        want: usize,
    ) -> Result<Vec<(Pos, u8)>, ApiError> {
        let mut pieces: Vec<(u64, u64, bool)> =
            plan.indexed.iter().map(|r| (r.0, r.1, false)).collect();
        pieces.extend(plan.tail.map(|r| (r.0, r.1, true)));
        pieces.sort_unstable();
        if q.newest_first {
            pieces.reverse();
        }
        let mut out: Vec<(Pos, u8)> = Vec::new();
        for (from, to, is_tail) in pieces {
            let Some((from, to)) = asked((from, to), (lo, hi), q) else {
                continue;
            };
            if out.len() == want {
                break;
            }
            let room = want - out.len();
            if is_tail {
                if let Some(tail) = tail {
                    out.extend(from_tail(tail, user, (from, to), q, room));
                }
            } else {
                let got = self
                    .index()?
                    .account_txs_in(user, from, to, q.cursor, q.newest_first, room)
                    .map_err(index_error)?;
                out.extend(got);
            }
        }
        Ok(out)
    }
}
