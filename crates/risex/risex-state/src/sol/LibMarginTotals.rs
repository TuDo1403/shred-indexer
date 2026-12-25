//! `LibMarginTotals`: an account's balances from the totals of its portfolio fold (M§5.2). The contract's
//! `IPerpsAccount.Totals` is [`Facts`].
//!
//! @sol-file src/libraries/exchanges/perps/engine/projection/LibMarginTotals.sol

use crate::{
    margin::Facts,
    math::{MathError, signed},
};
use alloy::primitives::{I256, U256};

fn add_u(a: U256, b: U256) -> Result<U256, MathError> {
    a.checked_add(b).ok_or(MathError::Overflow)
}

fn add_i(a: I256, b: I256) -> Result<I256, MathError> {
    a.checked_add(b).ok_or(MathError::Overflow)
}

fn sub_i(a: I256, b: I256) -> Result<I256, MathError> {
    a.checked_sub(b).ok_or(MathError::Overflow)
}

/// Total collateral: `stored + pnl - funding`.
///
/// @sol :29 collateral
pub fn collateral(self_: &Facts, stored: I256) -> Result<I256, MathError> {
    sub_i(add_i(stored, self_.pnl)?, self_.funding)
}

/// The Cross margin balance: `collateral + unsettled - usage`.
///
/// @sol :40 crossBalance
pub fn crossBalance(self_: &Facts, stored: I256) -> Result<I256, MathError> {
    sub_i(
        add_i(collateral(self_, stored)?, self_.unsettled)?,
        signed(self_.usage)?,
    )
}

/// `max(balance - im, 0)`.
///
/// @sol :63 freeBalance
pub fn freeBalance(self_: &Facts, balance: I256) -> Result<U256, MathError> {
    let free = sub_i(balance, signed(self_.im)?)?;
    Ok(if free.is_negative() {
        U256::ZERO
    } else {
        free.into_raw()
    })
}

/// Adds another market's part to the totals. On an error `self_` is left as it was: the contract reverts.
///
/// @sol :74 add
pub fn add(self_: &mut Facts, part: &Facts) -> Result<(), MathError> {
    *self_ = Facts {
        pnl: add_i(self_.pnl, part.pnl)?,
        funding: add_i(self_.funding, part.funding)?,
        unsettled: add_i(self_.unsettled, part.unsettled)?,
        usage: add_u(self_.usage, part.usage)?,
        im: add_u(self_.im, part.im)?,
        mm: add_u(self_.mm, part.mm)?,
        position_mm: add_u(self_.position_mm, part.position_mm)?,
        halted_profit: add_i(self_.halted_profit, part.halted_profit)?,
    };
    Ok(())
}
