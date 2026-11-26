//! The repository's layout files and config, which the tests that import a whole state read.
#![allow(dead_code, unreachable_pub)]

pub const ROOTS_TOML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../audit/roots.toml");
pub const LAYOUT_JSON: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../audit/layout/layout.json"
);
pub const MAINNET_TOML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../config/mainnet.toml");
