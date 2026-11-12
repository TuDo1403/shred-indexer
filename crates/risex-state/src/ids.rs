//! Order sides, order-id bit layouts and unit conversions (R§1.2, R§1.4).

use crate::math::{MathError, WAD};
use alloy::primitives::U256;
use serde::{Deserialize, Serialize};

/// `IOrdersManager.OrderSide`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Side {
    /// Bid.
    Buy = 0,
    /// Ask.
    Sell = 1,
}

impl Side {
    /// The other side of the book.
    pub const fn opposite(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }

    const fn from_bit(bit: u64) -> Self {
        if bit & 1 == 0 { Self::Buy } else { Self::Sell }
    }
}

/// A 56-bit wide order id: bit 0 resting flag, bit 1 side, bits 2..=33 owner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WideOrderId(pub u64);

impl WideOrderId {
    /// True for an order resting on the book, false for the ephemeral id minted for a placement.
    pub const fn is_resting(self) -> bool {
        self.0 & 1 == 1
    }
    /// The order's side.
    pub const fn side(self) -> Side {
        Side::from_bit(self.0 >> 1)
    }
    /// The owner's user id. The cast drops the slot or nonce above bit 33, as the contract's `uint32(id >> 2)`.
    pub const fn owner(self) -> u32 {
        (self.0 >> 2) as u32
    }
}

/// A 40-bit resting order id: bit 0 side, bits 1..=32 owner, bits 33..=39 slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RestingOrderId(pub u64);

impl RestingOrderId {
    /// The id of `owner`'s order in `slot` (0 to 127) on `side`.
    pub const fn new(side: Side, owner: u32, slot: u8) -> Self {
        Self(((slot as u64) << 33) | ((owner as u64) << 1) | side as u64)
    }
    /// The order's side.
    pub const fn side(self) -> Side {
        Side::from_bit(self.0)
    }
    /// The owner's user id.
    pub const fn owner(self) -> u32 {
        (self.0 >> 1) as u32
    }
    /// The owner's order slot, 0 to 127.
    pub const fn slot(self) -> u8 {
        ((self.0 >> 33) & 0x7f) as u8
    }
    /// The same order as a wide id: shifted up one bit with the resting flag set.
    pub const fn widen(self) -> WideOrderId {
        WideOrderId((self.0 << 1) | 1)
    }
}

/// Price of a tick in WAD: `tick * stepPrice`, exact.
pub fn tick_price(tick: u32, step_price: u64) -> U256 {
    U256::from(tick) * U256::from(step_price)
}

/// A token amount in its native decimals as WAD: `floor(raw * 1e18 / 10^decimals)`.
pub fn to_wad(raw_amount: U256, decimals: u8) -> Result<U256, MathError> {
    let scale = U256::from(10)
        .checked_pow(U256::from(decimals))
        .ok_or(MathError::Overflow)?;
    Ok(raw_amount
        .checked_mul(U256::from(WAD))
        .ok_or(MathError::Overflow)?
        / scale)
}
