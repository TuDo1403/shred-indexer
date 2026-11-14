//! Key layouts: numbers are big-endian, so byte order is numeric order.

use alloy::primitives::{Address, B256};
use risex_index::{Pos, keys};

#[test]
fn acct_keys_sort_by_user_then_position() {
    let p = |block, tx| Pos { block, tx };
    let mut keys_in_order = vec![
        keys::acct(1, p(5, 0)),
        keys::acct(1, p(5, 1)),
        keys::acct(1, p(256, 0)),
        keys::acct(2, p(0, 0)),
        keys::acct(256, p(0, 0)),
    ];
    let sorted = {
        let mut k = keys_in_order.clone();
        k.sort();
        k
    };
    assert_eq!(
        keys_in_order, sorted,
        "byte order must equal (user, block, tx) order"
    );
    keys_in_order.reverse();
    assert_eq!(keys::acct_pos(&keys_in_order[0]), p(0, 0));
    assert_eq!(keys::acct_pos(&keys_in_order[3]), p(5, 1));
}

#[test]
fn keys_round_trip_their_parts() {
    let pos = Pos {
        block: 27_065_179,
        tx: 351,
    };
    assert_eq!(keys::acct_pos(&keys::acct(7, pos)), pos);

    let hash = B256::repeat_byte(0xab);
    let k = keys::txh(&hash, pos);
    assert_eq!(&k[..8], &hash[..8]);
    assert_eq!(keys::txh_pos(&k), pos);

    let topic = B256::repeat_byte(0x11);
    let k = keys::kind(&topic, 9);
    assert_eq!(&k[..4], &topic[..4]);
    assert_eq!(keys::kind_block(&k), 9);

    let a = Address::repeat_byte(3);
    let k = keys::pend(&a, pos);
    assert_eq!(&k[..20], a.as_slice());
    assert_eq!(keys::pend_pos(&k), pos);
}
