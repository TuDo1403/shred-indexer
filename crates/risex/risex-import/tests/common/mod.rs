//! The repository's layout files and config, which the tests that import a whole state read.
#![allow(dead_code, unreachable_pub)]

use alloy::primitives::{U256, uint};

/// The EIP-1967 slot of a proxy's implementation, spelled out here and not taken from the crate under test.
pub const IMPLEMENTATION_SLOT: U256 =
    uint!(0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc_U256);

pub const ROOTS_TOML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../audit/roots.toml");
pub const LAYOUT_JSON: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../audit/layout/layout.json"
);
pub const MAINNET_TOML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../config/mainnet.toml");
