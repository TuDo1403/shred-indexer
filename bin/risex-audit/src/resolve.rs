//! Walks a written slot back to the storage root it hangs from.
//!
//! Given the hash preimages seen in a trace, a slot is unwound hop by hop until it lands on a root. The
//! roots and the path types are `risex-layout`'s; they are re-exported here under their old names.

use alloy::primitives::U256;
use risex_layout::roots::{Hop, HopKind, MAX_OFFSET, PLAIN, Path, Roots, containing};

use crate::trace::{Preimage, Preimages};

/// Hop limit when unwinding. Real paths are a handful of hops deep; the cap only bounds the walk.
const MAX_HOPS: usize = 16;

/// Unwinds `slot` to a root using the known preimages. `None` when the chain reaches a hash whose input was
/// never seen.
pub fn resolve(slot: U256, pre: &Preimages, roots: &Roots) -> Option<Path> {
    // Hops are collected innermost first while walking towards the root, then reversed.
    let mut hops = Vec::new();
    let mut position = slot;
    loop {
        if let Some((namespace, offset)) = containing(roots, position) {
            hops.reverse();
            return Some(Path {
                namespace: namespace.to_owned(),
                offset,
                hops,
            });
        }
        if position < U256::from(MAX_OFFSET) {
            hops.reverse();
            return Some(Path {
                namespace: PLAIN.to_owned(),
                offset: position.to::<u64>(),
                hops,
            });
        }
        if hops.len() == MAX_HOPS {
            return None;
        }
        let (hash, preimage) = pre.floor(position)?;
        let offset = (position - hash).to::<u64>();
        match preimage {
            Preimage::Mapping { key, base } => {
                hops.push(Hop {
                    kind: HopKind::Key(*key),
                    offset,
                });
                position = *base;
            }
            Preimage::Array { base } => {
                hops.push(Hop {
                    kind: HopKind::Index,
                    offset,
                });
                position = *base;
            }
        }
    }
}
