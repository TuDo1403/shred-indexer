//! The storage roots of the contracts' ERC-7201 namespaces.
//!
//! The contracts keep state in namespaces: each namespace's struct starts at a fixed root slot, and
//! everything inside it is reached by adding offsets and hashing mapping keys.

use std::{collections::BTreeMap, fmt, path::Path as FsPath};

use alloy::primitives::{B256, U256};
use eyre::{WrapErr, bail};

/// The farthest a slot can lie past a root or a hash and still be taken as inside that struct or array.
pub const MAX_OFFSET: u64 = 1 << 32;

/// Namespace given to slots below [`MAX_OFFSET`]: ordinary, non-namespaced contract storage.
pub const PLAIN: &str = "plain";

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
    /// way, for unwinding a slot.
    pub fn root(&self, namespace: &str) -> Option<U256> {
        self.by_slot
            .iter()
            .find(|(_, name)| *name == namespace)
            .map(|(slot, _)| *slot)
    }

    /// The greatest root at or below `slot`, and its namespace.
    pub fn root_at_or_below(&self, slot: U256) -> Option<(U256, &str)> {
        let (&root, namespace) = self.by_slot.range(..=slot).next_back()?;
        Some((root, namespace.as_str()))
    }
}

/// The namespace whose struct contains `slot`, and the slot's offset from its root.
pub fn containing(roots: &Roots, slot: U256) -> Option<(&str, u64)> {
    let (root, namespace) = roots.root_at_or_below(slot)?;
    let offset = slot - root;
    (offset < U256::from(MAX_OFFSET)).then(|| (namespace, offset.to::<u64>()))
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
