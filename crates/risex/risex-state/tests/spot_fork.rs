//! Spot against the contracts themselves: orders sent to a fork of mainnet, with the maker fees, rebates and builder
//! fees that mainnet has not charged yet (`fixtures/spot/README.md`). After every transaction each number the
//! contracts gave is ours.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, B256, Bytes, I256, U256, address};
use risex_abi::{Event, RisexEventsEvents as Ev, decode_raw};
use risex_state::{
    book::Book,
    spot::{Spot, SpotMarket},
    state::{Contracts, State},
};
use serde_json::Value;
use std::{cmp::Ordering, collections::BTreeMap};

const USDC: Address = address!("e436820ba0c69702c1d3e601d421c0ef38262739");
const XAUT: Address = address!("ce0bedda8404d209e09da8bd8f979d7d29bbeeee");
const WETH: Address = address!("37a7e904d4ba502970f50cdf68acb2053fe5202b");
const TOKENS: [(Address, u8); 3] = [(USDC, 6), (XAUT, 6), (WETH, 18)];

/// The state the first transaction finds: mainnet's two markets without an order, as no order of the fork meets one
/// of mainnet's, and no account.
fn first(numbers: &BTreeMap<String, String>) -> State {
    let other = Address::repeat_byte(1);
    let mut state = State::new(Contracts {
        perps_manager: other,
        orders_manager: address!("e03c1d5081eb2d0e6bfd62a949c5b12efa44f2cd"),
        collateral_manager: other,
        collateral_limit_keeper: other,
        fee_manager: address!("11541dc387b9c307043ea732127df92b80bab52b"),
        funding: other,
        account_registry: address!("1238991cac4e65902c08213e79909a9c813eebc3"),
        oracle: other,
        stork: other,
        spot_manager: address!("1f92be734731e28f52c20ab0baa73db7cbf521f8"),
        token_manager: address!("07dce641354bbbc93c785f86971ad9f78f676bd5"),
    });
    let mut spot = Spot::new(TOKENS);
    for (id, base, step) in [
        (32_769, XAUT, 100_000_000_000_000),
        (32_770, WETH, 1_000_000_000_000_000),
    ] {
        let market = SpotMarket { base, quote: USDC };
        spot.set_market(id, market, Book::new(step, 10_000_000_000_000_000, 0));
    }
    for (token, _) in TOKENS {
        spot.set_fees(token, unsigned(numbers, &format!("{token:#x} fees")));
    }
    state.set_spot(Some(spot));
    state
}

fn numbers(of: &Value) -> impl Iterator<Item = (String, String)> {
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    let of = of.as_object().unwrap().iter();
    of.map(move |(k, v)| (k.clone(), text(v)))
}

fn signed(numbers: &BTreeMap<String, String>, name: &str) -> I256 {
    numbers[name].parse().unwrap()
}

fn unsigned(numbers: &BTreeMap<String, String>, name: &str) -> U256 {
    numbers[name].parse().unwrap()
}

#[test]
fn every_number_of_the_contracts_is_ours_after_every_transaction() {
    let fixture = include_str!("../../../../fixtures/spot/fills.json");
    let fixture: Value = serde_json::from_str(fixture).unwrap();
    let users: Vec<Address> = serde_json::from_value(fixture["users"].clone()).unwrap();
    let start: BTreeMap<String, String> = numbers(&fixture["first"]).collect();
    let mut state = first(&start);
    let mut theirs = start.clone();
    // Settled maker chunks by what they paid, and points with a fill not settled yet: what the fixture is for.
    let (mut paid, mut free, mut rebated, mut pending) = (0, 0, 0, 0);
    for tx in fixture["txs"].as_array().unwrap() {
        let what = &tx["what"];
        for log in tx["logs"].as_array().unwrap() {
            let emitter: Address = serde_json::from_value(log["address"].clone()).unwrap();
            let topics: Vec<B256> = serde_json::from_value(log["topics"].clone()).unwrap();
            let data: Bytes = serde_json::from_value(log["data"].clone()).unwrap();
            let event = decode_raw(&topics, &data).unwrap();
            if let Event::Risex(Ev::OnSettleMakerChunk_0(e)) = &event {
                match e.makerFee.cmp(&I256::ZERO) {
                    Ordering::Greater => paid += 1,
                    Ordering::Equal => free += 1,
                    Ordering::Less => rebated += 1,
                }
            }
            state
                .apply(&emitter, &event)
                .unwrap_or_else(|e| panic!("{what}: {e}"));
        }
        theirs.extend(numbers(&tx["after"]));
        risex_testkit::assert_rules(&state);

        let spot = state.spot().unwrap();
        let mut owed: BTreeMap<Address, I256> = BTreeMap::new();
        for account in &users {
            let user = state.user_id(account);
            let ours = user.map(|user| spot.amounts(user).unwrap());
            for (token, _) in TOKENS {
                let ours = ours.as_ref().and_then(|of| of.get(&token).copied());
                let ours = ours.unwrap_or_default();
                let at = |name| format!("{account:#x} {token:#x} {name}");
                assert_eq!(ours.stored, signed(&theirs, &at("stored")), "{what}");
                assert_eq!(ours.balance, signed(&theirs, &at("balance")), "{what}");
                assert_eq!(ours.locked, unsigned(&theirs, &at("locked")), "{what}");
                assert_eq!(ours.available, signed(&theirs, &at("available")), "{what}");
                if let (Some(user), true) = (user, theirs.contains_key(&at("stored_lock"))) {
                    let of_market = |(id, market): (u16, SpotMarket)| {
                        let (base, quote) = spot.stored_lock(id, user).unwrap();
                        match token {
                            _ if token == market.base => base,
                            _ if token == market.quote => quote,
                            _ => U256::ZERO,
                        }
                    };
                    let lock: U256 = spot.markets().map(of_market).sum();
                    assert_eq!(lock, unsigned(&theirs, &at("stored_lock")), "{what}");
                }
                pending += usize::from(ours.stored != ours.balance);
                *owed.entry(token).or_default() += ours.balance + ours.pending_fee;
            }
        }
        // What the token manager holds is what it owes: the balances and the fees collected.
        for (token, decimals) in TOKENS {
            let at = |name| format!("{token:#x} {name}");
            assert_eq!(spot.fees(token), unsigned(&theirs, &at("fees")), "{what}");
            let more = |name| unsigned(&theirs, &at(name)) - unsigned(&start, &at(name));
            let held = more("held") * U256::from(10).pow(U256::from(18 - decimals));
            let fees = more("fees") + more("builder");
            assert_eq!(I256::from_raw(held - fees), owed[&token], "{what}");
        }
    }
    assert!(
        paid > 10 && free > 0 && rebated > 10 && pending > 10,
        "too little to prove anything: {paid} paid, {free} free, {rebated} rebated, {pending} pending"
    );
    assert_ne!(
        theirs[&format!("{USDC:#x} builder")],
        start[&format!("{USDC:#x} builder")]
    );
}
