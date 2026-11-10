//! Decoding against one recorded mainnet block.
#![allow(clippy::unwrap_used, missing_docs)]

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, Bytes, Log, b256};
use risex_abi::{DecodeError, Event, decode, event_name};
use risex_source::{Block, BlockSource, FileSource};

async fn fixture() -> Block {
    FileSource::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"))
        .block(26_708_390)
        .await
        .unwrap()
}

#[tokio::test]
async fn every_fixture_log_decodes_with_expected_counts() {
    let b = fixture().await;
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

#[tokio::test]
async fn stork_value_update_is_its_own_variant() {
    let b = fixture().await;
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

#[tokio::test]
async fn truncated_data_is_malformed_not_a_panic() {
    let b = fixture().await;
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

#[tokio::test]
async fn missing_indexed_topic_is_malformed_not_a_panic() {
    let b = fixture().await;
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
