//! The repository's layout files, which the tests that locate fields in them read.
#![allow(dead_code, unreachable_pub)]

pub const ROOTS_TOML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../audit/roots.toml");
pub const LAYOUT_JSON: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../audit/layout/layout.json"
);
