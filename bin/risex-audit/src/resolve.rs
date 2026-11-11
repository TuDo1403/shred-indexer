//! Walks a written slot back to the storage root it hangs from.
//!
//! The contracts keep state in ERC-7201 namespaces: each namespace's struct starts at a fixed root slot, and
//! everything inside it is reached by adding offsets and hashing mapping keys. Given the hash preimages seen
//! in a trace, a slot is unwound hop by hop until it lands on a root.

use std::{collections::BTreeMap, fmt, path::Path as FsPath};

use alloy::primitives::{B256, U256};
use eyre::{WrapErr, bail};

use crate::trace::{MAX_OFFSET, Preimage, Preimages};

/// Namespace given to slots below [`MAX_OFFSET`]: ordinary, non-namespaced contract storage.
pub const PLAIN: &str = "plain";

/// Hop limit when unwinding. Real paths are a handful of hops deep; the cap only bounds the walk.
const MAX_HOPS: usize = 16;

/// The root slot of every known namespace.
#[derive(Debug, Clone, Default)]
pub struct Roots {
    by_slot: BTreeMap<U256, String>,
}

impl Roots {
    /// Reads `"<namespace>" = "0x<root>"` lines from a TOML file.
    pub fn load(path: &FsPath) -> eyre::Result<Self> {
        let text = std::fs::read_to_string(path)
            .wrap_err_with(|| format!("reading {}", path.display()))?;
        Self::parse(&text).wrap_err_with(|| format!("parsing {}", path.display()))
    }

    /// Parses the TOML text. Two namespaces with one root are rejected: a slot could belong to either.
    pub fn parse(text: &str) -> eyre::Result<Self> {
        let table: BTreeMap<String, U256> = toml::from_str(text)?;
        let mut by_slot = BTreeMap::new();
        for (namespace, root) in table {
            if let Some(other) = by_slot.insert(root, namespace.clone()) {
                bail!("root {root:#x} is listed twice, as `{other}` and `{namespace}`");
            }
        }
        Ok(Self { by_slot })
    }

    /// The root slot of a namespace. A scan: there are a few dozen namespaces and the map is keyed the other
    /// way, for [`resolve`].
    pub fn root(&self, namespace: &str) -> Option<U256> {
        self.by_slot
            .iter()
            .find(|(_, name)| *name == namespace)
            .map(|(slot, _)| *slot)
    }

    /// The namespace whose struct contains `slot`, and the slot's offset from its root.
    fn containing(&self, slot: U256) -> Option<(&str, u64)> {
        let (&root, namespace) = self.by_slot.range(..=slot).next_back()?;
        let offset = slot - root;
        (offset < U256::from(MAX_OFFSET)).then(|| (namespace.as_str(), offset.to::<u64>()))
    }
}

/// How one hop was hashed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HopKind {
    /// A mapping lookup with this key.
    Key(B256),
    /// Into a dynamic array's data.
    Index,
}

/// One hash step away from the previous position, then `offset` slots further.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    /// Mapping key or array data.
    pub kind: HopKind,
    /// Slots past the hash: a field inside the mapping's value, or an element of the array.
    pub offset: u64,
}

/// Where a slot sits: a namespace root (or [`PLAIN`]), an offset from it, then hops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// The ERC-7201 namespace, or [`PLAIN`].
    pub namespace: String,
    /// Slots past the root at which the first hop (or the slot itself, with no hops) sits.
    pub offset: u64,
    /// Hash steps, outermost first.
    pub hops: Vec<Hop>,
}

impl fmt::Display for Path {
    /// `ns+0[0x2][0x883]+2`: `[key]` for a mapping, `[]` for array data, `+n` after a hop only when `n > 0`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}+{}", self.namespace, self.offset)?;
        for hop in &self.hops {
            match &hop.kind {
                HopKind::Key(key) => write!(f, "[{:#x}]", U256::from_be_bytes(key.0))?,
                HopKind::Index => write!(f, "[]")?,
            }
            if hop.offset > 0 {
                write!(f, "+{}", hop.offset)?;
            }
        }
        Ok(())
    }
}

/// Unwinds `slot` to a root using the known preimages. `None` when the chain reaches a hash whose input was
/// never seen.
pub fn resolve(slot: U256, pre: &Preimages, roots: &Roots) -> Option<Path> {
    // Hops are collected innermost first while walking towards the root, then reversed.
    let mut hops = Vec::new();
    let mut position = slot;
    loop {
        if let Some((namespace, offset)) = roots.containing(position) {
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
