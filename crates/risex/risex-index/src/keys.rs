//! Key layouts of the tables. Numbers are big-endian so that byte order is numeric order.
//!
//! | Table | Key |
//! |---|---|
//! | `acct` | user `u32`, block `u32`, tx `u16` |
//! | `txh` | first 8 bytes of the transaction hash, block `u32`, tx `u16` |
//! | `inex` | user `u32`, block `u32`, tx `u16`, market `u16`, reason `u8` |
//! | `pend` | address (20 bytes), block `u32`, tx `u16` |
//! | `hacc` | user `u32`, block `u32`, tx `u16` |
//! | `hleg` | user `u32`, market `u16`, block `u32`, tx `u16` |
//! | `hmkt` | market `u16`, block `u32`, tx `u16` |
//! | `hblk` | block `u32` |
//!
//! A transaction hash is looked up by prefix: the position is part of the key, so two hashes that share their
//! first 8 bytes are simply two entries under one prefix.

use alloy::primitives::{Address, B256};
use risex_state::reduce::Inexact;

use crate::Pos;

fn put_pos(out: &mut [u8], pos: Pos) {
    out[..4].copy_from_slice(&pos.block.to_be_bytes());
    out[4..6].copy_from_slice(&pos.tx.to_be_bytes());
}

/// The position held in the last six bytes of a key; panics on a shorter key, which only a corrupt store has.
fn tail_pos(key: &[u8]) -> Pos {
    let t = &key[key.len() - 6..];
    Pos {
        block: u32::from_be_bytes([t[0], t[1], t[2], t[3]]),
        tx: u16::from_be_bytes([t[4], t[5]]),
    }
}

/// Key in `acct`.
pub fn acct(user: u32, pos: Pos) -> [u8; 10] {
    let mut k = [0; 10];
    k[..4].copy_from_slice(&user.to_be_bytes());
    put_pos(&mut k[4..], pos);
    k
}

/// The position of an `acct`, `txh` or `pend` key.
pub fn acct_pos(key: &[u8]) -> Pos {
    tail_pos(key)
}

/// Key in `txh`.
pub fn txh(hash: &B256, pos: Pos) -> [u8; 14] {
    let mut k = [0; 14];
    k[..8].copy_from_slice(&hash[..8]);
    put_pos(&mut k[8..], pos);
    k
}

/// The position of a `txh` key.
pub fn txh_pos(key: &[u8]) -> Pos {
    tail_pos(key)
}

/// Key in `pend`.
pub fn pend(address: &Address, pos: Pos) -> [u8; 26] {
    let mut k = [0; 26];
    k[..20].copy_from_slice(address.as_slice());
    put_pos(&mut k[20..], pos);
    k
}

/// The position of a `pend` key.
pub fn pend_pos(key: &[u8]) -> Pos {
    tail_pos(key)
}

/// Key in `inex`. The reason is part of the key: one transaction can make the same position inexact for two
/// reasons, and neither is lost.
pub fn inex(user: u32, pos: Pos, market: u16, reason: u8) -> [u8; 13] {
    let mut k = [0; 13];
    k[..4].copy_from_slice(&user.to_be_bytes());
    put_pos(&mut k[4..], pos);
    k[10..12].copy_from_slice(&market.to_be_bytes());
    k[12] = reason;
    k
}

/// The reason byte of an `inex` key: 1 `TakerFlip`, 2 `IsolatedMakerCredit`, 3 `RestingGap`. A store keeps these
/// bytes, so they never change and a new reason takes the next one.
pub(crate) const fn reason_code(why: Inexact) -> u8 {
    match why {
        Inexact::TakerFlip => 1,
        Inexact::IsolatedMakerCredit => 2,
        Inexact::RestingGap => 3,
    }
}

/// The reason a byte of an `inex` key codes; `None` for a byte [`reason_code`] never gives.
pub(crate) const fn reason_of(code: u8) -> Option<Inexact> {
    match code {
        1 => Some(Inexact::TakerFlip),
        2 => Some(Inexact::IsolatedMakerCredit),
        3 => Some(Inexact::RestingGap),
        _ => None,
    }
}

/// Key in `hacc`: an account's record as it was after the transaction.
pub fn hacc(user: u32, pos: Pos) -> [u8; 10] {
    acct(user, pos)
}

/// Key in `hleg`: an account's leg in a market as it was after the transaction.
pub fn hleg(user: u32, market: u16, pos: Pos) -> [u8; 12] {
    let mut k = [0; 12];
    k[..4].copy_from_slice(&user.to_be_bytes());
    k[4..6].copy_from_slice(&market.to_be_bytes());
    put_pos(&mut k[6..], pos);
    k
}

/// Key in `hmkt`: a market's row as it was after the transaction.
pub fn hmkt(market: u16, pos: Pos) -> [u8; 8] {
    let mut k = [0; 8];
    k[..2].copy_from_slice(&market.to_be_bytes());
    put_pos(&mut k[2..], pos);
    k
}

/// The market of an `hmkt` key.
pub(crate) fn hmkt_market(key: &[u8]) -> u16 {
    u16::from_be_bytes([key[0], key[1]])
}

/// The position of an `hacc`, `hleg` or `hmkt` key.
pub(crate) fn hist_pos(key: &[u8]) -> Pos {
    tail_pos(key)
}

/// Key in `hblk`: a block's hash and timestamp.
pub const fn hblk(block: u32) -> [u8; 4] {
    block.to_be_bytes()
}
