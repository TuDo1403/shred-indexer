//! Decoding against one recorded mainnet block.
#![allow(clippy::unwrap_used, missing_docs)]

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, Bytes, I256, Log, U256, address, b256, bytes};
use rise_source::{Block, parse_envelope};
use risex_abi::{DecodeError, Event, RisexEventsEvents, Transfer, decode, event_name};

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

/// A transfer of the bridged USDC into the collateral manager, mainnet block 27,979,047 (transaction
/// `0x4f2ab7c89e7271d8cc43f318e849eaf3bbe5c8b0babe39c35162dc3b34bd189c`, log 241).
fn transfer_log() -> Log {
    Log::new_unchecked(
        address!("e436820ba0c69702c1d3e601d421c0ef38262739"),
        vec![
            b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"),
            b256!("000000000000000000000000228e195eb98faa456b17c2d285495a3bee22765e"),
            b256!("0000000000000000000000002c03c7d7e2974c6599b6b108879109281ef3f818"),
        ],
        bytes!("00000000000000000000000000000000000000000000000000000000376eac80"),
    )
}

#[test]
fn an_erc20_transfer_is_its_own_variant_and_has_a_name() {
    let log = transfer_log();
    let Ok(Event::Transfer(Transfer { from, to, value })) = decode(&log) else {
        panic!("{:?}", decode(&log));
    };
    assert_eq!(from, address!("228e195eb98faa456b17c2d285495a3bee22765e"));
    assert_eq!(to, address!("2c03c7d7e2974c6599b6b108879109281ef3f818"));
    assert_eq!(value, U256::from(930_000_000u64));
    assert_eq!(event_name(&log.topics()[0]), Some("Transfer"));
    assert!(risex_abi::abi_event(&log.topics()[0]).is_some());
}

/// An ERC-721 transfer has the same topic0, a fourth topic and no data: it is not an ERC-20 transfer, it is no panic, and
/// it costs no allocation, as any log of no event of ours: it is an unknown topic, not a malformed event.
#[test]
fn an_erc721_transfer_or_a_short_one_is_an_unknown_topic() {
    let topic0 = transfer_log().topics()[0];
    let mut four = transfer_log().data.topics().to_vec();
    four.push(B256::repeat_byte(1));
    let erc721 = Log::new_unchecked(Address::ZERO, four, Bytes::new());
    assert!(matches!(decode(&erc721), Err(DecodeError::UnknownTopic(t)) if t == topic0));
    // Three topics and the wrong amount of data.
    let short = Log::new_unchecked(
        Address::ZERO,
        transfer_log().data.topics().to_vec(),
        Bytes::new(),
    );
    assert!(matches!(decode(&short), Err(DecodeError::UnknownTopic(t)) if t == topic0));
    let long = Log::new_unchecked(
        Address::ZERO,
        transfer_log().data.topics().to_vec(),
        Bytes::from(vec![0; 64]),
    );
    assert!(matches!(decode(&long), Err(DecodeError::UnknownTopic(t)) if t == topic0));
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
