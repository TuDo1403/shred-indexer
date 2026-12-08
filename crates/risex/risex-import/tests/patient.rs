//! `Patient`, the storage `bootstrap` and `run --import` read through, and its choice of route.
#![allow(clippy::unwrap_used, missing_docs)]

mod fake_node;
mod mini_evm;

use alloy::eips::BlockId;
use std::collections::BTreeMap;

use alloy::primitives::{Address, U256};
use fake_node::{CallMode, FakeNode};
use risex_import::{
    import::{Route, Storage},
    state::Patient,
};

const CONTRACT: Address = Address::repeat_byte(0x11);

fn storage() -> BTreeMap<U256, U256> {
    (0..300u64)
        .map(|i| (U256::from(i * 2), U256::from(i + 1)))
        .collect()
}

fn slots(n: u64) -> Vec<U256> {
    (0..n).map(U256::from).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn patient_with_the_batch_route_never_sends_an_eth_call() {
    let node = FakeNode::start(storage(), CallMode::Honor);
    let mut patient = Patient::new(node.url.clone(), BlockId::number(1)).with_route(Route::Batches);
    let words = patient.words(CONTRACT, &slots(250)).unwrap();
    assert_eq!(words[2], U256::from(2));
    assert_eq!(words.len(), 250);
    assert_eq!(node.calls(), 0);
    assert_eq!(patient.requests(), 3, "250 slots in batches of 100");
}

#[tokio::test(flavor = "multi_thread")]
async fn patient_by_default_uses_the_override() {
    let node = FakeNode::start(storage(), CallMode::Honor);
    let mut patient = Patient::new(node.url.clone(), BlockId::number(1));
    // Past one wave of batches (3,200 slots): a smaller read goes by batches whatever the route.
    let words = patient.words(CONTRACT, &slots(4_000)).unwrap();
    assert_eq!(words.len(), 4_000);
    assert_eq!(words[2], U256::from(2));
    assert_eq!(node.calls(), 2, "calls of 3,200 and 800 slots");
    assert_eq!(
        node.batches(),
        3,
        "the implementation slot, which is the word known to be set, and a spot check each"
    );
}
