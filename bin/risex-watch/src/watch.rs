//! What the first consumer reports at each commit: the verdict changes the mirror's shard made, and the
//! accounts whose balance crossed zero. Pure: it reads the shard and keeps one set; the program around it
//! (`main.rs`) does the I/O.
//!
//! A balance below zero is not a verdict. A unit with `balance < margin` is liquidatable and one at or below
//! the closeout threshold is closeout, but neither says the balance is negative, and the shard reports a
//! change only when the verdict moves. So after each commit the watcher computes the balance of every unit of
//! the accounts that can have changed, from the shard's own record and rows (`risex_risk::verdicts`, the
//! arithmetic the monitor uses), and reports a unit when it enters or leaves the set of those below zero.
//! The accounts that can have changed: the ones whose records came with the commit; the ones the shard lists as
//! not healthy (a healthy unit has `balance >= margin >= 0`, so a mark move that takes an account below zero
//! makes it unhealthy first or at the same time); and the ones last seen below zero (so that a return above
//! zero is seen without a record).

use alloy::primitives::{Address, I256, U256};
use risex_risk::{Change, Shard, UnitVerdict, Verdict, verdicts};
use risex_views::At;
use std::collections::{BTreeMap, BTreeSet};

/// What a [`Line`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The unit's verdict changed to this; the balance and margin are `None` for [`Verdict::Unknown`] and for
    /// a unit that no longer exists.
    Verdict {
        /// The new verdict.
        verdict: Verdict,
        /// The unit's balance.
        balance: Option<I256>,
        /// The unit's maintenance margin.
        margin: Option<U256>,
    },
    /// The unit's balance went below zero (`below`) or came back to zero or above.
    BelowZero {
        /// Whether it is below zero now.
        below: bool,
        /// The balance now, `None` when it is unknown or the unit is gone.
        balance: Option<I256>,
    },
}

/// One line of output: a change at a commit, of one unit of one account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    /// The transaction whose commit this is.
    pub at: At,
    /// The account.
    pub user: u32,
    /// Its address.
    pub address: Address,
    /// The Isolated position's market; `None` for the Cross unit.
    pub market: Option<u16>,
    /// What changed.
    pub kind: Kind,
}

impl Line {
    /// The line as one JSON object; `lag_us` is the reader's clock minus the writer's at the commit.
    pub fn json(&self, lag_us: u64) -> String {
        let mut line = serde_json::json!({
            "at": {"block": self.at.block, "tx": self.at.tx},
            "user": self.user,
            "address": self.address.to_string(),
            "market": self.market,
            "lag_us": lag_us,
        });
        let fields = match self.kind {
            Kind::Verdict {
                verdict,
                balance,
                margin,
            } => serde_json::json!({
                "verdict": format!("{verdict:?}"),
                "balance": balance.map(|v| v.to_string()),
                "margin": margin.map(|v| v.to_string()),
            }),
            Kind::BelowZero { below, balance } => serde_json::json!({
                "below_zero": below,
                "balance": balance.map(|v| v.to_string()),
            }),
        };
        if let (Some(line), Some(fields)) = (line.as_object_mut(), fields.as_object()) {
            line.extend(fields.clone());
        }
        line.to_string()
    }
}

/// Follows the units below zero across commits.
#[derive(Debug, Default)]
pub struct Watcher {
    /// The units last seen below zero, with their account's address.
    below: BTreeMap<(u32, Option<u16>), Address>,
    /// Buffers kept between commits.
    units: Vec<UnitVerdict>,
    users: Vec<u32>,
}

impl Watcher {
    /// The lines for one commit: first the verdict changes (`changes`, as the shard made them), then the units
    /// that crossed zero. `records` are the users whose records came with the commit.
    pub fn commit(
        &mut self,
        shard: &Shard,
        records: &[u32],
        changes: &[Change],
        at: At,
    ) -> Vec<Line> {
        let mut lines: Vec<Line> = changes
            .iter()
            .map(|change| Line {
                at,
                user: change.user,
                address: change.address,
                market: change.market,
                kind: Kind::Verdict {
                    verdict: change.verdict,
                    balance: change.balance,
                    margin: change.margin,
                },
            })
            .collect();
        let mut users = std::mem::take(&mut self.users);
        users.clear();
        users.extend_from_slice(records);
        users.extend(shard.units().into_iter().map(|(user, _, _)| user));
        users.extend(self.below.keys().map(|&(user, _)| user));
        users.sort_unstable();
        users.dedup();
        for &user in &users {
            self.account(shard, user, at, &mut lines);
        }
        self.users = users;
        lines
    }

    /// Compares one account's units below zero now with the set kept.
    fn account(&mut self, shard: &Shard, user: u32, at: At, lines: &mut Vec<Line>) {
        self.units.clear();
        let address = shard.record(user).map(|record| {
            verdicts(record, shard.table(), &mut self.units);
            record.address
        });
        let negative =
            |unit: &UnitVerdict| unit.balance.is_some_and(|balance| balance.is_negative());
        for unit in self.units.iter().filter(|unit| negative(unit)) {
            let key = (user, unit.market);
            if let (None, Some(address)) = (self.below.get(&key), address) {
                self.below.insert(key, address);
                lines.push(Line {
                    at,
                    user,
                    address,
                    market: unit.market,
                    kind: Kind::BelowZero {
                        below: true,
                        balance: unit.balance,
                    },
                });
            }
        }
        // What was below zero and is not now: the unit is healthy or unknown, or the account is gone.
        let gone: Vec<_> = self
            .below
            .range((user, None)..=(user, Some(u16::MAX)))
            .map(|(&key, &address)| (key, address))
            .filter(|&((_, market), _)| {
                // A unit whose balance is unknown now (its mark went) is not known to have come back: it
                // stays in the set. Only a unit known to be at or above zero, or no unit at all, leaves it.
                self.units
                    .iter()
                    .find(|unit| unit.market == market)
                    .is_none_or(|unit| unit.balance.is_some_and(|balance| !balance.is_negative()))
            })
            .collect();
        for ((_, market), address) in gone {
            self.below.remove(&(user, market));
            lines.push(Line {
                at,
                user,
                address,
                market,
                kind: Kind::BelowZero {
                    below: false,
                    balance: self
                        .units
                        .iter()
                        .find(|unit| unit.market == market)
                        .and_then(|unit| unit.balance),
                },
            });
        }
    }

    /// The units below zero in `shard` now, with their account's address and balance.
    fn negatives(&mut self, shard: &Shard) -> BTreeMap<(u32, Option<u16>), (Address, I256)> {
        let mut found = BTreeMap::new();
        for user in shard.users() {
            let Some(record) = shard.record(user) else {
                continue;
            };
            self.units.clear();
            verdicts(record, shard.table(), &mut self.units);
            for unit in &self.units {
                if let Some(balance) = unit.balance.filter(|balance| balance.is_negative()) {
                    found.insert((user, unit.market), (record.address, balance));
                }
            }
        }
        found
    }

    /// Starts from `shard`'s state, which a mirror that joined late holds: the units already below zero are the
    /// set, with no line, so that a unit that is below zero at the join is not reported as crossing when its
    /// account is next touched.
    pub fn seed(&mut self, shard: &Shard) {
        self.below = self
            .negatives(shard)
            .into_iter()
            .map(|(key, (address, _))| (key, address))
            .collect();
    }

    /// Starts again from `shard`'s state, which a mirror that rejoined after a lap holds, and says what changed
    /// below zero in the gap against the set kept: a unit that is below zero now and was not, and one that is
    /// not (a unit whose balance is unknown stays, as in [`Watcher::commit`]). Verdict changes in the gap
    /// are not reported: the mirror was not there to see them.
    pub fn reseed(&mut self, shard: &Shard, at: At) -> Vec<Line> {
        let now = self.negatives(shard);
        let keys: BTreeSet<(u32, Option<u16>)> =
            self.below.keys().chain(now.keys()).copied().collect();
        let mut lines = Vec::new();
        let mut next = BTreeMap::new();
        for key @ (user, market) in keys {
            match (self.below.get(&key), now.get(&key)) {
                (_, Some(&(address, balance))) => {
                    if !self.below.contains_key(&key) {
                        lines.push(Line {
                            at,
                            user,
                            address,
                            market,
                            kind: Kind::BelowZero {
                                below: true,
                                balance: Some(balance),
                            },
                        });
                    }
                    next.insert(key, address);
                }
                (Some(&address), None) => {
                    self.units.clear();
                    if let Some(record) = shard.record(user) {
                        verdicts(record, shard.table(), &mut self.units);
                    }
                    match self.units.iter().find(|unit| unit.market == market) {
                        // Unknown now: not known to have come back.
                        Some(unit) if unit.balance.is_none() => {
                            next.insert(key, address);
                        }
                        unit => lines.push(Line {
                            at,
                            user,
                            address,
                            market,
                            kind: Kind::BelowZero {
                                below: false,
                                balance: unit.and_then(|unit| unit.balance),
                            },
                        }),
                    }
                }
                (None, None) => {}
            }
        }
        self.below = next;
        lines
    }
}

/// The lag of every commit, in microseconds, in a fixed set of buckets: eight to each power of two (an exact
/// bucket for each of 0 to 7), so that a percentile is at most an eighth above the truth and the cost of a
/// record and of memory are fixed whatever the length of the run.
#[derive(Debug)]
pub struct Lag {
    buckets: [u64; 496],
    commits: u64,
    max: u64,
}

impl Default for Lag {
    fn default() -> Self {
        Self {
            buckets: [0; 496],
            commits: 0,
            max: 0,
        }
    }
}

impl Lag {
    const fn bucket(us: u64) -> usize {
        if us < 8 {
            return us as usize;
        }
        let exp = 63 - us.leading_zeros() as usize;
        8 + (exp - 3) * 8 + ((us >> (exp - 3)) & 7) as usize
    }

    /// The largest value that lands in bucket `index`.
    const fn top(index: usize) -> u64 {
        if index < 8 {
            return index as u64;
        }
        let (exp, sub) = ((index - 8) / 8 + 3, ((index - 8) % 8) as u64);
        ((8 + sub) << (exp - 3)) + ((1 << (exp - 3)) - 1)
    }

    /// Records one commit's lag.
    pub fn record(&mut self, us: u64) {
        self.buckets[Self::bucket(us)] += 1;
        self.commits += 1;
        self.max = self.max.max(us);
    }

    /// The top of the bucket the `per_mille` thousandth of the commits falls in, never above the maximum.
    fn percentile(&self, per_mille: u64) -> u64 {
        let rank = (self.commits * per_mille).div_ceil(1000).max(1);
        let mut seen = 0;
        for (index, &n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen >= rank {
                return Self::top(index).min(self.max);
            }
        }
        self.max
    }

    /// The commits counted and the lag's median, 99th and 99.9th percentile and maximum, as a JSON object.
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "commits": self.commits,
            "lag_us_p50": self.percentile(500),
            "lag_us_p99": self.percentile(990),
            "lag_us_p999": self.percentile(999),
            "lag_us_max": self.max,
        })
    }
}
