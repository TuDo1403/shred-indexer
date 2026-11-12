//! Resting gaps: per side, the largest adverse distance between a resting order's limit price and the mark
//! at its placement, since the side last had no resting size (M§4).

use crate::{
    ids::Side,
    math::{MathError, mul_wad_up},
    position::{MarginMode, Position, to_uint112},
};
use alloy::primitives::U256;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// `RestingGaps` of one trading account, WAD price per unit size.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Gaps {
    /// Gap of the resting buys.
    pub bid: u128,
    /// Gap of the resting sells.
    pub ask: u128,
}

impl Gaps {
    /// The gap of one side's resting orders.
    pub const fn side(&self, side: Side) -> u128 {
        match side {
            Side::Buy => self.bid,
            Side::Sell => self.ask,
        }
    }
}

/// What is known of every account's resting gaps. A caller that reduces one transaction at a time carries
/// it from one state to the next.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct GapBook {
    /// Gaps by `(market, user)`, as last written or seeded.
    entries: BTreeMap<(u16, u32), Gaps>,
    /// Markets whose every non-zero gap is in `entries`: an account with no entry there has zero gaps.
    complete: BTreeSet<u16>,
    /// Accounts whose gaps could not be computed. Wins over `complete`.
    unknown: BTreeSet<(u16, u32)>,
}

impl GapBook {
    /// The account's gaps. `None` = unknown: never seeded, or a write could not be computed.
    pub fn get(&self, market: u16, user: u32) -> Option<Gaps> {
        if self.unknown.contains(&(market, user)) {
            return None;
        }
        self.entries
            .get(&(market, user))
            .copied()
            .or_else(|| self.complete.contains(&market).then(Gaps::default))
    }

    /// Sets one account's gaps: a value read from storage, or a computed write.
    pub fn seed(&mut self, market: u16, user: u32, gaps: Gaps) {
        self.unknown.remove(&(market, user));
        self.entries.insert((market, user), gaps);
    }

    /// Declares that every non-zero gap of the market has been seeded.
    pub fn set_complete(&mut self, market: u16) {
        self.complete.insert(market);
    }

    /// Forgets one account's gaps: a write to them could not be computed.
    pub fn set_unknown(&mut self, market: u16, user: u32) {
        self.entries.remove(&(market, user));
        self.unknown.insert((market, user));
    }

    /// Every held entry, by `(market, user)`.
    pub fn entries(&self) -> impl Iterator<Item = ((u16, u32), Gaps)> + '_ {
        self.entries.iter().map(|(key, gaps)| (*key, *gaps))
    }

    /// The accounts whose gaps are unknown.
    pub fn unknown(&self) -> impl Iterator<Item = (u16, u32)> + '_ {
        self.unknown.iter().copied()
    }
}

/// The struct a resting placement stores (M§4.3). `has_buy` / `has_sell`: whether the account had resting
/// size on that side before the order. A side without any restarts from zero, the order's own side is then
/// raised to its adverse gap against the placement `mark`. Both sides are written.
pub fn staged_gaps(
    stored: Gaps,
    has_buy: bool,
    has_sell: bool,
    side: Side,
    price: U256,
    mark: U256,
) -> Result<Gaps, MathError> {
    let mut staged = Gaps {
        bid: if has_buy { stored.bid } else { 0 },
        ask: if has_sell { stored.ask } else { 0 },
    };
    let adverse = match side {
        Side::Buy => price.saturating_sub(mark),
        Side::Sell => mark.saturating_sub(price),
    };
    let adverse = u128::try_from(adverse).map_err(|_| MathError::Overflow)?;
    match side {
        Side::Buy => staged.bid = staged.bid.max(adverse),
        Side::Sell => staged.ask = staged.ask.max(adverse),
    }
    Ok(staged)
}

/// The quote a maker chunk adds to an Isolated position's margin balance (M§4.8):
/// `ceil(gap * kept / 1e18)`, where `kept` is the new leg on a flip and the chunk's size otherwise. A
/// close keeps nothing. `gap` is the stored gap of the maker's side.
pub fn isolated_fill_credit(
    size_before: i128,
    size_after: i128,
    claim_size: U256,
    gap: u128,
) -> Result<U256, MathError> {
    if size_after == 0 || gap == 0 {
        return Ok(U256::ZERO);
    }
    let flipped = size_before != 0 && (size_before < 0) != (size_after < 0);
    let kept = if flipped {
        U256::from(size_after.unsigned_abs())
    } else {
        claim_size
    };
    mul_wad_up(U256::from(gap), kept)
}

/// Adds that credit to `position`, which already holds the chunk's fill. Nothing for a Cross position.
pub(crate) fn credit_maker_chunk(
    position: &mut Position,
    size_before: i128,
    claim_size: U256,
    maker_side: Side,
    gaps: Gaps,
) -> Result<(), MathError> {
    if position.margin_mode != MarginMode::Isolated {
        return Ok(());
    }
    let credit = isolated_fill_credit(
        size_before,
        position.size,
        claim_size,
        gaps.side(maker_side),
    )?;
    position.isolated_balance = to_uint112(U256::from(position.isolated_balance) + credit)?;
    Ok(())
}
