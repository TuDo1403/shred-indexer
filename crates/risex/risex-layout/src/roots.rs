//! The storage roots of the contracts' ERC-7201 namespaces.
//!
//! The contracts keep state in namespaces: each namespace's struct starts at a fixed root slot, and
//! everything inside it is reached by adding offsets and hashing mapping keys.

use std::{collections::BTreeMap, path::Path as FsPath};

use alloy::primitives::U256;
use eyre::{WrapErr, bail};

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
