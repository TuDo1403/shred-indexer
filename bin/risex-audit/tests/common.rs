//! Shared fixture loaders: one mainnet `PlaceOrder` transaction's trace and storage diff.
#![allow(clippy::unwrap_used, missing_docs, dead_code, unreachable_pub)]

use alloy::primitives::{Address, U256};
use risex_audit::trace::{Preimages, Step};

pub const FIXTURE_DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/audit/place_order"
);
pub const ROOTS_TOML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit/roots.toml");
pub const LAYOUT_JSON: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../audit/layout/layout.json"
);
pub const MAINNET_TOML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mainnet.toml");

pub fn fixture_steps() -> Vec<Step> {
    serde_json::from_slice(&std::fs::read(format!("{FIXTURE_DIR}/trace.steps.json")).unwrap())
        .unwrap()
}

pub fn fixture_preimages() -> Preimages {
    Preimages::from_steps(&fixture_steps()).0
}

pub fn fixture_diff_json() -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(format!("{FIXTURE_DIR}/diff.json")).unwrap()).unwrap()
}

/// Every slot the fixture transaction wrote, on either side of the diff, with its contract.
pub fn fixture_slots() -> Vec<(Address, U256)> {
    let diff = fixture_diff_json();
    let mut slots = std::collections::BTreeSet::new();
    for side in ["pre", "post"] {
        for (address, account) in diff[side].as_object().unwrap() {
            for slot in account["storage"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k)
            {
                slots.insert((
                    address.parse::<Address>().unwrap(),
                    slot.parse::<U256>().unwrap(),
                ));
            }
        }
    }
    slots.into_iter().collect()
}
