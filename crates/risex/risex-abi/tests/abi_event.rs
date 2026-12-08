//! The ABI definition of an event by topic0, which a reader needs to name a log's fields.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::{json_abi::Event as AbiEvent, primitives::B256, sol_types::SolEvent};
use risex_abi::{RisexEvents, Transfer, ValueUpdate, abi_event, event_name};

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
    let events: Vec<AbiEvent> =
        serde_json::from_str(include_str!("../abi/risex_events.json")).unwrap();
    assert!(!events.is_empty());
    let hand_written = [ValueUpdate::SIGNATURE_HASH, Transfer::SIGNATURE_HASH];
    for topic in events.iter().map(AbiEvent::selector).chain(hand_written) {
        assert_eq!(
            abi_event(&topic).map(|e| e.name.as_str()),
            event_name(&topic),
            "{topic}"
        );
        // The definition describes the topic it is filed under, so the hand-written ones match their bindings.
        assert_eq!(abi_event(&topic).unwrap().selector(), topic);
    }
    for event in &events {
        assert_eq!(event_name(&event.selector()), Some(event.name.as_str()));
    }
}
