//! `LibPerpsRiskResolution`: the liquidation predicates (M§5.4). The contract passes its `RiskSnapshot`
//! struct; the functions here take its two fields, in the struct's order.
//!
//! @sol-file src/libraries/exchanges/perps/engine/risk/LibPerpsRiskResolution.sol

use super::{FixedPointMathLib::sMulWad, LibConstant::CLOSEOUT_MARGIN_FACTOR};
use crate::math::{MathError, signed};
use alloy::primitives::{I256, U256};

/// `balance < maintenanceMargin`: `liquidate()` accepts it.
///
/// @sol :65 isUnhealthy
pub fn isUnhealthy(balance: I256, maintenanceMargin: U256) -> Result<bool, MathError> {
    Ok(balance < signed(maintenanceMargin)?)
}

/// `balance <= maintenanceMargin * CLOSEOUT_MARGIN_FACTOR`: a takeover, not a liquidation.
///
/// @sol :75 isInCloseout
pub fn isInCloseout(balance: I256, maintenanceMargin: U256) -> Result<bool, MathError> {
    let closeout = sMulWad(
        signed(maintenanceMargin)?,
        I256::unchecked_from(CLOSEOUT_MARGIN_FACTOR),
    )?;
    Ok(balance <= closeout)
}
