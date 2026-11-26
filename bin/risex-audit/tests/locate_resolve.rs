//! Locating a field's slot, and resolving and naming it again from the trace's hashes: the round trip of what
//! `locate` does forward and `resolve` and `name` do backward.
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
use risex_layout::locate::{Location, Step, locate};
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
