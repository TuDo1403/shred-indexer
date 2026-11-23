//! Reading storage inside the node: a reader contract sent with the call that runs it.
//!
//! `eth_call` takes a state override, which sets the code of an address for that one call and leaves its
//! storage as it is at the block. [`READER_CODE`] set as the code of the contract being read, with the slots
//! as calldata, answers with the words of those slots. Nothing is deployed, no transaction is sent, and the
//! node forgets the code when the call returns. One call carries tens of thousands of slots, where a JSON-RPC
//! batch of `eth_getStorageAt` carries a hundred.

use alloy::primitives::U256;
use eyre::ensure;

/// Slots in one call. A cold `SLOAD` costs 2,100 gas, so a call of this size costs about 105 million: a node
/// that caps gas below that rejects the call, and the route asks for smaller ones.
pub const OVERRIDE_CHUNK: usize = 50_000;
/// The least slots a call carries before the route gives up on overrides and reads by batches.
pub const OVERRIDE_FLOOR: usize = 1_000;
/// Calls in flight at once. Measured on the archive node: 1 call 36,000 slots/s, 8 calls 203,000, 16 calls
/// 263,000.
pub const OVERRIDE_CONCURRENT: usize = 16;

/// The reader: for each 32-byte word of the calldata, `SLOAD` it, and return all the results in order.
///
/// ```text
/// 00  PUSH1 0                           i = 0
/// 02  JUMPDEST                          loop:
/// 03  DUP1 CALLDATASIZE GT ISZERO       calldatasize <= i
/// 07  PUSH1 0x15 JUMPI                  then end
/// 0a  DUP1 CALLDATALOAD SLOAD DUP2 MSTORE   mem[i] = sload(calldata[i])
/// 0f  PUSH1 0x20 ADD                    i += 32
/// 12  PUSH1 2 JUMP                      loop
/// 15  JUMPDEST                          end:
/// 16  CALLDATASIZE PUSH1 0 RETURN       return mem[0 .. calldatasize]
/// ```
///
/// It has no `SSTORE`, no call and no `CREATE`: all it can do is read the storage of the address it is set
/// on. A node that ignores the override runs the contract's real code on these bytes instead; the route's
/// spot check against `eth_getStorageAt` is what catches that.
pub const READER_CODE: [u8; 26] = [
    0x60, 0x00, 0x5b, 0x80, 0x36, 0x11, 0x15, 0x60, 0x15, 0x57, 0x80, 0x35, 0x54, 0x81, 0x52, 0x60,
    0x20, 0x01, 0x60, 0x02, 0x56, 0x5b, 0x36, 0x60, 0x00, 0xf3,
];

/// The calldata for `slots`: 32 bytes each, big-endian.
pub fn encode_slots(slots: &[U256]) -> Vec<u8> {
    slots
        .iter()
        .flat_map(|slot| slot.to_be_bytes::<32>())
        .collect()
}

/// The `expected` words of a reply. Fails unless the reply is exactly 32 bytes a word: a short or long reply
/// is not an answer, whatever it starts with.
pub fn decode_words(bytes: &[u8], expected: usize) -> eyre::Result<Vec<U256>> {
    ensure!(
        bytes.len() == 32 * expected,
        "expected {} bytes ({expected} words), got {}",
        32 * expected,
        bytes.len()
    );
    Ok(bytes
        .chunks_exact(32)
        .map(|word| U256::from_be_slice(word))
        .collect())
}
