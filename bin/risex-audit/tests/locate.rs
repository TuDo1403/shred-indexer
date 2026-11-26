//! Locating a named field's storage slot: the forward direction of what `resolve` and `name` do backward.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use std::path::Path as FsPath;

use alloy::primitives::{Address, B256, U256, address, keccak256};
use common::{LAYOUT_JSON, ROOTS_TOML, fixture_preimages, fixture_slots};
use risex_audit::{
    resolve::resolve,
    trace::{Preimages, Step as TraceStep},
};
use risex_layout::layout::{Layout, name};
use risex_layout::locate::{Location, Step, extract, locate};
use risex_layout::roots::Roots;

const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
const FEE: &str = "risex.storage.shared.fee.Fee";
const PERPS_MANAGER: Address = address!("53f10facfc8965750494e6965f5d6da39b41d852");

fn roots() -> Roots {
    Roots::load(FsPath::new(ROOTS_TOML)).unwrap()
}
fn layout() -> Layout {
    Layout::load(FsPath::new(LAYOUT_JSON)).unwrap()
}
fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}
fn find(namespace: &str, path: &[Step<'_>]) -> Option<Location> {
    locate(&roots(), &layout(), namespace, path)
}
/// Market 2, user 0x883, then `tail`.
fn account<'a>(tail: &[Step<'a>]) -> Vec<Step<'a>> {
    [
        &[Step::Member("tradingAccountByMarketId"), key(2), key(0x883)],
        tail,
    ]
    .concat()
}

#[test]
fn locates_the_fixture_order_risk_slot() {
    let pre = fixture_preimages();
    let want = fixture_slots()
        .into_iter()
        .map(|(_, slot)| slot)
        .find(|slot| {
            resolve(*slot, &pre, &roots()).unwrap().to_string()
                == format!("{TRADING_ACCOUNT}+0[0x2][0x883]+2")
        })
        .unwrap();
    let at = find(
        TRADING_ACCOUNT,
        &account(&[Step::Member("orderRisk"), Step::Member("notional")]),
    )
    .unwrap();
    assert_eq!(
        at,
        Location {
            slot: want,
            byte_offset: 0,
            bytes: 20
        }
    );
}

#[test]
fn position_members_have_the_packed_offsets() {
    let member = |name| {
        find(
            TRADING_ACCOUNT,
            &account(&[Step::Member("position"), Step::Member(name)]),
        )
        .unwrap()
    };
    let first = member("size").slot;
    let at = |slot, byte_offset, bytes| Location {
        slot,
        byte_offset,
        bytes,
    };
    assert_eq!(member("size"), at(first, 0, 16));
    assert_eq!(member("quoteAmount"), at(first, 16, 16));
    let second = first + U256::from(1);
    assert_eq!(member("lastFundingPayment"), at(second, 0, 16));
    assert_eq!(member("leverage"), at(second, 16, 1));
    assert_eq!(member("marginMode"), at(second, 17, 1));
    assert_eq!(member("isolatedUsdcBalance"), at(second, 18, 14));
}

#[test]
fn scoped_namespace_starts_at_the_protocol_hash() {
    let path = [
        Step::Scope(PERPS_MANAGER),
        Step::Member("feeTiers"),
        key(0x883),
        Step::Member("maker"),
        Step::Member("feeBps"),
    ];
    let at = find(FEE, &path).unwrap();
    assert_eq!((at.byte_offset, at.bytes), (0, 2));

    // Round trip: the two hashes on the way, as a trace would show them, resolve and name the located slot.
    let root = find(FEE, &[Step::Member("feeVault")]).unwrap().slot;
    let hash = |key: U256, base: U256| {
        U256::from_be_bytes(
            keccak256([key.to_be_bytes::<32>(), base.to_be_bytes::<32>()].concat()).0,
        )
    };
    let selector = U256::from_be_slice(PERPS_MANAGER.as_slice());
    let scoped = hash(selector, root);
    let mut steps = Vec::new();
    for (key, base) in [
        (selector, root),
        (U256::from(0x883), scoped + U256::from(2)),
    ] {
        let step = |op: &str, stack: &[U256]| TraceStep {
            op: op.to_owned(),
            depth: 1,
            stack: stack.to_vec(),
        };
        steps.extend([
            step("MSTORE", &[key, U256::ZERO]),
            step("MSTORE", &[base, U256::from(32)]),
            step("KECCAK256", &[U256::from(64), U256::ZERO]),
            step("PUSH1", &[hash(key, base)]),
        ]);
    }
    let pre = Preimages::from_steps(&steps).0;
    let named = name(&resolve(at.slot, &pre, &roots()).unwrap(), &layout()).unwrap();
    assert!(
        named
            .label
            .starts_with("risex.storage.shared.fee.Fee{·}.feeTiers[·]"),
        "{}",
        named.label
    );
}

#[test]
fn extract_cuts_a_packed_member() {
    let word = (U256::from(0xbeefu64) << 128) | U256::from(0xaaaau64);
    let at = |byte_offset, bytes| Location {
        slot: U256::ZERO,
        byte_offset,
        bytes,
    };
    assert_eq!(extract(word, &at(16, 16)), U256::from(0xbeefu64));
    assert_eq!(extract(word, &at(0, 16)), U256::from(0xaaaau64));
    assert_eq!(extract(word, &at(16, 1)), U256::from(0xefu64));
    assert_eq!(extract(U256::MAX, &at(0, 32)), U256::MAX);
}

#[test]
fn unknown_member_is_none() {
    assert_eq!(find(TRADING_ACCOUNT, &[Step::Member("nope")]), None);
    assert_eq!(find("no.such.namespace", &[Step::Member("x")]), None);
}

#[test]
fn key_on_a_non_mapping_is_none() {
    assert_eq!(
        find(
            TRADING_ACCOUNT,
            &account(&[Step::Member("position"), key(1)])
        ),
        None
    );
}

#[test]
fn a_path_ending_on_a_container_is_none() {
    // A struct and a mapping are not value members.
    assert_eq!(
        find(TRADING_ACCOUNT, &account(&[Step::Member("position")])),
        None
    );
    assert_eq!(
        find(TRADING_ACCOUNT, &[Step::Member("tradingAccountByMarketId")]),
        None
    );
}

#[test]
fn a_key_wider_than_the_mapping_key_type_is_none() {
    // The outer mapping is keyed by uint16.
    assert_eq!(
        find(
            TRADING_ACCOUNT,
            &[Step::Member("tradingAccountByMarketId"), key(0x1_0000)]
        ),
        None
    );
}

#[test]
fn scope_is_only_valid_first() {
    assert_eq!(
        find(FEE, &[Step::Member("feeTiers"), Step::Scope(PERPS_MANAGER)]),
        None
    );
}

#[test]
fn packed_array_elements_share_slots() {
    // `orderIds` of a tick level is `uint40[]`: six elements to a slot, from the low-order end.
    let level = |tail: &[Step<'static>]| {
        let head = [
            Step::Scope(PERPS_MANAGER),
            Step::Member("bookByMarketId"),
            key(1),
            Step::Member("queue"),
            Step::Member("tickLevel"),
            key(100),
            Step::Member("orderIds"),
        ];
        find(
            "risex.storage.orderbook.MarketBook",
            &[&head[..], tail].concat(),
        )
    };
    let length = level(&[Step::Length]).unwrap();
    assert_eq!((length.byte_offset, length.bytes), (0, 32));

    let data = U256::from_be_bytes(keccak256(length.slot.to_be_bytes::<32>()).0);
    for index in 0..6u64 {
        let at = Location {
            slot: data,
            byte_offset: (index * 5) as u8,
            bytes: 5,
        };
        assert_eq!(level(&[Step::Element(index)]), Some(at));
    }
    let next = Location {
        slot: data + U256::from(1),
        byte_offset: 0,
        bytes: 5,
    };
    assert_eq!(level(&[Step::Element(6)]), Some(next));

    // Neither step fits anything but a dynamic array, and nothing follows a length.
    assert_eq!(level(&[Step::Length, Step::Element(0)]), None);
    assert_eq!(level(&[Step::Element(0), Step::Element(0)]), None);
    assert_eq!(
        find(
            TRADING_ACCOUNT,
            &account(&[Step::Member("position"), Step::Length])
        ),
        None
    );
}

#[test]
fn fixed_array_element_is_offset_by_its_size() {
    const PERPS: &str = "risex.storage.oracles.Perps";
    const FEED: &str = "risex.storage.oracles.Feed";
    let slot = |namespace, path: &[Step<'_>]| find(namespace, path).unwrap().slot;
    let market = |index, part, member| {
        [
            Step::Member("markets"),
            Step::Index(index),
            Step::Member(part),
            Step::Member(member),
        ]
    };
    // `markets` is a fixed array of two-slot structs at the root: market 1 is at root + 2 and root + 3.
    let root = roots().root(PERPS).unwrap();
    let bid = find(PERPS, &market(1, "price", "impactBidPrice")).unwrap();
    assert_eq!(
        (bid.slot, bid.byte_offset, bid.bytes),
        (root + U256::from(2), 0, 11)
    );
    assert_eq!(
        slot(PERPS, &market(1, "ema", "premiumEma")),
        root + U256::from(3)
    );
    assert_eq!(
        slot(PERPS, &market(7, "price", "impactAskPrice")),
        root + U256::from(14)
    );
    // `feeds` starts two slots into its namespace: feed slot 1 is at F + 4 (price id) and F + 5 (policy).
    let feed = |member| [Step::Member("feeds"), Step::Index(1), Step::Member(member)];
    let f = roots().root(FEED).unwrap();
    assert_eq!(slot(FEED, &feed("priceId")), f + U256::from(4));
    assert_eq!(slot(FEED, &feed("halted")), f + U256::from(5));
    // Not an array, and a dynamic array, do not take an index.
    assert_eq!(
        find(PERPS, &[Step::Member("maxMarketId"), Step::Index(0)]),
        None
    );
    // Past the end of the array.
    assert_eq!(
        find(PERPS, &market(65_536, "price", "impactBidPrice")),
        None
    );
}
