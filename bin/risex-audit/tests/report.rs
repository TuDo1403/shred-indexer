//! Aggregating attribution rows into per-field statistics.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

use alloy::primitives::{B256, U256};
use risex_audit::{collect::SlotRow, report::summarise};

fn row(
    tx: u8,
    class: &str,
    contract: &str,
    field: Option<&str>,
    path: Option<&str>,
    changed: &[&str],
) -> SlotRow {
    SlotRow {
        tx: B256::repeat_byte(tx),
        block: 1,
        class: class.to_owned(),
        contract: contract.to_owned(),
        slot: U256::from(tx),
        pre: U256::ZERO,
        post: U256::from(1),
        path: path.map(str::to_owned),
        field: field.map(str::to_owned),
        changed: changed.iter().map(|s| (*s).to_owned()).collect(),
    }
}

#[test]
fn two_transactions_writing_one_member_count_twice() {
    let rows = [
        row(
            1,
            "a",
            "perps_manager",
            Some("T.position"),
            Some("p"),
            &["size"],
        ),
        row(
            2,
            "b",
            "perps_manager",
            Some("T.position"),
            Some("p"),
            &["size"],
        ),
    ];
    let s = summarise(&rows);
    assert_eq!(s.fields.len(), 1);
    let f = &s.fields[0];
    assert_eq!(
        (
            f.contract.as_str(),
            f.field.as_str(),
            f.member.as_str(),
            f.txs
        ),
        ("perps_manager", "T.position", "size", 2)
    );
    assert_eq!(
        f.classes,
        [("a".to_owned(), 1), ("b".to_owned(), 1)]
            .into_iter()
            .collect()
    );
    assert_eq!(f.example_tx, B256::repeat_byte(1));
}

#[test]
fn one_transaction_writing_two_slots_of_a_field_counts_once() {
    let rows = [
        row(
            1,
            "a",
            "orders_manager",
            Some("B.level[·]"),
            Some("p1"),
            &["head"],
        ),
        row(
            1,
            "a",
            "orders_manager",
            Some("B.level[·]"),
            Some("p2"),
            &["head"],
        ),
    ];
    let s = summarise(&rows);
    assert_eq!((s.rows, s.fields.len(), s.fields[0].txs), (2, 1, 1));
}

#[test]
fn each_changed_member_is_its_own_stat() {
    let s = summarise(&[row(1, "a", "c", Some("F"), Some("p"), &["x", "y"])]);
    let members: Vec<&str> = s.fields.iter().map(|f| f.member.as_str()).collect();
    assert_eq!(members, ["x", "y"]);
}

#[test]
fn unresolved_rows_are_listed_not_counted_as_fields() {
    let s = summarise(&[row(1, "a", "c", None, None, &[])]);
    assert!(s.fields.is_empty());
    assert_eq!(
        s.unresolved,
        vec![("c".to_owned(), U256::from(1), B256::repeat_byte(1))]
    );
    assert_eq!((s.rows, s.resolved, s.named), (1, 0, 0));
}

#[test]
fn resolved_but_unnamed_rows_are_keyed_by_path_with_keys_masked() {
    let rows = [
        row(1, "a", "c", None, Some("ns+0[0x2][0x883]+2"), &[]),
        row(2, "a", "c", None, Some("ns+0[0x3][0x77]+2"), &[]),
    ];
    let s = summarise(&rows);
    assert_eq!(s.fields.len(), 1);
    assert_eq!(
        (
            s.fields[0].field.as_str(),
            s.fields[0].member.as_str(),
            s.fields[0].txs
        ),
        ("ns+0[·][·]+2", "?", 2)
    );
    assert_eq!((s.resolved, s.named), (2, 0));
}

#[test]
fn fields_are_sorted_by_contract_then_field_then_member() {
    let rows = [
        row(1, "a", "z", Some("F"), Some("p"), &["m"]),
        row(1, "a", "a", Some("G"), Some("p"), &["m"]),
        row(1, "a", "a", Some("F"), Some("p"), &["n", "m"]),
    ];
    let keys: Vec<(String, String, String)> = summarise(&rows)
        .fields
        .into_iter()
        .map(|f| (f.contract, f.field, f.member))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
}

#[test]
fn markdown_has_coverage_and_one_row_per_stat() {
    let rows = [
        row(1, "a", "c", Some("F"), Some("p"), &["x"]),
        row(2, "a", "c", None, None, &[]),
    ];
    let md = summarise(&rows).markdown();
    assert!(md.contains("2 rows, 1 resolved, 1 named"), "{md}");
    assert!(md.contains("| `F` | `x` | 1 |"), "{md}");
    assert!(md.contains("## Unresolved"), "{md}");
}
