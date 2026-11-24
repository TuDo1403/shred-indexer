//! The scale and the error of the contracts' arithmetic (R§1.3). The formulas themselves are mirrored in
//! [`crate::sol`].

use alloy::primitives::{I256, U256};

/// 1e18, the fixed-point scale of sizes, prices, quotes and funding.
pub const WAD: u128 = 1_000_000_000_000_000_000;

/// Where the contract's checked arithmetic would revert.
#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
pub enum MathError {
    /// A result or intermediate does not fit the width the contract computes it in, or a division by zero.
    #[error("arithmetic overflow or division by zero where the contract reverts")]
    Overflow,
}

/// `toInt256`: a value above the signed range is an error.
pub(crate) fn signed(x: U256) -> Result<I256, MathError> {
    I256::try_from(x).map_err(|_| MathError::Overflow)
}
