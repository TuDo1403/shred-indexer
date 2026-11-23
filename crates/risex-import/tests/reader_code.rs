//! The slot reader's bytes, run by a small EVM written for the test, and the codec around them.
#![allow(clippy::unwrap_used, missing_docs)]

mod mini_evm;

use std::collections::BTreeMap;

use alloy::primitives::U256;
use risex_import::reader::{READER_CODE, decode_words, encode_slots};

fn read(slots: &[U256], storage: &BTreeMap<U256, U256>) -> Vec<U256> {
    let reply = mini_evm::run(&READER_CODE, &encode_slots(slots), storage);
    decode_words(&reply, slots.len()).unwrap()
}

#[test]
fn empty_calldata_returns_nothing() {
    assert!(mini_evm::run(&READER_CODE, &[], &BTreeMap::new()).is_empty());
}

#[test]
fn one_slot_returns_its_word() {
    let storage = BTreeMap::from([(U256::from(7), U256::from(0x63ac))]);
    assert_eq!(read(&[U256::from(7)], &storage), [U256::from(0x63ac)]);
}

#[test]
fn three_slots_return_their_words_in_order_and_zero_for_a_missing_one() {
    let storage = BTreeMap::from([(U256::from(1), U256::from(0x63ac)), (U256::MAX, U256::MAX)]);
    let slots = [U256::from(1), U256::from(2), U256::MAX];
    assert_eq!(
        read(&slots, &storage),
        [U256::from(0x63ac), U256::ZERO, U256::MAX]
    );
}

#[test]
fn encode_then_run_then_decode_is_the_identity_on_5000_slots() {
    let slots: Vec<U256> = (0..5000u64)
        .map(|i| U256::from(i).wrapping_mul(U256::from(0x9e37_79b9_7f4a_7c15u64)) << 130)
        .collect();
    let storage: BTreeMap<U256, U256> = slots
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 7 == 0)
        .map(|(i, slot)| (*slot, U256::from(i + 1)))
        .collect();
    let words = read(&slots, &storage);
    let expected: Vec<U256> = slots
        .iter()
        .map(|slot| storage.get(slot).copied().unwrap_or_default())
        .collect();
    assert_eq!(words, expected);
    assert!(words.iter().any(|w| !w.is_zero()) && words.iter().any(U256::is_zero));
}

#[test]
fn decode_words_refuses_a_wrong_length() {
    for len in [0usize, 31, 33, 64] {
        let error = decode_words(&vec![0u8; len], 1).unwrap_err().to_string();
        assert!(
            error.contains("expected 32 bytes (1 words), got"),
            "{len}: {error}"
        );
    }
    assert!(decode_words(&[], 0).unwrap().is_empty());
}
