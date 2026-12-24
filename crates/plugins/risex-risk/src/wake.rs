//! The wake filter: which accounts a mark move can have changed.
//!
//! A filter in front of the exact check, never a verdict. After each exact check of a healthy unit, the
//! unit's slack (its balance minus its margin) is split between the markets it is exposed to, and in each
//! it registers how far that market's mark may travel before the unit must be checked again. Each market
//! keeps the running total of the absolute moves of its mark and a queue of the thresholds in terms of that
//! total, so a move of the mark costs the work of the units whose threshold it reached, not of every holder.
//!
//! Why it cannot leave asleep a unit that crossed. A unit's balance minus its margin depends on the mark
//! `P` of market `m` through the unrealized profit `trunc(size * P / 1e18) + quote` and, for a Cross unit,
//! through the maintenance margin `ceil(skew * P / factor)` (for an Isolated one, `ceil(size * P / factor)`).
//! Each term is exact up to one unit of rounding at either mark, so for a move `d` of the mark, the two
//! terms together change by at most `d * sens / 1e18 + 2`, where `sens = |size| + ceil(skew * 1e18 /
//! factor)`. A trusted maker's margin scale only narrows it: the contracts take none above the full margin, and
//! rounding a share of two whole numbers up moves them no further apart. Nothing else in health reads a mark. The distance between the mark at the check and the mark
//! now is at most the running total's growth, so a unit is still healthy while, over its `legs` exposed
//! markets, the growth in market `m` stays under `(slack - 2 * legs) * 1e18 / (legs * sens_m)`: the terms
//! then add up to less than the slack.

use std::{cmp::Reverse, collections::BinaryHeap};

use alloy::primitives::{I256, U256};
use risex_state::{position::MarginMode, sol::LibPerpsMarginMath::skewSize};

use risex_views::{HashMap, HashSet};

use crate::risk::{Leg, MarketTable, RiskRecord, UnitVerdict, Verdict};

const WAD: U256 = U256::from_limbs([1_000_000_000_000_000_000, 0, 0, 0]);

/// The thresholds of one market, smallest first: `(total at which the account is checked, user, epoch)`.
type Thresholds = BinaryHeap<Reverse<(U256, u32, u32)>>;

/// The thresholds and alerts of one shard.
#[derive(Debug, Default)]
pub(crate) struct Wake {
    /// Per market, the running total of the absolute moves of its mark.
    totals: HashMap<u16, U256>,
    /// Per market, the thresholds as `(total at which the account is checked, user, epoch)`, smallest first.
    heaps: HashMap<u16, Thresholds>,
    /// Per user, how many times its units were checked: an entry of an older epoch is stale and skipped.
    epochs: HashMap<u32, u32>,
    /// Per market, the users with a unit that is not healthy, or whose thresholds could not be made: they are
    /// checked at every move of the market.
    alerts: HashMap<u16, HashSet<u32>>,
    /// Per user, the markets it is alerted in. An emptied list stays, so that the next alert reuses it.
    alerted: HashMap<u32, Vec<u16>>,
    /// Per market, how long its heap may grow before stale entries are dropped.
    compact_at: HashMap<u16, usize>,
    /// Scratch of [`Wake::register`], kept so that it is not allocated for every check: the indexes of the
    /// legs of the unit being registered, its sensitivities, and the thresholds made from them.
    legs: Vec<usize>,
    sensitivities: Vec<(u16, U256)>,
    bounds: Vec<(u16, U256)>,
}

impl Wake {
    /// The mark of `market` moved by `distance`: adds the users to check to `out`.
    pub(crate) fn moved(&mut self, market: u16, distance: U256, out: &mut Vec<u32>) {
        let total = self.totals.entry(market).or_default();
        *total = total.saturating_add(distance);
        let total = *total;
        if let Some(heap) = self.heaps.get_mut(&market) {
            while let Some(Reverse((threshold, user, epoch))) = heap.peek().copied() {
                if threshold > total {
                    break;
                }
                heap.pop();
                if self.epochs.get(&user) == Some(&epoch) {
                    out.push(user);
                }
            }
        }
        out.extend(self.alerts.get(&market).into_iter().flatten().copied());
    }

    /// Registers the user's units after an exact check of them: `units` is what the check found.
    pub(crate) fn register(
        &mut self,
        record: &RiskRecord,
        table: &MarketTable,
        units: &[UnitVerdict],
    ) {
        let user = record.user;
        let epoch = self.epochs.entry(user).or_default();
        *epoch = epoch.wrapping_add(1);
        let epoch = *epoch;
        if let Some(markets) = self.alerted.get_mut(&user) {
            for market in markets.drain(..) {
                if let Some(users) = self.alerts.get_mut(&market) {
                    users.remove(&user);
                }
            }
        }
        let mut legs = std::mem::take(&mut self.legs);
        for unit in units {
            legs.clear();
            legs.extend(
                record
                    .legs
                    .iter()
                    .enumerate()
                    .filter(|(_, leg)| match unit.market {
                        None => leg.margin_mode != MarginMode::Isolated,
                        Some(market) => leg.market == market,
                    })
                    .map(|(at, _)| at),
            );
            let bounded = unit.verdict == Verdict::Healthy
                && self.thresholds(unit, &record.legs, &legs, table).is_some();
            if bounded {
                let bounds = std::mem::take(&mut self.bounds);
                for &(market, threshold) in &bounds {
                    self.push(market, Reverse((threshold, user, epoch)));
                }
                self.bounds = bounds;
            } else {
                // Not healthy, or not to be bounded: checked at every move of the markets it is in.
                for &at in &legs {
                    self.alert(user, record.legs[at].market);
                }
            }
        }
        self.legs = legs;
    }

    /// An entry of a market's heap. An account checked again and again that no mark ever reaches would leave
    /// a stale entry each time, so when the heap has grown to twice what it held after the last cleaning, the
    /// entries of older epochs go.
    fn push(&mut self, market: u16, entry: Reverse<(U256, u32, u32)>) {
        let heap = self.heaps.entry(market).or_default();
        heap.push(entry);
        let limit = self.compact_at.entry(market).or_insert(1_024);
        if heap.len() > *limit {
            let epochs = &self.epochs;
            heap.retain(|Reverse((_, user, epoch))| epochs.get(user) == Some(epoch));
            *limit = (2 * heap.len()).max(1_024);
        }
    }

    /// How many entries the heaps hold, stale ones included.
    pub(crate) fn entries(&self) -> usize {
        self.heaps.values().map(BinaryHeap::len).sum()
    }

    fn alert(&mut self, user: u32, market: u16) {
        if self.alerts.entry(market).or_default().insert(user) {
            self.alerted.entry(user).or_default().push(market);
        }
    }

    /// Where, in each market's running total, the healthy `unit` is to be checked again: written to
    /// `self.bounds`, from the legs of `all` named by `legs`. `None` when it cannot be bounded (a leg whose
    /// inputs are not known, a zero factor, an overflow): it is then alerted.
    fn thresholds(
        &mut self,
        unit: &UnitVerdict,
        all: &[Leg],
        legs: &[usize],
        table: &MarketTable,
    ) -> Option<()> {
        let margin = I256::try_from(unit.margin?).ok()?;
        let slack = unit.balance?.checked_sub(margin)?;
        if slack.is_negative() {
            return None;
        }
        self.sensitivities.clear();
        for &at in legs {
            let leg = &all[at];
            let input = leg.input.as_ref().ok()?;
            let factor = table.get(leg.market)?.maintenance_margin_factor;
            if factor.is_zero() {
                return None;
            }
            let size = U256::from(input.position.size.unsigned_abs());
            // Only the Cross unit's margin is on the skew; an Isolated one's is on the size.
            let skew = match unit.market {
                None => skewSize(input.position.size, input.buy, input.sell).ok()?,
                Some(_) => size,
            };
            let rounded_up = skew
                .checked_mul(WAD)?
                .checked_add(factor.checked_sub(U256::from(1))?)?
                / factor;
            let sensitivity = size.checked_add(rounded_up)?;
            if !sensitivity.is_zero() {
                self.sensitivities.push((leg.market, sensitivity));
            }
        }
        // A unit that no mark reaches is woken by nothing here.
        let legs = U256::from(self.sensitivities.len());
        let rounding = legs.checked_mul(U256::from(2))?;
        let budget = slack.into_raw().checked_sub(rounding);
        self.bounds.clear();
        for &(market, sensitivity) in &self.sensitivities {
            let total = self.totals.get(&market).copied().unwrap_or_default();
            // No slack to speak of, or a figure too large to bound: any move wakes the unit.
            let allowed = budget
                .and_then(|budget| budget.checked_mul(WAD))
                .and_then(|scaled| Some(scaled / legs.checked_mul(sensitivity)?))
                .unwrap_or_default();
            self.bounds.push((market, total.saturating_add(allowed)));
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use risex_views::Unknown;

    #[test]
    fn registering_twice_leaves_one_alert_per_market() {
        let leg = |market| Leg {
            market,
            margin_mode: MarginMode::Cross,
            input: Err(Unknown::NoBook),
        };
        let record = RiskRecord {
            user: 5,
            address: Default::default(),
            active: true,
            stored: None,
            margin_scale: 0,
            legs: vec![leg(1), leg(2)],
        };
        let unit = |verdict| UnitVerdict {
            market: None,
            verdict,
            balance: None,
            margin: None,
        };
        let table = MarketTable::new();
        let mut wake = Wake::default();
        // Not healthy: the account is alerted in both its markets, and again by the second registration.
        wake.register(&record, &table, &[unit(Verdict::Liquidatable)]);
        wake.register(&record, &table, &[unit(Verdict::Liquidatable)]);
        assert_eq!(wake.alerts[&1].len(), 1);
        assert_eq!(wake.alerts[&2].len(), 1);
        assert_eq!(wake.alerted[&5], [1, 2]);
        // Healthy and not to be bounded (no row in the table): still one alert each, none stale.
        wake.register(&record, &table, &[unit(Verdict::Healthy)]);
        assert_eq!(wake.alerted[&5], [1, 2]);
        // Gone: no alert is left behind.
        wake.register(&record, &table, &[]);
        assert!(wake.alerts.values().all(HashSet::is_empty));
        assert!(wake.alerted.get(&5).is_none_or(Vec::is_empty));
    }
}
