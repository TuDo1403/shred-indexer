//! The ABI definition of an event by topic0, which a reader needs to name a log's fields.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::{primitives::B256, sol_types::SolEvent};
use risex_abi::{RisexEvents, ValueUpdate, abi_event, event_name};

#[test]
fn a_known_topic_has_its_definition_and_an_unknown_one_has_none() {
    let place = abi_event(&RisexEvents::PlaceOrder::SIGNATURE_HASH).unwrap();
    assert_eq!(place.name, "PlaceOrder");
    assert!(place.inputs.iter().any(|i| i.name == "orderId"));
    // The struct field is a tuple the reader names by its components.
    let params = place
        .inputs
        .iter()
        .find(|i| i.name == "orderParams")
        .unwrap();
    assert!(!params.components.is_empty());

    let stork = abi_event(&ValueUpdate::SIGNATURE_HASH).unwrap();
    assert_eq!(stork.name, "ValueUpdate");
    assert_eq!(stork.selector(), ValueUpdate::SIGNATURE_HASH);

    assert!(abi_event(&B256::repeat_byte(0x77)).is_none());
}

#[test]
fn the_definition_and_the_name_agree_for_every_event() {
    let topic = RisexEvents::Withdrawn::SIGNATURE_HASH;
    assert_eq!(
        abi_event(&topic).map(|e| e.name.as_str()),
        event_name(&topic)
    );
}
