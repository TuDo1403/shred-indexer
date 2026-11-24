//! One stored position and the single transition that writes it (R§2.0).

use crate::{
    ids::Side,
    math::{MathError, WAD},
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
    /// Realized on a close or flip, zero otherwise. The caller adds it to the owner's collateral.
    pub pnl: I256,
    /// `abs(old size)`: what the market's open interest loses.
    pub open_interest_before: u128,
    /// `abs(new size)`: what the market's open interest gains.
    pub open_interest_after: u128,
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
    /// `LibPerpsPosition.applyFill` (R§2.0), in the same order of operations. `size` and `quote` are the fill's
    /// unsigned base and quote, `fees` what the owner pays (negative for a rebate), `funding` the market's
    /// accumulated funding at the fill. On error the position is unchanged.
    ///
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:29 leverageWad
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:101 applyFill
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:160 applyProjectedFill
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:252 `_effectiveLeverage`
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:272 `_applyStorageTransition`
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:302 `_applyProjectedTransition`
    /// @sol src/libraries/exchanges/perps/engine/record/LibPerpsMarket.sol:170 shiftOpenInterest
    pub fn apply_fill(
        &mut self,
        funding: i128,
        size: U256,
        quote: U256,
        fees: I256,
        side: Side,
        max_leverage: u8,
    ) -> Result<FillOutcome, MathError> {
        let overflow = || MathError::Overflow;
        let old_size = I256::unchecked_from(self.size);
        let fill_size = I256::try_from(size).map_err(|_| overflow())?;
        let fill_quote = I256::try_from(quote).map_err(|_| overflow())?;

        // Steps 1 and 3: owed funding and fees come out of the quote; the trade's cash flow goes in.
        let owed_funding = calculateFundingPayment(self.size, self.last_funding, funding)?;
        let carried = I256::unchecked_from(self.quote)
            .checked_sub(owed_funding)
            .and_then(|q| q.checked_sub(fees))
            .ok_or_else(overflow)?;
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
                isolated_balance =
                    to_uint112(initialMargin(new_size.unsigned_abs(), price, leverage_wad)?)?;
            }
        } else if new_size.is_zero() {
            pnl = new_quote;
            if isolated {
                isolated_balance = 0;
            }
        } else if isolated && old_size.unsigned_abs() < new_size.unsigned_abs() {
            let added = to_uint112(initialMargin(size, divWad(quote, size)?, leverage_wad)?)?;
            isolated_balance = to_uint112(U256::from(isolated_balance) + U256::from(added))?;
        }

        // Step 6, computed in full before anything is written so an error leaves `self` untouched.
        let stored_quote = to_i128(new_quote.checked_sub(pnl).ok_or_else(overflow)?)?;
        let stored_size = to_i128(new_size)?;
        let outcome = FillOutcome {
            pnl,
            open_interest_before: self.size.unsigned_abs(),
            open_interest_after: stored_size.unsigned_abs(),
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
