//! Which contracts version applies from which block, and which addresses are tracked in it.
//!
//! The event log stores raw logs, so a boundary is needed only where the tracked list changes or a reducer
//! could exist. The backfill never fetches a block no entry covers, and never lets a segment cross a boundary.

use std::{collections::BTreeMap, path::Path};

use alloy::primitives::Address;
use rise_log::Meta;
use serde::Deserialize;

use crate::{
    ConfigError,
    emitters::{Emitters, in_file, read},
};

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    version: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    from: u64,
    contracts: String,
    reducer: bool,
    layout: Option<String>,
    tracked: Option<Vec<Address>>,
    #[serde(default)]
    implementations: BTreeMap<String, Vec<Address>>,
}

/// One entry: it holds from `from` to the block before the next entry's `from`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The first block it applies to.
    pub from: u64,
    /// The label stored in every segment's header.
    pub contracts: String,
    /// Whether a reducer exists for it, so that state does.
    pub reducer: bool,
    /// The tag (`audit/layout/SOURCE`) of the storage layout that reads this range's state correctly: a layout is
    /// generated from one release and may read its neighbour's storage when the two differ only in padding. `None`
    /// where no import is supported.
    pub layout: Option<String>,
    /// The addresses whose logs a segment of this range holds, ascending.
    pub tracked: Vec<Address>,
    /// Per proxy name of `config/mainnet.toml` `[emitters]`, the implementations it runs in this range.
    pub implementations: BTreeMap<String, Vec<Address>>,
}

impl Version {
    /// The segment header for a range of this version.
    pub fn meta(&self, chain_id: u64) -> Meta {
        Meta {
            chain_id,
            contracts: self.contracts.clone(),
            tracked: self.tracked.clone(),
        }
    }
}

/// Where a command looks for the versions file when it is not given one: relative to the repository root, which is
/// the working directory of the commands and of the image.
pub const DEFAULT_VERSIONS: &str = "config/versions.toml";

/// The entries of a versions file, oldest first.
#[derive(Debug, Clone)]
pub struct Versions(Vec<Version>);

impl Versions {
    /// Reads a versions file. An omitted `tracked` is the addresses of `emitters`.
    pub fn load(path: &Path, emitters: &Emitters) -> Result<Self, ConfigError> {
        Self::parse(&read(path)?, emitters).map_err(|e| in_file(path, e))
    }

    /// Parses the text of a versions file. Entries must ascend strictly by `from`: an overlap would make
    /// the version of a block depend on the order.
    pub fn parse(text: &str, emitters: &Emitters) -> Result<Self, ConfigError> {
        let file: File = toml::from_str(text)?;
        if file.version.is_empty() {
            return Err(ConfigError::NoVersion);
        }
        let mut out: Vec<Version> = Vec::with_capacity(file.version.len());
        for entry in file.version {
            if let Some(last) = out.last()
                && entry.from <= last.from
            {
                return Err(ConfigError::VersionOrder {
                    from: entry.from,
                    after: last.from,
                });
            }
            let mut tracked = entry.tracked.unwrap_or_else(|| emitters.addresses());
            // The list is part of a segment's identity, so one order only.
            tracked.sort_unstable();
            tracked.dedup();
            out.push(Version {
                from: entry.from,
                contracts: entry.contracts,
                reducer: entry.reducer,
                layout: entry.layout,
                tracked,
                implementations: entry.implementations,
            });
        }
        Ok(Self(out))
    }

    /// The entries, oldest first.
    pub fn iter(&self) -> std::slice::Iter<'_, Version> {
        self.0.iter()
    }

    /// The version `block` belongs to; `None` before the first entry.
    pub fn at(&self, block: u64) -> Option<&Version> {
        self.0.iter().rev().find(|v| v.from <= block)
    }

    /// Whether `proxy` running `implementation` is expected at `block`: the entry holding `block` lists it or, at
    /// the first block of an entry, the entry before does. That block holds the `Upgraded` logs that open the
    /// release, so a proxy checked as it is applied may still run the old implementation. Anywhere else only the
    /// entry holding `block` counts: a proxy rolled back to the previous release is not expected.
    pub fn known_implementation(&self, block: u64, proxy: &str, implementation: Address) -> bool {
        let Some(i) = self.0.iter().rposition(|v| v.from <= block) else {
            return false;
        };
        let first = if block == self.0[i].from {
            i.saturating_sub(1)
        } else {
            i
        };
        self.0[first..=i].iter().any(|v| {
            v.implementations
                .get(proxy)
                .is_some_and(|list| list.contains(&implementation))
        })
    }

    /// The newest entry. A file has at least one: `parse` refuses an empty one.
    pub fn newest(&self) -> &Version {
        self.0.last().expect("parse refuses a file with no entry")
    }

    /// `from..=to` cut at the boundaries, each part with its version. A part before the first entry is
    /// left out.
    pub fn split(&self, from: u64, to: u64) -> Vec<(u64, u64, &Version)> {
        let mut out = Vec::new();
        for (i, v) in self.0.iter().enumerate() {
            let end = self.0.get(i + 1).map_or(u64::MAX, |next| next.from - 1);
            let (a, b) = (from.max(v.from), to.min(end));
            if a <= b {
                out.push((a, b, v));
            }
        }
        out
    }
}
