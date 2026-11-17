//! What each user's resting orders in a book add to the margin fold, kept as running totals: the steps still
//! open to takers on each side (reduce-only orders included) and the sum of the notionals of the orders that
//! are not reduce-only. The fold of one account would otherwise visit each of its orders, and a market maker
//! has hundreds.
//!
//! The totals are built when they are first asked for (`Book::resting_totals`, one pass over the levels) and
//! then kept right by the book's mutators, which is where an order's open steps change. They are derived: not
//! encoded, not compared, and a clone starts without them (see `derived.rs`). The loop over the user's orders
//! stays, as [`Book::resting_totals_from_scratch`], the reference they must equal and what the fold falls
//! back to for a user whose totals could not be kept exactly. Each order's notional is floored on its own, so
//! a total is a sum of floors, kept by subtracting an order's old contribution and adding its new one; both
//! come from [`contribution`], the one function that says what an order adds.
//!
//! What changes an order's open steps, `queued - claimable(frontier, prefix)`, and so who is updated:
//! - an order rests: it is added;
//! - a taker takes steps at a level: the frontier moves over `[from, to)` of the level's FIFO, and the orders
//!   that lie in it change, none of the others;
//! - an order is cancelled: its open steps go to zero. Orders behind it keep theirs: they lay beyond the
//!   frontier before, and the steps the cancel drops are the steps between the frontier and them, so they lie
//!   beyond it after;
//! - a reduce-only order is adjusted: its open steps become the event's, and the same holds for those behind;
//! - the head of a level is finalized, or a removed order's steps are retired: the frontier and the prefixes
//!   behind both move by the same steps, so no open steps change; the head's own contribution (nothing in
//!   practice: it is fully claimed) is subtracted;
//! - a chunk is dispatched or a segment advances: no open steps change.
//!
//! A subtraction that would go below zero means the totals no longer follow the book: the user's entry is
//! marked and the user is answered from the loop from then on.

use super::{Book, Order};
use crate::{
    HashMap,
    ids::{RestingOrderId, Side},
    math::MathError,
    sol::{FixedPointMathLib::mulWad, LibStepMath::intervalOverlap, LibTick::toPriceUnchecked},
};
use alloy::primitives::U256;

/// What a user's orders in one book add to the fold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestingTotals {
    /// Steps open to takers on the buy side, all orders.
    pub buy_steps: u64,
    /// Steps open to takers on the sell side, all orders.
    pub sell_steps: u64,
    /// Sum over the orders that are not reduce-only of the notional of their open steps, each floored.
    pub notional: U256,
}

/// What one order adds to its owner's totals.
#[derive(Clone, Copy, Debug)]
pub struct Contribution {
    /// The order's side.
    pub side: Side,
    /// Its steps open to takers.
    pub steps: u32,
    /// The notional of those steps at the order's tick; zero for a reduce-only order.
    pub notional: U256,
}

/// What an order adds to its owner's totals, given the steps still open to takers. The one arithmetic of the
/// fold and of the totals.
pub fn contribution(
    step_size: u64,
    step_price: u64,
    id: RestingOrderId,
    order: &Order,
    open: u32,
) -> Result<Contribution, MathError> {
    let notional = if order.reduce_only {
        U256::ZERO
    } else {
        // Each notional is below 2^133 (a size below 2^96 times a price below 2^96, over 1e18) and an account
        // has at most 128 orders a side in a book: the sum cannot wrap.
        mulWad(
            U256::from(open) * U256::from(step_size),
            toPriceUnchecked(order.tick, step_price),
        )?
    };
    Ok(Contribution {
        side: id.side(),
        steps: open,
        notional,
    })
}

/// Steps of an order of `queued` steps, after `prefix` steps of its level, that takers consumed when the
/// level's frontier is `frontier`: `overlap(L, P, queued)`.
pub(super) fn claimable(frontier: u64, prefix: u64, queued: u32) -> u32 {
    // Nothing taken in the level: the overlap is empty whatever lies in front of the order, and finding
    // what lies in front is a scan of the level.
    if frontier == 0 {
        return 0;
    }
    intervalOverlap(frontier, prefix, queued)
}

/// A user's entry: the totals, and whether they can no longer be trusted.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Entry {
    totals: RestingTotals,
    drifted: bool,
}

/// The entries of the users that have anything resting; a user with none has no entry.
pub(super) type ByUser = HashMap<u32, Entry>;

/// Adds (`add`) or subtracts one order's contribution to `owner`'s entry.
pub(super) fn apply(
    by_user: &mut ByUser,
    owner: u32,
    contribution: Result<Contribution, MathError>,
    add: bool,
) {
    let entry = by_user.entry(owner).or_default();
    match contribution {
        Err(_) => entry.drifted = true,
        Ok(c) => {
            let totals = &mut entry.totals;
            let steps = match c.side {
                Side::Buy => &mut totals.buy_steps,
                Side::Sell => &mut totals.sell_steps,
            };
            let (new_steps, new_notional) = if add {
                (
                    steps.checked_add(u64::from(c.steps)),
                    totals.notional.checked_add(c.notional),
                )
            } else {
                (
                    steps.checked_sub(u64::from(c.steps)),
                    totals.notional.checked_sub(c.notional),
                )
            };
            match (new_steps, new_notional) {
                (Some(new_steps), Some(new_notional)) => {
                    *steps = new_steps;
                    totals.notional = new_notional;
                }
                _ => entry.drifted = true,
            }
        }
    }
    if !entry.drifted && entry.totals == RestingTotals::default() {
        by_user.remove(&owner);
    }
}

impl Book {
    /// The user's totals, from the book's running totals: a lookup while nothing is asked of a user that the
    /// totals could not keep. `None` when they could not be kept exactly: ask
    /// [`Self::resting_totals_from_scratch`].
    pub fn resting_totals(&self, user: u32) -> Option<RestingTotals> {
        match self.totals.get_or_build(|| self.build_totals()).get(&user) {
            None => Some(RestingTotals::default()),
            Some(entry) if entry.drifted => None,
            Some(entry) => Some(entry.totals),
        }
    }

    /// The same by the loop over the user's orders, every time: what the running totals must equal.
    pub fn resting_totals_from_scratch(&self, user: u32) -> Result<RestingTotals, MathError> {
        let mut totals = RestingTotals::default();
        for (id, order) in self.user_orders(user) {
            let open = self.open_steps(id).unwrap_or(0);
            let c = self.contribution_of(id, order, open)?;
            match c.side {
                Side::Buy => totals.buy_steps += u64::from(c.steps),
                Side::Sell => totals.sell_steps += u64::from(c.steps),
            }
            totals.notional += c.notional;
        }
        Ok(totals)
    }

    /// What `order`, with `open` steps open to takers, adds to its owner's totals.
    pub fn contribution_of(
        &self,
        id: RestingOrderId,
        order: &Order,
        open: u32,
    ) -> Result<Contribution, MathError> {
        contribution(self.step_size, self.step_price, id, order, open)
    }

    /// How many times the running totals were built since this book was made or cloned.
    pub fn totals_builds(&self) -> u32 {
        self.totals.builds()
    }

    /// The totals of every user, in one pass over the levels: each order's open steps from the running sum of
    /// the weights in front of it.
    fn build_totals(&self) -> ByUser {
        let mut by_user = ByUser::default();
        for level in self.levels.values() {
            let frontier = level.live_frontier();
            let mut prefix = 0u64;
            for id in &level.entries {
                let Some(order) = self.orders.get(id) else {
                    continue;
                };
                let queued = order.queued();
                let open = queued - claimable(frontier, prefix, queued);
                // An entry of 0 is a tombstone: it weighs what `weight` says, as everywhere, and is no order.
                if *id != 0 {
                    let id = RestingOrderId(*id);
                    apply(
                        &mut by_user,
                        id.owner(),
                        self.contribution_of(id, order, open),
                        true,
                    );
                }
                prefix += u64::from(queued);
            }
        }
        by_user
    }

    /// An order was added, with `open` steps open to takers: if the totals are built, it is added to them.
    pub(super) fn totals_add(&mut self, id: RestingOrderId, order: &Order, open: u32) {
        let (step_size, step_price) = (self.step_size, self.step_price);
        if let Some(by_user) = self.totals.built_mut() {
            let contribution = contribution(step_size, step_price, id, order, open);
            apply(by_user, id.owner(), contribution, true);
        }
    }

    /// The reverse of [`Self::totals_add`].
    pub(super) fn totals_sub(&mut self, id: RestingOrderId, order: &Order, open: u32) {
        let (step_size, step_price) = (self.step_size, self.step_price);
        if let Some(by_user) = self.totals.built_mut() {
            let contribution = contribution(step_size, step_price, id, order, open);
            apply(by_user, id.owner(), contribution, false);
        }
    }
}
