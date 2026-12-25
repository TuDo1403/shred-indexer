//! Shared fixture loaders: one mainnet `PlaceOrder` transaction's trace and storage diff.
#![allow(clippy::unwrap_used, missing_docs, dead_code, unreachable_pub)]

use std::path::Path;

use alloy::{
    primitives::{Address, B256, U256},
    sol_types::SolEvent,
};
use rise_source::write_envelope;
use risex_abi::RisexEvents::DepositedCollateral;
use risex_audit::shadow::ShadowArgs;
use risex_audit::trace::{Preimages, Step};
use risex_state::state::{Contracts, State};
use serde_json::json;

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

pub const TOKEN: Address = Address::repeat_byte(0x70);
pub const ALICE: Address = Address::repeat_byte(0xaa);
pub const CM: Address = Address::repeat_byte(3);

/// A snapshot at block 100 with one registered account, and the recorded blocks 101 and 102: a deposit of
/// that account, then a deposit of an account the registry does not know.
pub fn shadow_fixture(dir: &Path) -> ShadowArgs {
    let contract = Address::repeat_byte;
    let mut state = State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: CM,
        collateral_limit_keeper: Address::repeat_byte(0x9a),
        fee_manager: contract(4),
        funding: contract(5),
        account_registry: contract(6),
        oracle: contract(7),
        stork: contract(8),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    state.register(ALICE, 9);
    state.set_token_decimals(TOKEN, 6);
    // The manager already holds what block 101 deposits: the recording carries no token `Transfer` that would say so.
    state.set_manager_balance(TOKEN, U256::from(5_000_000));
    let snapshot = dir.join("in.snap");
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        100,
        B256::repeat_byte(100),
        1_000,
        &state,
    )
    .unwrap();

    let recordings = dir.join("recordings");
    std::fs::create_dir(&recordings).unwrap();
    for (number, receiver) in [(101u64, ALICE), (102, Address::repeat_byte(0xbb))] {
        let deposit = DepositedCollateral {
            payer: receiver,
            receiver,
            token: TOKEN,
            amount: U256::from(5_000_000),
        }
        .encode_log_data();
        let receipts = json!([{
            "transactionIndex": "0x0",
            "transactionHash": B256::repeat_byte(number as u8 + 100),
            "from": Address::ZERO,
            "logs": [{ "logIndex": "0x0", "address": CM, "topics": deposit.topics(), "data": deposit.data }],
        }]);
        std::fs::write(
            recordings.join(format!("{number}.json")),
            write_envelope(
                number,
                B256::repeat_byte(number as u8),
                1_000 + number,
                &receipts,
            ),
        )
        .unwrap();
    }
    let config = dir.join("shadow-config.toml");
    std::fs::write(
        &config,
        format!("chain_id = 4153\n[emitters]\ncollateral_manager = \"{CM}\"\n"),
    )
    .unwrap();
    ShadowArgs {
        snapshot,
        dir: Some(recordings),
        log: None,
        config: Some(config),
        from: 101,
        to: 102,
        out_snapshot: dir.join("out.snap"),
        out: dir.join("shadow"),
    }
}
