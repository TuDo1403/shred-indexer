//! What the indexer is configured with: the tracked contracts (`config/mainnet.toml`), the collateral tokens'
//! decimals, and which contracts version applies from which block (`config/versions.toml`).

use std::path::PathBuf;

use alloy::primitives::Address;

mod emitters;
mod versions;

pub use emitters::{Emitters, load_tokens};
pub use versions::{Version, Versions};

/// Why a configuration file could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("reading {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// What the disk said.
        source: std::io::Error,
    },
    /// The file was read and is not valid. `source` says why.
    #[error("parsing {}: {source}", path.display())]
    File {
        /// The file.
        path: PathBuf,
        /// What was wrong with its text.
        source: Box<ConfigError>,
    },
    /// The text is not TOML of the expected shape.
    #[error("{0}")]
    Toml(#[from] toml::de::Error),
    /// One address under two names: a log could be attributed to either.
    #[error("{address} is listed twice, as `{first}` and `{second}`")]
    DuplicateAddress {
        /// The address.
        address: Address,
        /// The name it was listed under first.
        first: String,
        /// The name that repeated it.
        second: String,
    },
    /// The config names no emitter of this name.
    #[error("the config names no `{0}`")]
    MissingEmitter(&'static str),
    /// A versions file with no entry.
    #[error("no [[version]] entry")]
    NoVersion,
    /// Entries that do not ascend strictly by `from`: the version of a block would depend on the order.
    #[error("entry from {from} does not follow the one from {after}")]
    VersionOrder {
        /// The entry that does not follow.
        from: u64,
        /// The one before it.
        after: u64,
    },
}
