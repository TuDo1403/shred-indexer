//! What the indexer is configured with: the tracked contracts (`config/mainnet.toml`), the collateral tokens'
//! decimals, and which contracts version applies from which block (`config/versions.toml`).

mod emitters;
mod versions;

pub use emitters::{Emitters, load_tokens};
pub use versions::{Version, Versions};
