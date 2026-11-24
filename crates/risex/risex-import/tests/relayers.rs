//! The relayers file: one address a line.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::Address;
use risex_import::state::read_relayers;

#[test]
fn a_relayers_file_is_one_address_a_line_and_blank_lines_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relayers.txt");
    std::fs::write(
        &path,
        format!(
            "{}\n\n  {}  \n",
            Address::repeat_byte(1),
            Address::repeat_byte(2)
        ),
    )
    .unwrap();
    assert_eq!(
        read_relayers(&path).unwrap(),
        [Address::repeat_byte(1), Address::repeat_byte(2)]
    );
}

#[test]
fn a_line_that_is_not_an_address_names_itself_and_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relayers.txt");
    std::fs::write(&path, "not-an-address\n").unwrap();
    let error = format!("{:#}", read_relayers(&path).unwrap_err());
    assert!(error.contains("relayer `not-an-address`"), "{error}");
    let error = format!(
        "{:#}",
        read_relayers(&dir.path().join("none.txt")).unwrap_err()
    );
    assert!(error.contains("none.txt"), "{error}");
}
