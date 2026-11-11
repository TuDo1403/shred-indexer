//! Finds the storage slot of a named field: the forward walk of the layout that [`crate::layout::name`] does
//! backward. The verifier uses it to read a position or a balance out of a transaction's pre-state.

use alloy::primitives::{Address, B256, U256, keccak256};

use crate::{layout::Layout, resolve::Roots};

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

/// Forward walk of the layout: namespace root, then members and mapping keys, to one value member. `None`
/// when the namespace or a member is unknown, a step does not fit the type it is applied to, or the path
/// ends on a struct, mapping or array instead of a value.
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
