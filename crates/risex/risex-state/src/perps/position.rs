//! One stored position and the single transition that writes it (R§2.0).

use crate::{
    ids::Side,
    math::{MathError, WAD, signed},
    sol::{
        FixedPointMathLib::{divWad, sMulWad},
        LibPerpsMarginMath::{calculateFundingPayment, initialMargin},
    },
};
use alloy::primitives::{I256, U256};
use serde::{Deserialize, Serialize};

/// `isolatedUsdcBalance` is a `uint112` on chain.
const MAX_ISOLATED_BALANCE: u128 = (1 << 112) - 1;

/// `IPerpsAccount.MarginMode`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum MarginMode {
    /// Margined by the account's whole collateral.
    #[default]
    Cross = 0,
    /// Margined by the position's own earmarked balance.
    Isolated = 1,
}

/// One stored position, field for field as the contract keeps it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Position {
    /// Base size in WAD: positive long, negative short.
    pub size: i128,
    /// Quote in WAD: negative for a long (cost), positive for a short (proceeds).
    pub quote: i128,
    /// The market's accumulated funding when this position last settled funding.
    pub last_funding: i128,
    /// Whole-number leverage. 0 = unset: the market's max leverage applies.
    pub leverage: u8,
    /// Cross or Isolated.
    pub margin_mode: MarginMode,
    /// Quote earmarked for an Isolated position, WAD. `uint112` on chain; above that is an overflow error.
    pub isolated_balance: u128,
}

/// What one fill did beyond the position itself.
#[derive(Debug, PartialEq, Eq)]
pub struct FillOutcome {
    /// Realized on a close, a flip or a released partial reduce, zero otherwise. The caller adds it to the owner's
    /// collateral.
    pub pnl: I256,
    /// `abs(old size)`: what the market's open interest loses. What it gains is `abs` of the new size, which
    /// the caller reads from the position it commits.
    pub open_interest_before: u128,
}

fn to_i128(x: I256) -> Result<i128, MathError> {
    i128::try_from(x).map_err(|_| MathError::Overflow)
}

pub(crate) fn to_uint112(x: U256) -> Result<u128, MathError> {
    u128::try_from(x)
        .ok()
        .filter(|v| *v <= MAX_ISOLATED_BALANCE)
        .ok_or(MathError::Overflow)
}

impl Position {
    /// Whether going from this position to `after` partly reduces an Isolated one: smaller, open, on the same side.
    pub(crate) fn partly_reduced_isolated(&self, after: &Self) -> bool {
        self.margin_mode == MarginMode::Isolated
            && after.size != 0
            && (self.size < 0) == (after.size < 0)
            && after.size.unsigned_abs() < self.size.unsigned_abs()
    }

    /// `LibPerpsPosition.applyFill` (R§2.0), in the same order of operations. `size` and `quote` are the fill's
    /// unsigned base and quote, `fees` what the owner pays (negative for a rebate), `funding` the market's
    /// accumulated funding at the fill. `release` is the contract's `releaseIsolated`: whether a partial reduce of
    /// an Isolated position settles the closed slice (contracts v0.1.32, a voluntary fill) or keeps its reserve
    /// (every fill before, and a forced close since). On error the position is unchanged.
    ///
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:29 leverageWad
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:104 applyFill
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:158 applyProjectedFill
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:240 `_effectiveLeverage`
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:263 `_applyStorageTransition`
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:313 `_applyProjectedTransition`
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:363 `_applySide`
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:390 `_flip`
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsMarket.sol:189 shiftOpenInterest
    #[allow(clippy::too_many_arguments)]
    pub fn apply_fill(
        &mut self,
        funding: i128,
        size: U256,
        quote: U256,
        fees: I256,
        side: Side,
        max_leverage: u8,
        release: bool,
    ) -> Result<FillOutcome, MathError> {
        let overflow = || MathError::Overflow;
        let old_size = I256::unchecked_from(self.size);
        let fill_size = I256::try_from(size).map_err(|_| overflow())?;
        let fill_quote = I256::try_from(quote).map_err(|_| overflow())?;

        // Steps 1 and 3: owed funding and fees come out of the quote; the trade's cash flow goes in.
        let owed_funding = calculateFundingPayment(self.size, self.last_funding, funding)?;
        let quote_before = I256::unchecked_from(self.quote)
            .checked_sub(owed_funding)
            .ok_or_else(overflow)?;
        let carried = quote_before.checked_sub(fees).ok_or_else(overflow)?;
        let (new_quote, new_size) = match side {
            Side::Buy => (
                carried.checked_sub(fill_quote),
                old_size.checked_add(fill_size),
            ),
            Side::Sell => (
                carried.checked_add(fill_quote),
                old_size.checked_sub(fill_size),
            ),
        };
        let new_quote = new_quote.ok_or_else(overflow)?;
        let new_size = new_size.ok_or_else(overflow)?;

        // Step 4. Only the Isolated branches read it, and they divide by it: an unset leverage on a market
        // with no max leverage reverts there, as in the contract.
        let leverage = if self.leverage == 0 {
            max_leverage
        } else {
            self.leverage
        };
        // A `u8` times 1e18 is below 2^68: it cannot wrap.
        let leverage_wad = U256::from(leverage) * U256::from(WAD);
        let isolated = self.margin_mode == MarginMode::Isolated;

        // Step 5: exactly one branch, tested in the contract's order.
        let (old_abs, new_abs) = (old_size.unsigned_abs(), new_size.unsigned_abs());
        let mut pnl = I256::ZERO;
        let mut isolated_balance = self.isolated_balance;
        if old_size.is_negative() != new_size.is_negative()
            && !old_size.is_zero()
            && !new_size.is_zero()
        {
            // Flip: the closed leg is realized at the fill's average price, the new leg re-opens at it.
            let price = divWad(quote, size)?;
            let reopened = sMulWad(new_size, I256::try_from(price).map_err(|_| overflow())?)?;
            pnl = new_quote.checked_add(reopened).ok_or_else(overflow)?;
            if isolated {
                isolated_balance = to_uint112(initialMargin(new_abs, price, leverage_wad, 0)?)?;
            }
        } else if new_size.is_zero() {
            pnl = new_quote;
            if isolated {
                isolated_balance = 0;
            }
        } else if isolated && old_abs < new_abs {
            let added = to_uint112(initialMargin(size, divWad(quote, size)?, leverage_wad, 0)?)?;
            isolated_balance = to_uint112(U256::from(isolated_balance) + U256::from(added))?;
        } else if isolated && release && new_abs < old_abs {
            let reserve = U256::from(isolated_balance);
            let (realized, released) =
                isolated_slice(reserve, old_abs, new_abs, quote_before, new_quote)?;
            pnl = realized;
            // At most the reserve, so it cannot wrap.
            isolated_balance = to_uint112(reserve - released)?;
        }

        // Step 6, computed in full before anything is written so an error leaves `self` untouched.
        let stored_quote = to_i128(new_quote.checked_sub(pnl).ok_or_else(overflow)?)?;
        let stored_size = to_i128(new_size)?;
        let outcome = FillOutcome {
            pnl,
            open_interest_before: self.size.unsigned_abs(),
        };
        // Step 2: the snapshot advances on every fill, also for a flat position.
        *self = Self {
            size: stored_size,
            quote: stored_quote,
            last_funding: funding,
            isolated_balance,
            ..*self
        };
        Ok(outcome)
    }
}

/// The closed slice of a voluntary Isolated partial reduce, settled like a full close of that slice: the profit it
/// realizes and the reserve it releases. The kept part keeps `new_abs / old_abs` of the pre-fill quote and of the
/// reserve, rounded in its favor. `(0, 0)` when the slice is worth less than zero: the Cross balance never pays an
/// Isolated loss.
///
/// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:415 `_isolatedSlice`
fn isolated_slice(
    reserve: U256,
    old_abs: U256,
    new_abs: U256,
    quote_before: I256,
    new_quote: I256,
) -> Result<(I256, U256), MathError> {
    let overflow = || MathError::Overflow;
    let old = signed(old_abs)?;
    let product = quote_before
        .checked_mul(signed(new_abs)?)
        .ok_or_else(overflow)?;
    // Truncated toward zero, which is up for a negative quote; a positive one is rounded up.
    let mut kept = product / old;
    if product.is_positive() && !(product % old).is_zero() {
        kept += I256::ONE;
    }
    let pnl = new_quote.checked_sub(kept).ok_or_else(overflow)?;
    // The reserve fits `uint112` and a size `int128`: the product cannot wrap.
    let release = reserve * (old_abs - new_abs) / old_abs;
    let worth = pnl.checked_add(signed(release)?).ok_or_else(overflow)?;
    Ok(if worth.is_negative() {
        (I256::ZERO, U256::ZERO)
    } else {
        (pnl, release)
    })
}
