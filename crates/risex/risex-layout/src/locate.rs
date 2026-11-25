//! Finds the storage slot of a named field: the forward walk of the layout that [`crate::layout::name`] does
//! backward. The verifier uses it to read a position or a balance out of a transaction's pre-state.

use alloy::primitives::{Address, B256, U256, keccak256};

use crate::{layout::Layout, roots::Roots};

/// One step from a namespace root towards a value member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step<'a> {
    /// A struct member, by its Solidity name.
    Member(&'a str),
    /// A mapping lookup. The key is left-padded to 32 bytes, as Solidity hashes it.
    Key(B256),
    /// The per-protocol instance of a namespace that is instantiated once per protocol (fees, the order book):
    /// the struct sits at `keccak(protocol ‖ root)`. Only valid as the first step.
    Scope(Address),
    /// An element of a dynamic array. Its data starts at `keccak(slot)`; elements of at most 16 bytes are
    /// packed `32 / bytes` to a slot from the low-order end, larger ones take whole slots.
    Element(u64),
    /// An element of a fixed-size array of whole-slot elements: element `i` is `i` element sizes into the
    /// array, in place.
    Index(u64),
    /// The array's own slot, which holds its length. Only valid as the last step.
    Length,
}

/// Where a value member lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    /// The storage slot.
    pub slot: U256,
    /// First byte of the member inside the slot, counted from the low-order end.
    pub byte_offset: u8,
    /// Width in bytes.
    pub bytes: u8,
}

/// The slot of `keccak256(key ‖ base)`: a mapping entry, and also a scoped namespace's instance.
fn hashed(key: B256, base: U256) -> U256 {
    U256::from_be_bytes(keccak256([key.0, base.to_be_bytes::<32>()].concat()).0)
}

/// The slot of `holder`'s entry in a token's `mapping(address => uint256)` of balances, kept at `mapping_slot`.
/// A token is not one of the contracts: its layout is not in the files, so the mapping's slot is configuration.
pub fn token_balance_slot(holder: Address, mapping_slot: u64) -> U256 {
    hashed(holder.into_word(), U256::from(mapping_slot))
}

/// Whether `value` is in the address set of Solady's `EnumerableSetLib` whose `_spacer` slot is `set`, reading each word
/// it needs through `word`. The set keeps up to three values in the three slots after its root slot, the first packed
/// with the length (zero while it is that small), and past that a slot of positions: the contract's `contains`, read from
/// storage. The root slot is `keccak256(set ‖ 0x978aab92)`, the library's seed.
pub fn address_set_contains<E>(
    set: U256,
    value: Address,
    mut word: impl FnMut(U256) -> Result<U256, E>,
) -> Result<bool, E> {
    // The library refuses the zero address (its sentinel); no set holds it.
    if value.is_zero() {
        return Ok(false);
    }
    let root = U256::from_be_bytes(
        keccak256([&set.to_be_bytes::<32>()[..], &[0x97, 0x8a, 0xab, 0x92]].concat()).0,
    );
    let packed = word(root)?;
    // The low 96 bits, below the value of the 0th entry packed in the high 160.
    let length = packed & U256::from_limbs([u64::MAX, u32::MAX.into(), 0, 0]);
    let wanted = U256::from_be_slice(value.as_slice());
    if length.is_zero() {
        for i in 0..3_u64 {
            let held = if i == 0 {
                packed
            } else {
                word(root + U256::from(i))?
            };
            if held >> 96 == wanted {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let position = hashed(value.into_word(), root);
    Ok(!word(position)?.is_zero())
}

/// Forward walk of the layout: namespace root, then members, mapping keys and array elements, to one value
/// member or an array's length. `None` when the namespace or a member is unknown, a step does not fit the
/// type it is applied to, or the path ends on a struct, mapping or array instead of a value.
pub fn locate(
    roots: &Roots,
    layout: &Layout,
    namespace: &str,
    path: &[Step<'_>],
) -> Option<Location> {
    let mut slot = roots.root(namespace)?;
    let mut ty = layout.namespace(namespace)?;
    let mut byte_offset = 0;
    for (i, step) in path.iter().enumerate() {
        match step {
            Step::Scope(protocol) if i == 0 => slot = hashed(protocol.into_word(), slot),
            Step::Scope(_) => return None,
            Step::Member(label) => {
                let (member_slot, offset, member_ty) = layout.member(ty, label)?;
                slot += U256::from(member_slot);
                byte_offset = offset;
                ty = member_ty;
            }
            Step::Key(key) => {
                ty = layout.mapping_value(ty, key)?;
                slot = hashed(*key, slot);
                byte_offset = 0;
            }
            Step::Element(index) => {
                let (base, bytes) = layout.array_element(ty)?;
                let data = U256::from_be_bytes(keccak256(slot.to_be_bytes::<32>()).0);
                if bytes <= 16 {
                    let per_slot = 32 / bytes;
                    slot = data + U256::from(index / per_slot);
                    byte_offset = ((index % per_slot) * bytes) as u8;
                } else {
                    slot = data + U256::from(*index) * U256::from(bytes.div_ceil(32));
                    byte_offset = 0;
                }
                ty = base;
            }
            Step::Index(index) => {
                let (base, element_slots, length) = layout.fixed_array(ty)?;
                if *index >= length {
                    return None;
                }
                slot += U256::from(*index) * U256::from(element_slots);
                byte_offset = 0;
                ty = base;
            }
            Step::Length => {
                layout.array_element(ty)?;
                return (i + 1 == path.len()).then_some(Location {
                    slot,
                    byte_offset: 0,
                    bytes: 32,
                });
            }
        }
    }
    Some(Location {
        slot,
        byte_offset,
        bytes: layout.value_bytes(ty)?,
    })
}

/// The member's bytes cut out of a storage word, right-aligned.
pub fn extract(word: U256, at: &Location) -> U256 {
    let shifted = word >> (8 * usize::from(at.byte_offset));
    // A full-slot member would shift the mask out of range.
    if at.bytes >= 32 {
        shifted
    } else {
        shifted & ((U256::from(1) << (8 * usize::from(at.bytes))) - U256::from(1))
    }
}
