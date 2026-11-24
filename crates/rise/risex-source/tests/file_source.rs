//! `FileSource` and the recording envelope, against one recorded mainnet block.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::b256;
use risex_source::{BlockSource, FileSource, SourceError, parse_envelope, write_envelope};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../fixtures");

#[tokio::test]
async fn reads_fixture_block() {
    let mut src = FileSource::new(FIXTURES);
    let b = src.block(26_708_390).await.unwrap();
    assert_eq!(b.number, 26_708_390);
    assert_eq!(
        b.hash,
        b256!("fcdd9524231963843fe28b4a7aa472f1068de38a50b4424d4217431c051bbe96")
    );
    assert_eq!(b.timestamp, 0x6af3_0fa5);
    assert_eq!(b.txs.len(), 39);
    assert_eq!(b.txs.iter().map(|t| t.logs.len()).sum::<usize>(), 294);
    assert_eq!(b.txs.iter().filter(|t| t.logs.is_empty()).count(), 16);
    assert!(
        b.txs
            .iter()
            .enumerate()
            .all(|(i, t)| t.tx_index as usize == i)
    );
}

#[tokio::test]
async fn missing_file_is_not_yet_available() {
    let mut src = FileSource::new(FIXTURES);
    assert!(matches!(
        src.block(1).await,
        Err(SourceError::NotYetAvailable(1))
    ));
}

#[test]
fn empty_block_parses() {
    let json = br#"{"number":7,"hash":"0x00000000000000000000000000000000000000000000000000000000000000aa","timestamp":9,"receipts":[]}"#;
    let b = parse_envelope(7, json).unwrap();
    assert!(b.txs.is_empty() && b.timestamp == 9);
}

#[test]
fn number_mismatch_is_malformed() {
    let json = br#"{"number":8,"hash":"0x00000000000000000000000000000000000000000000000000000000000000aa","timestamp":9,"receipts":[]}"#;
    assert!(matches!(
        parse_envelope(7, json),
        Err(SourceError::Malformed { block: 7, .. })
    ));
}

#[test]
fn envelope_round_trips() {
    let raw = std::fs::read(format!("{FIXTURES}/26708390.json")).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    let a = parse_envelope(26_708_390, &raw).unwrap();
    let again = write_envelope(a.number, a.hash, a.timestamp, &v["receipts"]);
    let b = parse_envelope(26_708_390, &again).unwrap();
    assert_eq!(a, b);
}

#[test]
fn skipped_transaction_index_is_malformed() {
    let raw = std::fs::read(format!("{FIXTURES}/26708390.json")).unwrap();
    let mut v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    v["receipts"].as_array_mut().unwrap().remove(3);
    let json = serde_json::to_vec(&v).unwrap();
    assert!(matches!(
        parse_envelope(26_708_390, &json),
        Err(SourceError::Malformed {
            block: 26_708_390,
            ..
        })
    ));
}
