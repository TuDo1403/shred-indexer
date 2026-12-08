//! Stored structs decoded from their raw storage words, as contracts v0.1.30 and v0.1.31 pack them.
//!
//! One decoder per struct, shared by the audit's verifier (which reads a transaction's pre-state) and its margin
//! replay, the bootstrap (which reads storage at a block) and `risex-dapp`'s exact settling (which reads the words of a
//! shred), so that none of them can disagree on a field. The packing is that of `audit/layout/layout.json`; the
//! bootstrap tests place every field through the layout and read it back through these.

use alloy::primitives::{Address, I256, U256};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
    state::{CustomFee, FeeTier, Funding, Market},
};

/// `bytes` bytes of `word` starting `offset` bytes from its low-order end.
fn bits(word: U256, offset: usize, bytes: usize) -> U256 {
    (word >> (8 * offset)) & ((U256::from(1) << (8 * bytes)) - U256::from(1))
}

/// The same as a signed integer of that width.
fn int(word: U256, offset: usize, bytes: usize) -> i128 {
    let unused = 128 - 8 * bytes as u32;
    ((bits(word, offset, bytes).to::<u128>() << unused) as i128) >> unused
}

/// A signed storage member of `bytes` bytes at the low end of `word`, as `i128`.
pub fn signed(word: U256, bytes: u32) -> i128 {
    int(word, 0, bytes as usize)
}

/// `IPerpsAccount.Position` from its two words: size and quote, then funding snapshot, leverage, margin
/// mode and isolated balance.
pub fn decode_position(slot0: U256, slot1: U256) -> Position {
    Position {
        size: int(slot0, 0, 16),
        quote: int(slot0, 16, 16),
        last_funding: int(slot1, 0, 16),
        leverage: bits(slot1, 16, 1).to(),
        margin_mode: if bits(slot1, 17, 1).is_zero() {
            MarginMode::Cross
        } else {
            MarginMode::Isolated
        },
        isolated_balance: bits(slot1, 18, 14).to(),
    }
}

/// `IPerpsMarketConfig.PerpsMarket` from words 1 to 3 of the struct (word 0 is the name): the config the
/// fill formulas read and the open interest. Funding lives in another contract and is left at its default.
pub fn decode_market(slot1: U256, slot2: U256, slot3: U256) -> Market {
    Market {
        quote_token: Address::from_word(bits(slot1, 0, 20).into()),
        max_leverage: bits(slot1, 21, 1).to(),
        maintenance_margin_factor: bits(slot1, 22, 10),
        step_size: bits(slot2, 12, 8).to(),
        step_price: bits(slot2, 20, 8).to(),
        open_interest: bits(slot3, 0, 16).to(),
        funding: Funding::default(),
    }
}

/// `CompactFundingRateState` from its first word.
pub fn decode_funding(slot0: U256) -> Funding {
    Funding {
        accumulated: int(slot0, 0, 16),
        current_rate: int(slot0, 16, 12),
        last_updated_at: bits(slot0, 28, 4).to(),
    }
}

/// `IFeeManager.FeeTier` from its two words, one `CustomFee` each.
pub fn decode_fee_tier(maker: U256, taker: U256) -> FeeTier {
    let side = |word| CustomFee {
        fee_ppm: int(word, 0, 2) as i16,
        is_set: !bits(word, 2, 1).is_zero(),
    };
    FeeTier {
        maker: side(maker),
        taker: side(taker),
    }
}

/// A collateral balance: an `int256` in WAD.
pub const fn decode_balance(word: U256) -> I256 {
    I256::from_raw(word)
}

/// `IPerpsAccount.RestingGaps` from its word.
pub fn decode_gaps(word: U256) -> Gaps {
    Gaps {
        bid: bits(word, 0, 16).to(),
        ask: bits(word, 16, 16).to(),
    }
}

/// A holder's balance of a collateral token, from the word of the token's balance mapping. Circle's USDC keeps the
/// holder's blacklist flag in the top bit of the same word (`balanceAndBlacklistStates`) and no balance reaches
/// it, so the bit is cleared for every token.
pub fn decode_token_balance(word: U256) -> U256 {
    word & (U256::MAX >> 1)
}
