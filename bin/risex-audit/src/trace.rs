//! Hash preimages rebuilt from an opcode trace.
//!
//! A mapping value lives at `keccak256(key ‖ base)` and a dynamic array's elements start at `keccak256(base)`.
//! To say which field a written slot belongs to we need those inputs, but the storage diff only shows the
//! resulting slot numbers. The node cannot return memory for a whole trace (the response exceeds its size cap),
//! so the inputs are rebuilt from the `MSTORE` steps that wrote them: each step's stack shows the offset and
//! the 32-byte word. The compiler writes both words of a mapping key hash with `MSTORE`, so this recovers them.
//! A region filled by a copy opcode instead would rebuild to stale bytes; every candidate is therefore checked
//! against the hash the trace shows on the following step, and dropped if it does not match.

use std::collections::{BTreeMap, HashMap};

use alloy::primitives::{B256, U256, keccak256};
use serde::Deserialize;

// `MAX_OFFSET`: a slot is taken to sit inside the value at a hash when it is fewer than this many slots above it.
// Far above any struct or fixed array in the contracts, and far below the distance between two unrelated hashes.
use crate::resolve::MAX_OFFSET;

/// One opcode step of a struct-log trace. Only these fields are read.
#[derive(Debug, Clone, Deserialize)]
pub struct Step {
    /// Opcode name.
    pub op: String,
    /// Call depth, starting at 1.
    pub depth: u32,
    /// Stack before the opcode runs, bottom first: the last element is the top.
    #[serde(default)]
    pub stack: Vec<U256>,
}

/// The input of one hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preimage {
    /// 64 bytes: a mapping entry. The value sits at the hash.
    Mapping {
        /// The mapping key, left-padded to 32 bytes as it was hashed.
        key: B256,
        /// The slot of the mapping itself.
        base: U256,
    },
    /// 32 bytes: a dynamic array's data. Element 0 sits at the hash.
    Array {
        /// The slot holding the array's length.
        base: U256,
    },
}

/// Verified preimages, ordered by hash.
#[derive(Debug, Default)]
pub struct Preimages {
    by_hash: BTreeMap<U256, Preimage>,
}

impl Preimages {
    /// Rebuilds preimages from a trace. The second value counts candidates discarded because their rebuilt
    /// bytes did not hash to the result the trace shows.
    pub fn from_steps(steps: &[Step]) -> (Self, u32) {
        // Last word written by MSTORE at each (call depth, memory offset). Memory is per call frame; keying by
        // depth is enough because a frame's stale entries can only produce a candidate that fails the hash check.
        let mut memory: HashMap<(u32, U256), U256> = HashMap::new();
        let mut by_hash = BTreeMap::new();
        let mut discarded = 0;

        for (i, step) in steps.iter().enumerate() {
            let [.., second, top] = step.stack.as_slice() else {
                continue;
            };
            match step.op.as_str() {
                // MSTORE(offset, value): offset on top.
                "MSTORE" => {
                    memory.insert((step.depth, *top), *second);
                }
                // KECCAK256(offset, length): offset on top.
                "KECCAK256" | "SHA3" => {
                    let (offset, length) = (*top, *second);
                    let word = |n: u64| memory.get(&(step.depth, offset + U256::from(n))).copied();
                    let preimage = if length == U256::from(64) {
                        word(0).zip(word(32)).map(|(key, base)| Preimage::Mapping {
                            key: key.into(),
                            base,
                        })
                    } else if length == U256::from(32) {
                        word(0).map(|base| Preimage::Array { base })
                    } else {
                        None
                    };
                    // The hash result is the stack top of the next step.
                    let result = steps.get(i + 1).and_then(|next| next.stack.last());
                    let (Some(preimage), Some(&result)) = (preimage, result) else {
                        continue;
                    };
                    if hash_of(&preimage) == result {
                        by_hash.insert(result, preimage);
                    } else {
                        discarded += 1;
                    }
                }
                _ => {}
            }
        }
        (Self { by_hash }, discarded)
    }

    /// Adds every preimage of `other`.
    pub fn merge(&mut self, other: Self) {
        self.by_hash.extend(other.by_hash);
    }

    /// Number of distinct hashes known.
    pub fn len(&self) -> usize {
        self.by_hash.len()
    }

    /// Whether no hash is known.
    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }

    /// The greatest known hash `h <= slot` with `slot - h < MAX_OFFSET`, and its preimage.
    pub fn floor(&self, slot: U256) -> Option<(U256, &Preimage)> {
        let (&hash, preimage) = self.by_hash.range(..=slot).next_back()?;
        (slot - hash < U256::from(MAX_OFFSET)).then_some((hash, preimage))
    }
}

fn hash_of(preimage: &Preimage) -> U256 {
    let digest = match preimage {
        Preimage::Mapping { key, base } => keccak256([key.0, base.to_be_bytes::<32>()].concat()),
        Preimage::Array { base } => keccak256(base.to_be_bytes::<32>()),
    };
    U256::from_be_bytes(digest.0)
}
