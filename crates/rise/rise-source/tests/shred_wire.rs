//! The shred wire format as the node's `shreds` subscription delivers it.
#![allow(clippy::unwrap_used, missing_docs)]

use rise_source::shred::Shred;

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

/// A shred with this JSON for its `shredIdx`, and this one for its receipt `status`.
fn with(idx: &str, status: &str) -> Result<Shred, serde_json::Error> {
    serde_json::from_str(&format!(
        r#"{{"blockNumber":1,"blockTimestamp":1,"shredIdx":{idx},"transactions":[{{"transaction":{{"hash":"0x{h}"}},"receipt":{{"status":{status},"logs":[]}}}}]}}"#,
        h = "11".repeat(32)
    ))
}

#[test]
fn a_quantity_is_a_non_negative_integer_or_a_hex_string() {
    for good in ["0", "7", r#""0x0""#, r#""0x1f""#] {
        assert!(with(good, "1").is_ok(), "{good}");
    }
    for bad in [
        "-1",
        "1.5",
        "5.0",
        r#""7""#,
        r#""0x""#,
        r#""0xzz""#,
        r#""0x+1""#,
        "null",
        "true",
        "[]",
        "{}",
        "4294967296",
    ] {
        assert!(with(bad, "1").is_err(), "{bad}");
    }
}

#[test]
fn a_status_that_is_not_a_quantity_is_not_a_success() {
    assert_eq!(
        with("0", r#""0x1""#).unwrap().transactions[0]
            .receipt
            .status,
        Some(1)
    );
    assert!(with("0", "1").unwrap().transactions[0].ok());
    for odd in ["null", "true", "-1", "1.5", r#""ok""#, "[1]", r#"{"a":1}"#] {
        let shred = with("0", odd).unwrap();
        assert_eq!(shred.transactions[0].receipt.status, None, "{odd}");
        assert!(!shred.transactions[0].ok(), "{odd}");
    }
}

#[test]
fn a_quantity_reads_a_number_a_hex_string_and_rejects_text() {
    // An escaped string is not borrowed from the input, and reads the same.
    for (json, want) in [
        ("7", Some(7)),
        (r#""0x7""#, Some(7)),
        (r#""\u00300x7""#, None),
        (r#""\u0030x7""#, Some(7)),
        (r#""0X7""#, None),
        (r#""seven""#, None),
    ] {
        let status = with("0", json).unwrap().transactions[0].receipt.status;
        assert_eq!(status, want, "{json}");
        // The same text as an index: a quantity or an error.
        assert_eq!(with(json, "1").is_ok(), want.is_some(), "{json}");
    }
}
