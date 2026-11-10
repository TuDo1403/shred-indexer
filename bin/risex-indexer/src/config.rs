//! Which contracts the indexer listens to.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

use alloy::primitives::Address;
use eyre::{WrapErr, bail};
use serde::Deserialize;

#[derive(Deserialize)]
struct File {
    chain_id: u64,
    emitters: BTreeMap<String, Address>,
}

/// The contracts whose logs and storage writes the indexer attributes, by address.
///
/// Decoding alone cannot tell a RISEx event from the same event emitted by an unrelated contract, so every
/// log is first matched against this set.
#[derive(Debug, Clone, Default)]
pub struct Emitters {
    chain_id: u64,
    names: HashMap<Address, String>,
}

impl Emitters {
    /// A set with no contracts.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Reads the `chain_id` and `[emitters]` table (`name = "0x…"`) from a TOML file.
    pub fn load(path: &Path) -> eyre::Result<Self> {
        let text = std::fs::read_to_string(path)
            .wrap_err_with(|| format!("reading {}", path.display()))?;
        Self::parse(&text).wrap_err_with(|| format!("parsing {}", path.display()))
    }

    /// Parses the TOML text of a config file. Two names for one address are rejected: a log could then be
    /// attributed to either.
    pub fn parse(text: &str) -> eyre::Result<Self> {
        let file: File = toml::from_str(text)?;
        let mut names = HashMap::with_capacity(file.emitters.len());
        for (name, address) in file.emitters {
            if let Some(other) = names.insert(address, name.clone()) {
                bail!("{address} is listed twice, as `{other}` and `{name}`");
            }
        }
        Ok(Self {
            chain_id: file.chain_id,
            names,
        })
    }

    /// The chain these addresses belong to.
    pub const fn chain_id(&self) -> u64 {
        self.chain_id
    }

    /// The configured name of `address`, if it is one of ours.
    pub fn name(&self, address: &Address) -> Option<&str> {
        self.names.get(address).map(String::as_str)
    }
}
