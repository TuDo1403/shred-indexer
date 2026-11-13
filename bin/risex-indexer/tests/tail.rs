//! Per-shred bookkeeping for the live tail: transaction indexes and audit rows.
#![allow(clippy::unwrap_used, missing_docs)]

use risex_indexer::{
    config::Emitters,
    tail::{TxCounter, audit_row},
};
use risex_source::shred::Shred;
use serde_json::json;

/// A shred of block `block` at index `idx` carrying `txs` log-less transactions.
fn shred(block: u64, idx: u32, txs: usize) -> Shred {
    let tx = json!({
        "transaction": { "hash": "0x00000000000000000000000000000000000000000000000000000000000000bb" },
        "receipt": { "status": "0x1", "logs": [] }
    });
    serde_json::from_value(json!({
        "blockNumber": block, "blockTimestamp": 1, "shredIdx": idx, "transactions": vec![tx; txs]
    }))
    .unwrap()
}

/// One log from `a1` (unknown topic), storage writes on `a1` and `a2`.
fn written_shred() -> Shred {
    serde_json::from_value(json!({
        "blockNumber": "0x10", "blockTimestamp": 1700000000, "shredIdx": 2,
        "transactions": [{
            "transaction": { "hash": "0x00000000000000000000000000000000000000000000000000000000000000bb" },
            "receipt": { "status": "0x1", "logs": [{
                "address": "0x00000000000000000000000000000000000000a1",
                "topics": ["0x1111111111111111111111111111111111111111111111111111111111111111"],
                "data": "0x"
            }] }
        }],
        "stateChanges": {
            "0x00000000000000000000000000000000000000a1": { "storage": { "0x1": "0x2" } },
            "0x00000000000000000000000000000000000000a2": { "storage": { "0x3": "0x4", "0x5": "0x6" } },
            "0x00000000000000000000000000000000000000a3": { "storage": {} }
        }
    }))
    .unwrap()
}

fn emitters() -> Emitters {
    Emitters::parse(
        r#"
        chain_id = 1
        [emitters]
        alpha = "0x00000000000000000000000000000000000000a1"
        beta  = "0x00000000000000000000000000000000000000a2"
        gamma = "0x00000000000000000000000000000000000000a3"
    "#,
    )
    .unwrap()
}

#[test]
fn tx_index_runs_across_shreds_and_resets_per_block() {
    let mut c = TxCounter::default();
    assert_eq!(c.first_index(&shred(10, 0, 2)), 0);
    assert_eq!(c.first_index(&shred(10, 1, 1)), 2);
    assert_eq!(c.first_index(&shred(11, 0, 1)), 0);
    assert!(c.is_exact());
}

#[test]
fn gap_poisons_until_next_block_starts_at_zero() {
    let mut c = TxCounter::default();
    c.first_index(&shred(10, 0, 1));
    c.poison();
    c.first_index(&shred(10, 3, 1));
    assert!(!c.is_exact());
    c.first_index(&shred(11, 0, 1));
    assert!(c.is_exact());
}

#[test]
fn joining_mid_block_is_not_exact() {
    let mut c = TxCounter::default();
    c.first_index(&shred(10, 4, 1));
    assert!(!c.is_exact());
}

#[test]
fn silent_write_is_flagged() {
    let row = audit_row(&written_shred(), &emitters(), Some(0));
    assert_eq!(
        (row.block, row.shred_idx, row.first_tx_index),
        (16, 2, Some(0))
    );
    assert_eq!(
        row.writes,
        [("alpha".to_string(), 1), ("beta".to_string(), 2)]
            .into_iter()
            .collect()
    );
    // `alpha` emitted a log (undecodable, but a log), so only `beta` changed storage silently.
    assert_eq!(row.silent, vec!["beta".to_string()]);
    assert_eq!(row.undecodable, 1);
    assert!(row.events.is_empty());
}

#[test]
fn account_touched_without_storage_writes_is_not_a_write() {
    let row = audit_row(&written_shred(), &emitters(), None);
    assert!(!row.writes.contains_key("gamma"));
    assert_eq!(row.first_tx_index, None);
}

#[test]
fn writes_on_unconfigured_contracts_are_ignored() {
    let row = audit_row(&written_shred(), &Emitters::empty(), Some(0));
    assert!(row.writes.is_empty() && row.silent.is_empty() && row.undecodable == 0);
}

#[test]
fn audit_row_serializes_as_one_json_object() {
    let row = audit_row(&written_shred(), &emitters(), Some(3));
    let v: serde_json::Value = serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
    assert_eq!(v["block"], 16);
    assert_eq!(v["first_tx_index"], 3);
    assert_eq!(v["silent"], json!(["beta"]));
}

mod health {
    use risex_indexer::tail::Totals;

    fn ran() -> Totals {
        Totals {
            shreds: 10,
            ..Totals::default()
        }
    }

    #[test]
    fn a_run_that_received_shreds_cleanly_is_healthy() {
        assert!(ran().healthy());
    }

    /// A wrong endpoint or a rejected subscription delivers nothing; that must not look like success.
    #[test]
    fn a_run_that_received_nothing_is_unhealthy() {
        assert!(!Totals::default().healthy());
    }

    #[test]
    fn subscription_errors_are_unhealthy() {
        assert!(
            !Totals {
                rpc_errors: 1,
                ..ran()
            }
            .healthy()
        );
    }

    /// Frames that do not parse as shreds mean the wire format drifted and data was dropped.
    #[test]
    fn malformed_frames_are_unhealthy() {
        assert!(
            !Totals {
                malformed: 1,
                ..ran()
            }
            .healthy()
        );
    }

    #[test]
    fn undecodable_logs_are_unhealthy() {
        assert!(
            !Totals {
                undecodable: 1,
                ..ran()
            }
            .healthy()
        );
    }
}

/// `tail` has no sealed block to correct it, so it keeps the hold that lets a later copy of a block's
/// first shred replace the first.
#[test]
fn tail_holds_a_first_shred_for_its_later_copy() {
    let config = risex_indexer::tail::stream_config("wss://example.invalid/ws".parse().unwrap());
    assert_eq!(config.dup_hold, std::time::Duration::from_millis(100));
}
