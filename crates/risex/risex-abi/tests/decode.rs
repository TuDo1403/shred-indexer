//! Decoding against one recorded mainnet block.
#![allow(clippy::unwrap_used, missing_docs)]

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, Bytes, I256, Log, b256};
use rise_source::{Block, parse_envelope};
use risex_abi::{DecodeError, Event, RisexEventsEvents, decode, event_name};

fn fixture() -> Block {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/26708390.json"
    );
    parse_envelope(26_708_390, &std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn every_fixture_log_decodes_with_expected_counts() {
    let b = fixture();
    let mut counts = BTreeMap::<&str, u32>::new();
    for log in b.txs.iter().flat_map(|t| &t.logs) {
        decode(log).unwrap();
        *counts
            .entry(event_name(&log.topics()[0]).unwrap())
            .or_default() += 1;
    }
    let want = [
        ("ValueUpdate", 139),
        ("OracleData", 108),
        ("PerpsImpactPricesUpdated", 15),
        ("PlaceOrder", 10),
        ("OrderWithClientId", 8),
        ("CancelOrder", 7),
        ("OnTakeLevel", 1),
        ("CollectedFees", 1),
        ("OnSettleMakerChunk", 1),
        ("SettlementProgressed", 1),
        ("FallbackPriceUpdated", 1),
        ("SetPrice", 1),
        ("SnapshotPremiumIndex", 1),
    ];
    assert_eq!(counts, want.into_iter().collect());
}

#[test]
fn stork_value_update_is_its_own_variant() {
    let b = fixture();
    let topic = b256!("e24720f45cb74f2d55f1deebb6098f50f10b511dab8a7d47c4819a08dcd0b895");
    let log = b
        .txs
        .iter()
        .flat_map(|t| &t.logs)
        .find(|l| l.topics()[0] == topic)
        .unwrap();
    assert!(matches!(decode(log), Ok(Event::Stork(_))));
}

#[test]
fn no_topics() {
    let log = Log::new_unchecked(Address::ZERO, vec![], Bytes::new());
    assert!(matches!(decode(&log), Err(DecodeError::NoTopics)));
}

#[test]
fn unknown_topic() {
    let t = B256::repeat_byte(0x11);
    let log = Log::new_unchecked(Address::ZERO, vec![t], Bytes::new());
    assert!(matches!(decode(&log), Err(DecodeError::UnknownTopic(x)) if x == t));
}

#[test]
fn truncated_data_is_malformed_not_a_panic() {
    let b = fixture();
    let good = b
        .txs
        .iter()
        .flat_map(|t| &t.logs)
        .find(|l| event_name(&l.topics()[0]) == Some("PlaceOrder"))
        .unwrap();
    let cut = Log::new_unchecked(
        good.address,
        good.topics().to_vec(),
        good.data.data.slice(..31),
    );
    assert!(matches!(decode(&cut), Err(DecodeError::Malformed { .. })));
}

#[test]
fn missing_indexed_topic_is_malformed_not_a_panic() {
    let b = fixture();
    let good = b
        .txs
        .iter()
        .flat_map(|t| &t.logs)
        .find(|l| event_name(&l.topics()[0]) == Some("PlaceOrder"))
        .unwrap();
    let cut = Log::new_unchecked(
        good.address,
        good.topics()[..1].to_vec(),
        good.data.data.clone(),
    );
    assert!(matches!(decode(&cut), Err(DecodeError::Malformed { .. })));
}

/// One of the 35 settlements of market 21 at block 27,529,353 (log 852, tx `0x059307f5…0825`).
#[test]
fn decodes_delisted_position_settled() {
    let log = Log::new_unchecked(
        "0x53f10facfc8965750494e6965f5d6da39b41d852".parse().unwrap(),
        vec![
            b256!("70f3f85521b2029b26f6ed46726be29ba82e92dc1bff0470e9b863c0f945fe64"),
            b256!("0000000000000000000000000000000000000000000000000000000000000015"),
            b256!("0000000000000000000000000000000000000000000000000000000000000265"),
        ],
        Bytes::from(
            alloy::hex::decode("0000000000000000000000000000000000000000000000000059e23748d14000ffffffffffffffffffffffffffffffffffffffffffffffffd6c6f5945ee226e3").unwrap(),
        ),
    );
    let Ok(Event::Risex(RisexEventsEvents::DelistedPositionSettled(e))) = decode(&log) else {
        panic!("{:?}", decode(&log));
    };
    assert_eq!((e.marketId, e.userId), (21, 613));
    assert_eq!(e.size, I256::try_from(25_300_000_000_000_000_i64).unwrap());
    assert_eq!(
        e.realizedPnl,
        I256::try_from(-2_970_416_886_608_419_101_i64).unwrap()
    );
    assert_eq!(
        event_name(&log.topics()[0]),
        Some("DelistedPositionSettled")
    );
}

/// The oracle's ERC-1967 `Upgraded` at block 27,364,401 (log 510).
#[test]
fn decodes_upgraded() {
    let log = Log::new_unchecked(
        "0x8fc4d0cf74cdf595254cb763d4c05d38df0e9503"
            .parse()
            .unwrap(),
        vec![
            b256!("bc7cd75a20ee27fd9adebab32041f755214dbc6bffa90cc0225b39da2e5c2d3b"),
            b256!("000000000000000000000000299f9eaf750cffeac8b19b177fd68b4c90398d1e"),
        ],
        Bytes::new(),
    );
    let Ok(Event::Risex(RisexEventsEvents::Upgraded(e))) = decode(&log) else {
        panic!("{:?}", decode(&log));
    };
    assert_eq!(
        e.implementation,
        "0x299f9eaf750cffeac8b19b177fd68b4c90398d1e"
            .parse::<Address>()
            .unwrap()
    );
}
