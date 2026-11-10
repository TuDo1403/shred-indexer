//! The shred wire format as the node's `shreds` subscription delivers it.
#![allow(clippy::unwrap_used, missing_docs)]

use risex_source::shred::Shred;

const SHRED: &str = r#"{
  "blockNumber": "0x10", "blockTimestamp": 1700000000, "shredIdx": 2,
  "transactions": [{ "transaction": { "hash": "0x00000000000000000000000000000000000000000000000000000000000000bb" },
                     "receipt": { "status": "0x1", "logs": [{ "address": "0x00000000000000000000000000000000000000a1",
                       "topics": ["0x1111111111111111111111111111111111111111111111111111111111111111"], "data": "0x" }] } }],
  "stateChanges": { "0x00000000000000000000000000000000000000a1": { "storage": { "0x1": "0x2" } },
                    "0x00000000000000000000000000000000000000a2": { "storage": { "0x3": "0x4" } } }
}"#;

#[test]
fn parses_hex_and_decimal_quantities() {
    let s: Shred = serde_json::from_str(SHRED).unwrap();
    assert_eq!(
        (s.block_number, s.block_timestamp, s.shred_idx),
        (16, 1_700_000_000, 2)
    );
    assert_eq!(s.transactions.len(), 1);
    assert!(s.transactions[0].ok());
    assert_eq!(s.state_changes.len(), 2);
}

#[test]
fn missing_lists_default_to_empty() {
    let s: Shred =
        serde_json::from_str(r#"{"blockNumber":1,"blockTimestamp":1,"shredIdx":0}"#).unwrap();
    assert!(s.transactions.is_empty() && s.state_changes.is_empty());
}

#[test]
fn failed_receipt_is_not_ok() {
    let s: Shred =
        serde_json::from_str(&SHRED.replace(r#""status": "0x1""#, r#""status": "0x0""#)).unwrap();
    assert!(!s.transactions[0].ok());
}
