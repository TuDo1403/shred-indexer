//! Order-id bit layouts and unit conversions, with one check against a recorded mainnet transaction.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::b256;
use risex_abi::{Event, RisexEventsEvents, decode};
use risex_source::{BlockSource, FileSource};
use risex_state::ids::*;

#[test]
fn wide_id_fields() {
    // owner 0x883, side Sell, resting, slot 5
    let id = WideOrderId((5u64 << 34) | (0x883u64 << 2) | (1 << 1) | 1);
    assert_eq!(
        (id.owner(), id.side(), id.is_resting()),
        (0x883, Side::Sell, true)
    );
}
#[test]
fn resting_id_fields_and_widen() {
    let r = RestingOrderId((5u64 << 33) | (0x883u64 << 1) | 1);
    assert_eq!((r.owner(), r.side(), r.slot()), (0x883, Side::Sell, 5));
    assert_eq!(r.widen().0, (r.0 << 1) | 1);
    assert_eq!((r.widen().owner(), r.widen().side()), (0x883, Side::Sell));
}
#[test]
fn ephemeral_wide_id_is_not_resting() {
    assert!(!WideOrderId(0x883 << 2).is_resting());
}
#[test]
fn owner_uses_all_32_bits() {
    assert_eq!(WideOrderId((u32::MAX as u64) << 2).owner(), u32::MAX);
    // Bits above the owner (slot or nonce) must not leak into it.
    assert_eq!(WideOrderId((0x7f << 34) | (7 << 2)).owner(), 7);
    assert_eq!(RestingOrderId((0x7f << 33) | (7 << 1)).owner(), 7);
}
#[test]
fn opposite_side() {
    assert_eq!(
        (Side::Buy.opposite(), Side::Sell.opposite()),
        (Side::Sell, Side::Buy)
    );
}

#[tokio::test]
async fn mainnet_place_order_owner() {
    let block = FileSource::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"))
        .block(26_708_390)
        .await
        .unwrap();
    let hash = b256!("675357510d13e83dd318d99cb64f53e032abca33d1b993587b582b8ebd7c6540");
    let tx = block.txs.iter().find(|t| t.tx_hash == hash).unwrap();
    let owners: Vec<u32> = tx
        .logs
        .iter()
        .filter_map(|l| match decode(l) {
            Ok(Event::Risex(RisexEventsEvents::PlaceOrder(e))) => {
                Some(WideOrderId(e.orderId.to::<u64>()).owner())
            }
            _ => None,
        })
        .collect();
    assert_eq!(owners, [0x883]);
}
