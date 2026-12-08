//! Typed decoding of RISEx and Stork events.
//!
//! The RISEx bindings are generated from `abi/risex_events.json`, the union of every event the contracts
//! repo declares under `src/` (rebuilt by `scripts/sync-abi.sh`; `abi/SOURCE` records the contracts commit).
//! Stork is a third-party oracle whose feed updates the RISEx mark price depends on, so its one event is
//! declared by hand.
//!
//! Decoding looks only at the log's topics and data. Whether the emitter is a contract we trust is the
//! caller's check: the same topic0 from an unrelated contract decodes just as well.

use std::sync::LazyLock;

use alloy::{
    json_abi::Event as AbiEvent,
    primitives::{B256, Log},
    sol_types::{SolEvent, SolEventInterface},
};

/// The hasher of the RISEx crates' hash maps (the `rise` crates keep std's). Production seeds it at random
/// because some maps are keyed by addresses users choose; the gate counts instructions and needs the same
/// hashing on every run (`--cfg gate_fixed_hash`, set only by `scripts/gate-run.sh`). Defined here, once, so that
/// the switch cannot drift between these crates; `risex-state` re-exports the two aliases below.
#[cfg(not(gate_fixed_hash))]
type Seed = foldhash::fast::RandomState;
#[cfg(gate_fixed_hash)]
type Seed = foldhash::fast::FixedState;
/// A hash map for ids and addresses, looked up several times per transaction: `foldhash` is three to four
/// times faster on them than the default `SipHash`, and it is still seeded at random.
pub type HashMap<K, V> = std::collections::HashMap<K, V, Seed>;
/// A set on the same hasher as [`HashMap`].
pub type HashSet<T> = std::collections::HashSet<T, Seed>;

#[allow(
    missing_docs,
    missing_debug_implementations,
    unreachable_pub,
    clippy::all,
    clippy::pedantic,
    clippy::nursery
)]
mod generated {
    alloy::sol!(
        #[derive(Debug, Default, PartialEq, Eq)]
        RisexEvents,
        "abi/risex_events.json"
    );

    alloy::sol! {
        #[derive(Debug, PartialEq, Eq)]
        event ValueUpdate(bytes32 indexed id, uint64 timestampNs, int192 quantizedValue);

        // ERC-20's. A collateral token's balance of the collateral manager is what the limit keeper reads; no
        // contract of the repository declares it, so it is not in the JSON.
        #[derive(Debug, PartialEq, Eq)]
        event Transfer(address indexed from, address indexed to, uint256 value);
    }
}

pub use generated::{RisexEvents, RisexEvents::RisexEventsEvents, Transfer, ValueUpdate};

const RISEX_EVENTS_JSON: &str = include_str!("../abi/risex_events.json");

/// A decoded event.
// Not boxed: the large variant is the common one, and a box would cost an allocation per event on the hot
// path to save stack space on the rare Stork-only case.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// An event declared by the RISEx contracts. Names the contracts overload (the perps and spot
    /// `OnTakeLevel`, for example) appear as numbered variants.
    Risex(RisexEventsEvents),
    /// A Stork feed update.
    Stork(ValueUpdate),
    /// An ERC-20 transfer. Whether the emitter is a token we follow is the caller's check, as for every event.
    Transfer(Transfer),
}

/// Why a log did not decode.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The log has no topics, so it cannot be a named event.
    #[error("log has no topics")]
    NoTopics,
    /// No known event has this topic0.
    #[error("unknown topic0 {0}")]
    UnknownTopic(B256),
    /// The topic0 is known but the topics or data do not fit the event's layout.
    #[error("malformed {topic0}: {reason}")]
    Malformed {
        /// The event the log claimed to be.
        topic0: B256,
        /// The decoder's complaint.
        reason: String,
    },
}

/// Event name by topic0 for everything [`decode`] accepts but a `Transfer`, which [`event_name`] adds.
static NAMES: LazyLock<HashMap<B256, String>> = LazyLock::new(|| {
    // The file is embedded at compile time and the generated bindings above were built from the same bytes,
    // so a parse failure here is a build defect, not a runtime condition.
    let events: Vec<AbiEvent> = serde_json::from_str(RISEX_EVENTS_JSON)
        .expect("embedded risex_events.json is a list of ABI events");
    let mut names: HashMap<B256, String> =
        events.into_iter().map(|e| (e.selector(), e.name)).collect();
    names.insert(ValueUpdate::SIGNATURE_HASH, "ValueUpdate".to_owned());
    names
});

/// The ABI definition of every event [`decode`] accepts, by topic0: the names and types of its fields, for a
/// reader that shows a log's fields without a generated type. Built on first use, so decoding does not pay
/// for it.
static DEFINITIONS: LazyLock<HashMap<B256, AbiEvent>> = LazyLock::new(|| {
    let events: Vec<AbiEvent> = serde_json::from_str(RISEX_EVENTS_JSON)
        .expect("embedded risex_events.json is a list of ABI events");
    let mut definitions: HashMap<B256, AbiEvent> =
        events.into_iter().map(|e| (e.selector(), e)).collect();
    let stork = AbiEvent::parse(
        "event ValueUpdate(bytes32 indexed id, uint64 timestampNs, int192 quantizedValue)",
    )
    .expect("the Stork event declaration parses");
    definitions.insert(ValueUpdate::SIGNATURE_HASH, stork);
    let transfer =
        AbiEvent::parse("event Transfer(address indexed from, address indexed to, uint256 value)")
            .expect("the ERC-20 event declaration parses");
    definitions.insert(Transfer::SIGNATURE_HASH, transfer);
    definitions
});

/// The ABI definition of the event with this topic0 (its field names, types and which are indexed), for
/// everything [`decode`] accepts; `None` otherwise.
pub fn abi_event(topic0: &B256) -> Option<&'static AbiEvent> {
    DEFINITIONS.get(topic0)
}

/// Name of the event with this topic0, for example `"PlaceOrder"`. `None` for a topic0 that no event of the
/// contracts, of Stork or of ERC-20 `Transfer` has. A `Transfer` of another shape than an ERC-20's has its
/// name here and is still [`DecodeError::UnknownTopic`] to [`decode`].
pub fn event_name(topic0: &B256) -> Option<&'static str> {
    NAMES
        .get(topic0)
        .map(String::as_str)
        .or_else(|| (*topic0 == Transfer::SIGNATURE_HASH).then_some("Transfer"))
}

/// Decodes one log into a typed event.
pub fn decode(log: &Log) -> Result<Event, DecodeError> {
    decode_raw(log.topics(), &log.data.data)
}

/// Decodes an event from its topics and data, for callers that hold a log in another representation (a
/// shred's wire log, for example) and would otherwise copy it into a [`Log`] first.
pub fn decode_raw(topics: &[B256], data: &[u8]) -> Result<Event, DecodeError> {
    let Some(&topic0) = topics.first() else {
        return Err(DecodeError::NoTopics);
    };
    let malformed = |e: alloy::sol_types::Error| DecodeError::Malformed {
        topic0,
        reason: e.to_string(),
    };
    if topic0 == ValueUpdate::SIGNATURE_HASH {
        return ValueUpdate::decode_raw_log(topics, data)
            .map(Event::Stork)
            .map_err(malformed);
    }
    // Checked before decoding so that "unknown event" and "known event, bad payload" stay distinct whatever
    // error the generated decoder returns for an unmatched selector.
    if !NAMES.contains_key(&topic0) {
        // After the table, not before it: a transfer is a log of no event of ours, and an event of ours pays
        // nothing for it.
        // Only the shape of an ERC-20 transfer: three topics and one word. An ERC-721's has a fourth topic and no
        // data, and decoding it would fail with a message built on the heap for every one the chain emits.
        if topic0 == Transfer::SIGNATURE_HASH && topics.len() == 3 && data.len() == 32 {
            return Transfer::decode_raw_log(topics, data)
                .map(Event::Transfer)
                .map_err(malformed);
        }
        return Err(DecodeError::UnknownTopic(topic0));
    }
    RisexEventsEvents::decode_raw_log(topics, data)
        .map(Event::Risex)
        .map_err(malformed)
}
