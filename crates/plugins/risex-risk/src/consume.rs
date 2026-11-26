//! The off-thread half: a shard of the accounts and the verdicts it keeps, as a worker.

use crate::{Change, Shard, Verdict};
use rise_plugin::{At, Effects, Frame, Worker};
use serde::{Serialize, Serializer};

use crate::extract::RiskItem;

/// One unit that is not healthy.
pub type Unit = (u32, Option<u16>, Verdict);

/// What a worker raises: one line of the verdicts' output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RiskOut {
    /// A unit whose verdict changed with one commit.
    Change {
        /// The worker.
        shard: usize,
        /// The transaction.
        at: At,
        /// The change.
        change: Change,
    },
    /// One unit of a full set: everything the worker holds that is not healthy.
    Unit {
        /// The worker.
        shard: usize,
        /// The transaction after which this is the state.
        at: At,
        /// The unit.
        unit: Unit,
    },
    /// The markets without a book, as of this transaction. In a full set it is the first row, written only while a
    /// market has no book: every Cross unit is unknown then and none is listed, so a reader that applies full sets
    /// must not take a Cross unit it finds absent for a healthy one. Outside a full set it is a change of that
    /// set, written whenever the worker's set of markets without a book changes, down to empty at the return, which
    /// ends the note a full set left.
    Bookless {
        /// The worker.
        shard: usize,
        /// The transaction after which this is the state.
        at: At,
        /// The markets without a book, ascending.
        markets: Vec<u16>,
        /// Whether the row is the head of a full set.
        full: bool,
    },
}

impl Serialize for RiskOut {
    /// The lines the verdicts' output has always had; built here, on the consumer's thread, and not where the
    /// verdict is found.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let line = match self {
            Self::Change { shard, at, change } => serde_json::json!({
                "shard": shard, "block": at.block, "tx": at.tx, "user": change.user,
                "address": change.address.to_string(), "market": change.market,
                "verdict": format!("{:?}", change.verdict),
                "balance": change.balance.map(|v| v.to_string()),
                "margin": change.margin.map(|v| v.to_string()),
            }),
            Self::Unit {
                shard,
                at,
                unit: (user, market, verdict),
            } => serde_json::json!({
                "full": true, "shard": shard, "block": at.block, "tx": at.tx, "user": user,
                "market": market, "verdict": format!("{verdict:?}"),
            }),
            Self::Bookless {
                shard,
                at,
                markets,
                full,
            } => {
                let mut line = serde_json::json!({
                    "shard": shard, "block": at.block, "tx": at.tx, "bookless": markets,
                });
                if *full {
                    line["full"] = true.into();
                }
                line
            }
        };
        line.serialize(serializer)
    }
}

/// The accounts of one shard and what they owe the monitor's output.
#[derive(Debug)]
pub struct RiskWorker {
    index: usize,
    shard: Shard,
    /// What the last commit changed, reused.
    changes: Vec<Change>,
    /// Verdict changes found, whether or not they reached the output.
    found: u64,
    /// Units checked by shards this worker had before its last reset.
    rechecks: u64,
    /// A reset came and no commit has: what the next one finds is the state, not changes, and the host sends
    /// the state as a full set.
    rebuilding: bool,
    /// The markets without a book at the last commit, as the output last said them.
    bookless: Vec<u16>,
}

impl RiskWorker {
    /// Worker `index`, with the wake filter when `wake`.
    pub fn new(index: usize, wake: bool) -> Self {
        Self {
            index,
            shard: Shard::with_wake(wake),
            changes: Vec::new(),
            found: 0,
            rechecks: 0,
            rebuilding: false,
            bookless: Vec::new(),
        }
    }

    /// The worker's shard keeps what each commit rechecked ([`Shard::keep_rechecked`]).
    #[must_use]
    pub(crate) fn keep_rechecked(mut self) -> Self {
        self.shard = self.shard.keep_rechecked();
        self
    }

    /// The shard: the records, the rows and the verdicts the worker holds.
    pub const fn shard(&self) -> &Shard {
        &self.shard
    }

    /// Verdict changes found.
    pub(crate) const fn changes(&self) -> u64 {
        self.found
    }

    /// Units checked so far, resets included.
    pub const fn rechecks(&self) -> u64 {
        self.rechecks + self.shard.rechecks()
    }

    fn commit(&mut self, at: At, fx: &mut Effects<RiskOut>) {
        self.shard.apply(Frame::Commit(at), &mut self.changes);
        // Compared as a set, not as whether it is empty: a second market losing its book is news too.
        let bookless = self.shard.table().bookless();
        let moved = !bookless.eq(self.bookless.iter().copied());
        if moved {
            self.bookless.clear();
            self.bookless.extend(self.shard.table().bookless());
        }
        if std::mem::take(&mut self.rebuilding) {
            self.changes.clear();
            return;
        }
        self.found += self.changes.len() as u64;
        let shard = self.index;
        if moved {
            fx.out.push(RiskOut::Bookless {
                shard,
                at,
                markets: self.bookless.clone(),
                full: false,
            });
        }
        fx.out.extend(
            self.changes
                .drain(..)
                .map(|change| RiskOut::Change { shard, at, change }),
        );
    }
}

impl Worker for RiskWorker {
    type Record = RiskItem;
    type Output = RiskOut;

    fn on(&mut self, frame: Frame<RiskItem>, fx: &mut Effects<RiskOut>) {
        match frame {
            Frame::Commit(at) => return self.commit(at, fx),
            Frame::Reset => {
                // The new shard counts from zero.
                self.rechecks += self.shard.rechecks();
                self.rebuilding = true;
            }
            _ => {}
        }
        self.shard.apply(frame, &mut self.changes);
    }

    fn full_output(&self, at: At, fx: &mut Effects<RiskOut>) {
        let shard = self.index;
        let markets = self.shard.bookless();
        if !markets.is_empty() {
            fx.out.push(RiskOut::Bookless {
                shard,
                at,
                markets,
                full: true,
            });
        }
        fx.out.extend(
            self.shard
                .units()
                .into_iter()
                .map(|unit| RiskOut::Unit { shard, at, unit }),
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::{Change, Verdict};
    use rise_plugin::At;

    use super::RiskOut;

    /// The verdicts' output has always had these lines: one object per row, with these keys.
    #[test]
    fn a_change_and_a_unit_are_the_lines_the_output_has_always_had() {
        let at = At { block: 7, tx: 2 };
        let change = RiskOut::Change {
            shard: 1,
            at,
            change: Change {
                user: 9,
                address: Default::default(),
                market: None,
                verdict: Verdict::Liquidatable,
                balance: None,
                margin: None,
            },
        };
        assert_eq!(
            serde_json::to_string(&change).unwrap(),
            concat!(
                r#"{"address":"0x0000000000000000000000000000000000000000","balance":null,"block":7,"#,
                r#""margin":null,"market":null,"shard":1,"tx":2,"user":9,"verdict":"Liquidatable"}"#
            )
        );
        let unit = RiskOut::Unit {
            shard: 0,
            at,
            unit: (9, Some(3), Verdict::Closeout),
        };
        assert_eq!(
            serde_json::to_string(&unit).unwrap(),
            r#"{"block":7,"full":true,"market":3,"shard":0,"tx":2,"user":9,"verdict":"Closeout"}"#
        );
        let bookless = |full| RiskOut::Bookless {
            shard: 0,
            at,
            markets: vec![2],
            full,
        };
        assert_eq!(
            serde_json::to_string(&bookless(true)).unwrap(),
            r#"{"block":7,"bookless":[2],"full":true,"shard":0,"tx":2}"#
        );
        assert_eq!(
            serde_json::to_string(&bookless(false)).unwrap(),
            r#"{"block":7,"bookless":[2],"shard":0,"tx":2}"#
        );
    }
}
