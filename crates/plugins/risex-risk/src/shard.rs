//! A shard of the liquidatable monitor: the accounts whose user id maps to it, as risk records, and the
//! verdicts of their units.
//!
//! A shard never reads the state. It is a function of the ordered frames it is given, so it can be a call
//! on the loop's thread, a thread of its own, or later another machine fed the same frames. It computes
//! verdicts only through [`crate::verdicts`], which is the margin arithmetic the views use.

use crate::{
    extract::RiskItem,
    risk::{LegUnit, MarketTable, RiskRecord, UnitVerdict, Verdict, leg_unit, verdicts_from},
    wake::Wake,
};
use alloy::primitives::{Address, I256, U256};
use rise_plugin::{At, Frame};
use risex_views::{HashMap, HashSet, MarketRow};
use std::collections::hash_map::Entry;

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
    /// How many times each market's row was set: a leg's kept contribution is of one version of its row.
    versions: Vec<u64>,
    /// Per account, what each leg of its record contributed and against which version of its market's row,
    /// parallel to the record's legs; `None` where it is not computed yet.
    units: HashMap<u32, Vec<Option<(u64, LegUnit)>>>,
    /// The contributions of the account being checked, reused.
    leg_scratch: Vec<LegUnit>,
    leg_computes: u64,
    /// The accounts of this shard that have a leg in each market.
    holders: HashMap<u16, HashSet<u32>>,
    /// Per account, its units that are not healthy, unknown included. A unit not listed is healthy.
    tracked: HashMap<u32, Vec<UnitVerdict>>,
    /// Whether the table had a market without a book at the last commit. While it has, every Cross unit is
    /// unknown, and only one that was reported before the book went is tracked, as unknown (the markets
    /// without a book are [`Shard::bookless`]).
    bookless: bool,
    suspect: Option<At>,
    dirty_users: Vec<u32>,
    /// Buffers kept between commits and records so that they are allocated once: the accounts a mark move
    /// woke, and the leg contributions a record keeps while the old list is swapped out.
    woken: Vec<u32>,
    kept: Vec<Option<(u64, LegUnit)>>,
    /// Markets whose row changed since the last commit, and by how much the mark moved when that is the only
    /// thing that changed (`None`: something else did, and every holder is checked).
    dirty_markets: Vec<(u16, Option<U256>)>,
    /// The thresholds of the wake filter, when it is on.
    wake: Option<Wake>,
    scratch: Vec<UnitVerdict>,
    /// The accounts the last commit that followed a frame rechecked that have a unit that is not healthy, or had
    /// one, and, in `checked_units[from..to]`, the verdicts of each one's units.
    checked: Vec<(u32, usize, usize)>,
    checked_units: Vec<UnitVerdict>,
    /// Whether the two lists above are kept. Only a reader of [`Shard::rechecked`] pays for them.
    keep_rechecked: bool,
    rechecks: u64,
}

impl Shard {
    /// An empty shard.
    pub fn new() -> Self {
        Self::with_wake(false)
    }

    /// An empty shard that, when `wake` is on, re-checks only the accounts a mark move can have changed.
    pub fn with_wake(wake: bool) -> Self {
        Self {
            wake: wake.then(Wake::default),
            ..Self::default()
        }
    }

    /// The shard keeps, for [`Shard::rechecked`], what each commit checked: the monitor's watcher reads it, the
    /// verdicts' output does not, and a shard that no one asks pays nothing for it.
    #[must_use]
    pub fn keep_rechecked(mut self) -> Self {
        self.keep_rechecked = true;
        // Room for the accounts of a crash, so that a commit that lists them allocates nothing.
        self.checked.reserve(256);
        self.checked_units.reserve(512);
        self
    }

    /// Applies one frame. Records and market rows only note what changed; [`Frame::Commit`], which ends the
    /// frames of one transaction, checks it, so that a verdict that exists only between two frames of one
    /// transaction is never reported. Pushes a [`Change`] for every unit whose verdict changed.
    pub fn apply(&mut self, frame: Frame<RiskItem>, changes: &mut Vec<Change>) {
        match frame {
            Frame::Record(RiskItem::Record(record)) => self.set_record(record),
            Frame::Record(RiskItem::Market(row)) => {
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
                let at = usize::from(row.market);
                if self.versions.len() <= at {
                    self.versions.resize(at + 1, 0);
                }
                self.versions[at] += 1;
                self.dirty_markets.push((row.market, moved));
            }
            Frame::Suspect(at) => {
                self.suspect.get_or_insert(at);
            }
            Frame::Settled => self.suspect = None,
            Frame::Reset => {
                let leg_computes = self.leg_computes;
                let shard = Self::with_wake(self.wake.is_some());
                *self = if self.keep_rechecked {
                    shard.keep_rechecked()
                } else {
                    shard
                };
                self.leg_computes = leg_computes;
            }
            Frame::Commit(_) => self.commit(changes),
            Frame::Time { .. } => {}
        }
    }

    /// Units not healthy now, unknown included, by `(user, market)`; the market `None` is the Cross unit.
    /// While a market has no book no Cross unit is listed (each is unknown, and a full set says so with
    /// [`Shard::bookless`]): the changes say which of them went unknown.
    pub fn units(&self) -> Vec<(u32, Option<u16>, Verdict)> {
        let listed = |market: Option<u16>| market.is_some() || !self.bookless;
        let mut units: Vec<_> = self
            .tracked
            .iter()
            .flat_map(|(user, list)| {
                list.iter()
                    .filter(|unit| listed(unit.market))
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

    /// Empty unless the shard was made with [`Shard::keep_rechecked`]. The accounts the last commit that followed a
    /// frame rechecked (a commit that follows none rechecks nothing and empties the list) that have a unit that is
    /// not healthy, or had one, each with the verdicts of its units as the check found them
    /// (the Cross unit of an account that was never reported is not among them while a market has no book), in
    /// ascending user id. An account with every unit healthy before and after has
    /// no balance below zero before or after (a healthy unit has `balance >= margin >= 0`), so a reader of balances
    /// below zero needs no more. A unit's balance changes only through an input of its account, and every account
    /// with a changed input is rechecked: its record came, or a row of a market it is in changed and the wake
    /// filter, which wakes every unit that is not healthy, did not rule it out.
    pub fn rechecked(&self) -> impl Iterator<Item = (u32, &[UnitVerdict])> + '_ {
        self.checked
            .iter()
            .map(|&(user, from, to)| (user, &self.checked_units[from..to]))
    }

    /// Since when the monitored state is suspect: the transaction of the first reducer error not yet settled.
    pub const fn suspect(&self) -> Option<At> {
        self.suspect
    }

    /// How many threshold entries the wake filter holds, stale ones included; 0 when it is off.
    pub fn wake_entries(&self) -> usize {
        self.wake.as_ref().map_or(0, Wake::entries)
    }

    /// How many accounts the shard holds a record of.
    pub fn accounts(&self) -> usize {
        self.records.len()
    }

    /// The accounts the shard holds a record of, in no order.
    pub fn users(&self) -> impl Iterator<Item = u32> + '_ {
        self.records.keys().copied()
    }

    /// The record of `user` as last applied, if the shard holds one.
    pub fn record(&self, user: u32) -> Option<&RiskRecord> {
        self.records.get(&user)
    }

    /// The row of `market` as last applied, if the shard holds one.
    pub fn row(&self, market: u16) -> Option<&MarketRow> {
        self.table.get(market)
    }

    /// The market rows the shard holds, which [`crate::verdicts`] joins a record with.
    pub const fn table(&self) -> &MarketTable {
        &self.table
    }

    /// How many times an account's units were checked, for a test or a report that counts the work.
    pub const fn rechecks(&self) -> u64 {
        self.rechecks
    }

    /// How many legs' contributions the shard computed, a count that survives a reset.
    pub const fn leg_computes(&self) -> u64 {
        self.leg_computes
    }

    fn set_record(&mut self, record: RiskRecord) {
        let user = record.user;
        let (old, new) = match self.records.entry(user) {
            Entry::Occupied(mut held) => (Some(held.insert(record)), held.into_mut()),
            Entry::Vacant(slot) => (None, slot.insert(record)),
        };
        // What a leg contributed is kept where the new record has the very same leg at the same margin scale. Legs
        // are by ascending market in both. The list is built in `self.kept` and swapped with the account's, so that
        // neither is allocated again.
        self.kept.clear();
        self.kept.resize(new.legs.len(), None);
        let held = self.units.entry(user).or_default();
        if let Some(old) = old
            .as_ref()
            .filter(|old| old.margin_scale == new.margin_scale)
        {
            let mut at = 0;
            for (slot, leg) in self.kept.iter_mut().zip(&new.legs) {
                while at < old.legs.len() && old.legs[at].market < leg.market {
                    at += 1;
                }
                if at < old.legs.len() && old.legs[at] == *leg {
                    *slot = held.get(at).copied().flatten();
                }
            }
        }
        std::mem::swap(held, &mut self.kept);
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
        self.checked.clear();
        self.checked_units.clear();
        if self.dirty_users.is_empty() && self.dirty_markets.is_empty() {
            return;
        }
        let was = self.bookless;
        self.bookless = self.table.has_bookless();
        // Both lists are emptied and put back below, so the next transaction pushes into the same memory.
        let mut users = std::mem::take(&mut self.dirty_users);
        let mut markets = std::mem::take(&mut self.dirty_markets);
        // The marks that moved, and nothing else of their rows: the thresholds say whom that wakes.
        self.woken.clear();
        for &(market, moved) in &markets {
            if let (Some(distance), Some(wake)) = (moved, self.wake.as_mut()) {
                wake.moved(market, distance, &mut self.woken);
            }
        }
        if was && !self.bookless {
            // The Cross units were all unknown and untracked; each has a verdict again.
            users.extend(self.records.keys().copied());
        } else {
            if !was && self.bookless {
                // Each Cross unit that was reported goes unknown, so that the changes say it did. Only those:
                // the others have nothing reported that could go stale.
                users.extend(
                    self.tracked
                        .iter()
                        .filter(|(_, list)| list.iter().any(|unit| unit.market.is_none()))
                        .map(|(&user, _)| user),
                );
            }
            users.extend(self.woken.iter().copied());
            // Any other change of a market is a new input for all its holders; they are checked once
            // whatever else changed.
            for &(market, moved) in &markets {
                if (moved.is_none() || self.wake.is_none())
                    && let Some(held) = self.holders.get(&market)
                {
                    users.extend(held.iter().copied());
                }
            }
        }
        users.sort_unstable();
        users.dedup();
        for &user in &users {
            self.recheck(user, changes);
        }
        users.clear();
        markets.clear();
        self.dirty_users = users;
        self.dirty_markets = markets;
    }

    /// Checks the account's units against its record and the table, and reports what changed.
    fn recheck(&mut self, user: u32, changes: &mut Vec<Change>) {
        self.rechecks += 1;
        let Some(record) = self.records.get(&user) else {
            return;
        };
        let kept = self.units.entry(user).or_default();
        kept.resize(record.legs.len(), None);
        self.leg_scratch.clear();
        for (leg, slot) in record.legs.iter().zip(kept.iter_mut()) {
            let version = self
                .versions
                .get(usize::from(leg.market))
                .copied()
                .unwrap_or(0);
            let unit = match *slot {
                Some((at, unit)) if at == version => unit,
                _ => {
                    self.leg_computes += 1;
                    let unit = leg_unit(leg, record.margin_scale, &self.table);
                    *slot = Some((version, unit));
                    unit
                }
            };
            self.leg_scratch.push(unit);
        }
        self.scratch.clear();
        verdicts_from(record, &self.table, &self.leg_scratch, &mut self.scratch);
        // The account's old list is read below and then refilled with the new one.
        let old = self.tracked.remove(&user).unwrap_or_default();
        if self.bookless {
            // No Cross unit has a verdict, and giving every account one would be a change for each. One that
            // was reported stays, unknown, until the book is back and it is rechecked against what was reported.
            let reported = old.iter().any(|unit| unit.market.is_none());
            self.scratch
                .retain(|unit| unit.market.is_some() || reported);
        }
        let held = |market: Option<u16>| {
            old.iter()
                .find(|unit| unit.market == market)
                .map_or(Verdict::Healthy, |unit| unit.verdict)
        };
        // Only an account with a unit that is not healthy, now or before: a balance below zero is one of those (it
        // is below the margin), and so is one that came back.
        if self.keep_rechecked
            && (!old.is_empty()
                || self
                    .scratch
                    .iter()
                    .any(|unit| unit.verdict != Verdict::Healthy))
        {
            self.checked.push((
                user,
                self.checked_units.len(),
                self.checked_units.len() + self.scratch.len(),
            ));
            self.checked_units.extend_from_slice(&self.scratch);
        }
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
        let mut unhealthy = old;
        unhealthy.clear();
        unhealthy.extend(
            self.scratch
                .iter()
                .filter(|unit| unit.verdict != Verdict::Healthy)
                .copied(),
        );
        if !unhealthy.is_empty() {
            self.tracked.insert(user, unhealthy);
        }
        if let Some(wake) = self.wake.as_mut() {
            wake.register(record, &self.table, &self.scratch);
        }
    }
}
