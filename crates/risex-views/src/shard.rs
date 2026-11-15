//! A shard of the liquidatable monitor: the accounts whose user id maps to it, as risk records, and the
//! verdicts of their units.
//!
//! A shard never reads the state. It is a function of the ordered updates it is given, so it can be a call
//! on the loop's thread, a thread of its own, or later another machine fed the same updates. It computes
//! verdicts only through [`crate::verdicts`], which is the margin arithmetic the views use.

use crate::{
    publish::{At, Update},
    risk::{MarketTable, RiskRecord, UnitVerdict, Verdict, verdicts},
    wake::Wake,
};
use alloy::primitives::{Address, I256, U256};
use std::collections::{HashMap, HashSet};

/// A unit whose verdict changed. A unit that stops being unhealthy, or stops existing, changes to
/// [`Verdict::Healthy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// The account.
    pub user: u32,
    /// Its address, for whoever acts on it.
    pub address: Address,
    /// The Isolated position's market; `None` for the account's Cross unit.
    pub market: Option<u16>,
    /// The new verdict.
    pub verdict: Verdict,
    /// The unit's balance; `None` for [`Verdict::Unknown`] and for a unit that no longer exists.
    pub balance: Option<I256>,
    /// The unit's maintenance margin; `None` as the balance.
    pub margin: Option<U256>,
}

/// The accounts of one shard.
#[derive(Debug, Default)]
pub struct Shard {
    records: HashMap<u32, RiskRecord>,
    table: MarketTable,
    /// The accounts of this shard that have a leg in each market.
    holders: HashMap<u16, HashSet<u32>>,
    /// Per account, its units that are not healthy, unknown included. A unit not listed is healthy.
    tracked: HashMap<u32, Vec<UnitVerdict>>,
    /// Whether the table had a market without a book at the last commit. While it has, every Cross unit is
    /// unknown and none is tracked: the set of such markets is what is reported (see [`Shard::bookless`]).
    bookless: bool,
    bookless_changed: bool,
    suspect: Option<At>,
    dirty_users: Vec<u32>,
    /// Markets whose row changed since the last commit, and by how much the mark moved when that is the only
    /// thing that changed (`None`: something else did, and every holder is checked).
    dirty_markets: Vec<(u16, Option<U256>)>,
    /// The thresholds of step C, when it is on.
    wake: Option<Wake>,
    scratch: Vec<UnitVerdict>,
    rechecks: u64,
}

impl Shard {
    /// An empty shard.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty shard that, when `wake` is on, re-checks only the accounts a mark move can have changed.
    pub fn with_wake(wake: bool) -> Self {
        Self {
            wake: wake.then(Wake::default),
            ..Self::default()
        }
    }

    /// Applies one update. Records and market rows only note what changed; [`Update::Commit`], which ends the
    /// updates of one transaction, checks it, so that a verdict that exists only between two updates of one
    /// transaction is never reported. Pushes a [`Change`] for every unit whose verdict changed.
    pub fn apply(&mut self, update: Update, changes: &mut Vec<Change>) {
        match update {
            Update::Record(record) => self.set_record(record),
            Update::Market(row) => {
                // Only a mark that moved, with both marks known and nothing else changed, is a price move.
                let moved = self.table.get(row.market).and_then(|old| {
                    let (before, after) = (old.mark?, row.mark?);
                    let same = (
                        old.accumulated_funding,
                        old.maintenance_margin_factor,
                        old.has_book,
                    ) == (
                        row.accumulated_funding,
                        row.maintenance_margin_factor,
                        row.has_book,
                    );
                    same.then(|| before.abs_diff(after))
                });
                self.table.set(row);
                self.dirty_markets.push((row.market, moved));
            }
            Update::Suspect(at) => {
                self.suspect.get_or_insert(at);
            }
            Update::Settled => self.suspect = None,
            Update::Reset => *self = Self::with_wake(self.wake.is_some()),
            Update::Commit => self.commit(changes),
        }
    }

    /// Units not healthy now, unknown included, by `(user, market)`; the market `None` is the Cross unit.
    /// While a market has no book no Cross unit is listed.
    pub fn units(&self) -> Vec<(u32, Option<u16>, Verdict)> {
        let mut units: Vec<_> = self
            .tracked
            .iter()
            .flat_map(|(user, list)| {
                list.iter()
                    .map(move |unit| (*user, unit.market, unit.verdict))
            })
            .collect();
        units.sort_unstable_by_key(|&(user, market, _)| (user, market));
        units
    }

    /// The markets without a book, ascending. While there are any, every Cross unit is unknown.
    pub fn bookless(&self) -> Vec<u16> {
        self.table.bookless().collect()
    }

    /// The markets without a book, if they changed since the last call.
    pub fn take_bookless_change(&mut self) -> Option<Vec<u16>> {
        std::mem::take(&mut self.bookless_changed).then(|| self.bookless())
    }

    /// Since when the monitored state is suspect: the transaction of the first reducer error not yet settled.
    pub const fn suspect(&self) -> Option<At> {
        self.suspect
    }

    /// How many threshold entries step C holds, stale ones included; 0 when it is off.
    pub fn wake_entries(&self) -> usize {
        self.wake.as_ref().map_or(0, Wake::entries)
    }

    /// How many accounts the shard holds a record of.
    pub fn accounts(&self) -> usize {
        self.records.len()
    }

    /// How many times an account's units were checked, for a test or a report that counts the work.
    pub const fn rechecks(&self) -> u64 {
        self.rechecks
    }

    fn set_record(&mut self, record: RiskRecord) {
        let user = record.user;
        let old = self.records.insert(user, record);
        let new = &self.records[&user];
        for leg in old.iter().flat_map(|old| &old.legs) {
            if !new.legs.iter().any(|kept| kept.market == leg.market)
                && let Some(set) = self.holders.get_mut(&leg.market)
            {
                set.remove(&user);
            }
        }
        for leg in &new.legs {
            self.holders.entry(leg.market).or_default().insert(user);
        }
        self.dirty_users.push(user);
    }

    fn commit(&mut self, changes: &mut Vec<Change>) {
        let was = self.bookless;
        self.bookless = self.table.has_bookless();
        self.bookless_changed |= was != self.bookless;
        let mut users = std::mem::take(&mut self.dirty_users);
        let markets = std::mem::take(&mut self.dirty_markets);
        // The marks that moved, and nothing else of their rows: the thresholds say whom that wakes.
        let mut woken = Vec::new();
        for &(market, moved) in &markets {
            if let (Some(distance), Some(wake)) = (moved, self.wake.as_mut()) {
                wake.moved(market, distance, &mut woken);
            }
        }
        if was && !self.bookless {
            // The Cross units were all unknown and untracked; each has a verdict again.
            users.extend(self.records.keys().copied());
        } else {
            if !was && self.bookless {
                self.tracked.retain(|_, list| {
                    list.retain(|unit| unit.market.is_some());
                    !list.is_empty()
                });
            }
            users.extend(woken);
            // Any other change of a market is a new input for all its holders; they are checked once
            // whatever else changed.
            for (market, moved) in markets {
                if (moved.is_none() || self.wake.is_none())
                    && let Some(held) = self.holders.get(&market)
                {
                    users.extend(held.iter().copied());
                }
            }
        }
        users.sort_unstable();
        users.dedup();
        for user in users {
            self.recheck(user, changes);
        }
    }

    /// Checks the account's units against its record and the table, and reports what changed.
    fn recheck(&mut self, user: u32, changes: &mut Vec<Change>) {
        self.rechecks += 1;
        let Some(record) = self.records.get(&user) else {
            return;
        };
        self.scratch.clear();
        verdicts(record, &self.table, &mut self.scratch);
        if self.bookless {
            self.scratch.retain(|unit| unit.market.is_some());
        }
        let old = self.tracked.remove(&user).unwrap_or_default();
        let held = |market: Option<u16>| {
            old.iter()
                .find(|unit| unit.market == market)
                .map_or(Verdict::Healthy, |unit| unit.verdict)
        };
        let address = record.address;
        let change = |unit: &UnitVerdict| Change {
            user,
            address,
            market: unit.market,
            verdict: unit.verdict,
            balance: unit.balance,
            margin: unit.margin,
        };
        for unit in &self.scratch {
            if held(unit.market) != unit.verdict {
                changes.push(change(unit));
            }
        }
        // A unit that is gone (its position closed, the account has nothing left) is healthy now.
        for unit in &old {
            if !self.scratch.iter().any(|new| new.market == unit.market) {
                changes.push(change(&UnitVerdict {
                    verdict: Verdict::Healthy,
                    balance: None,
                    margin: None,
                    ..*unit
                }));
            }
        }
        let unhealthy: Vec<UnitVerdict> = self
            .scratch
            .iter()
            .filter(|unit| unit.verdict != Verdict::Healthy)
            .copied()
            .collect();
        if !unhealthy.is_empty() {
            self.tracked.insert(user, unhealthy);
        }
        if let Some(wake) = self.wake.as_mut() {
            wake.register(record, &self.table, &self.scratch);
        }
    }
}
