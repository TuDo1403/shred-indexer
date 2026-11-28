//! The slots of the four fields a patch sets, against the slots the recorded `verify` fixtures read.
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::Path;

use alloy::primitives::{Address, U256};
use risex_config::Emitters;
use risex_layout::{fields::Slots, layout::Layout, locate::Step, roots::Roots};
use serde_json::Value;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const PERPS_MANAGER: &str = "0x53f10facfc8965750494e6965f5d6da39b41d852";
const COLLATERAL_MANAGER: &str = "0x2c03c7d7e2974c6599b6b108879109281ef3f818";

/// The storage slots the fixture's pre-state holds for `contract`.
fn pre_slots(fixture: &str, contract: &str) -> Vec<U256> {
    let path = format!("{ROOT}/../../../fixtures/verify/{fixture}/pre.json");
    let pre: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    pre[contract]["storage"]
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.parse().unwrap())
        .collect()
}

fn slots<'a>(roots: &'a Roots, layout: &'a Layout) -> Slots<'a> {
    Slots {
        roots,
        layout,
        perps_manager: PERPS_MANAGER.parse().unwrap(),
        collateral_manager: COLLATERAL_MANAGER.parse().unwrap(),
    }
}

fn inputs() -> (Roots, Layout) {
    (
        Roots::load(Path::new(&format!("{ROOT}/../../../audit/roots.toml"))).unwrap(),
        Layout::load(Path::new(&format!(
            "{ROOT}/../../../audit/layout/layout.json"
        )))
        .unwrap(),
    )
}

/// `taker_fill`: market 2, user 8686 took a level. Its position, the market's open interest and the user's
/// balance of the settlement token are slots the transaction's pre-state holds.
#[test]
fn a_takers_position_open_interest_and_balance_are_the_slots_verify_reads() {
    let (roots, layout) = inputs();
    let s = slots(&roots, &layout);
    let pm = pre_slots("taker_fill", PERPS_MANAGER);
    let position = s.position(2, 8686).unwrap();
    assert!(position.iter().all(|slot| pm.contains(slot)));
    assert_ne!(position[0], position[1]);
    assert!(pm.contains(&s.open_interest(2).unwrap().slot));

    let cm = pre_slots("taker_fill", COLLATERAL_MANAGER);
    let config = Path::new(&format!("{ROOT}/../../../config/mainnet.toml")).to_owned();
    let held = Emitters::load(&config)
        .unwrap()
        .token_decimals()
        .keys()
        .filter(|token| cm.contains(&s.balance(**token, 8686).unwrap().slot))
        .count();
    assert_eq!(
        held, 1,
        "one token's balance of user 8686 is in the pre-state"
    );
}

/// `maker_settlement`: user 0x960 is an Isolated maker whose gaps word the pre-state holds.
#[test]
fn a_makers_gaps_word_is_the_slot_verify_reads() {
    let (roots, layout) = inputs();
    let gaps = slots(&roots, &layout).gaps(1, 0x960).unwrap();
    assert!(pre_slots("maker_settlement", PERPS_MANAGER).contains(&gaps));
}

/// A layout without the namespace reaches nothing.
#[test]
fn an_empty_roots_file_reaches_no_field() {
    let (_, layout) = inputs();
    let roots = Roots::default();
    let s = slots(&roots, &layout);
    assert!(s.position(2, 8686).is_none());
    assert!(s.gaps(1, 1).is_none());
    assert!(s.balance(Address::ZERO, 1).is_none());
    assert!(s.open_interest(1).is_none());
}

/// Where the members sit in their words, which the seeder's member-level comparison relies on: a position's `quoteAmount`
/// shares the first word with `size` at another offset and `leverage` shares the second with `lastFundingPayment`; a
/// market config's `maxLeverage` is a byte after the 20-byte `quote` and `unlocked` in the same word.
#[test]
fn a_member_is_where_the_layout_puts_it_in_its_word() {
    let (roots, layout) = inputs();
    let s = slots(&roots, &layout);
    let member = |name| {
        s.account(2, 8686, &[Step::Member("position"), Step::Member(name)])
            .unwrap()
    };
    let (size, quote, leverage) = (member("size"), member("quoteAmount"), member("leverage"));
    assert_eq!(quote.slot, size.slot);
    assert_eq!((size.byte_offset, size.bytes), (0, 16));
    assert_eq!((quote.byte_offset, quote.bytes), (16, 16));
    assert_eq!(leverage.slot, member("lastFundingPayment").slot);
    assert_ne!(leverage.slot, size.slot);

    let config = |name| {
        s.market_member(2, &[Step::Member("config"), Step::Member(name)])
            .unwrap()
    };
    let (quote, max_leverage) = (config("quote"), config("maxLeverage"));
    assert_eq!(max_leverage.slot, quote.slot);
    assert_eq!((quote.byte_offset, quote.bytes), (0, 20));
    assert_eq!((max_leverage.byte_offset, max_leverage.bytes), (21, 1));
}
