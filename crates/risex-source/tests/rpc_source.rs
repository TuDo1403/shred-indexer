//! The RPC source: the pure block builder against the fixture, and one opt-in network test.
#![allow(clippy::unwrap_used, missing_docs)]

use risex_source::{BlockSource, RpcSource, SourceError, block_from_rpc};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/26708390.json");

fn fixture() -> Value {
    serde_json::from_slice(&std::fs::read(FIXTURE).unwrap()).unwrap()
}

#[test]
fn null_receipts_is_not_yet_available() {
    let r = block_from_rpc(5, &Value::Null, &Value::Null);
    assert!(matches!(r, Err(SourceError::NotYetAvailable(5))));
}

#[test]
fn null_header_is_not_yet_available() {
    let v = fixture();
    let r = block_from_rpc(26_708_390, &v["receipts"], &Value::Null);
    assert!(matches!(r, Err(SourceError::NotYetAvailable(26_708_390))));
}

#[test]
fn builds_block_from_fixture_parts() {
    let v = fixture();
    let header = json!({ "hash": v["hash"], "timestamp": "0x6af30fa5", "number": "0x19789a6" });
    let b = block_from_rpc(26_708_390, &v["receipts"], &header).unwrap();
    assert_eq!((b.txs.len(), b.timestamp), (39, 0x6af3_0fa5));
}

#[test]
fn header_for_another_block_is_malformed() {
    let v = fixture();
    let header = json!({ "hash": v["hash"], "timestamp": "0x1", "number": "0x1" });
    assert!(matches!(
        block_from_rpc(26_708_390, &v["receipts"], &header),
        Err(SourceError::Malformed {
            block: 26_708_390,
            ..
        })
    ));
}

/// The two requests are separate round trips; a reorg between them would pair one block's receipts with
/// another block's header.
#[test]
fn receipts_from_another_block_hash_are_malformed() {
    let v = fixture();
    let other = "0x00000000000000000000000000000000000000000000000000000000000000aa";
    let header = json!({ "hash": other, "timestamp": "0x6af30fa5", "number": "0x19789a6" });
    assert!(matches!(
        block_from_rpc(26_708_390, &v["receipts"], &header),
        Err(SourceError::Malformed {
            block: 26_708_390,
            ..
        })
    ));
}

#[tokio::test]
#[ignore = "network: hits the archive RPC"]
async fn live_block_matches_fixture() {
    let mut src = RpcSource::new("https://archive.rpc.risechain.com".parse().unwrap());
    let b = src.block(26_708_390).await.unwrap();
    let want = risex_source::parse_envelope(26_708_390, &std::fs::read(FIXTURE).unwrap()).unwrap();
    assert_eq!(b, want);
}
