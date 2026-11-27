//! The delist keeper over a stretch of a recorded event log: over market 21's delisting, the users of its intents are the
//! users `settleDelisted` then settled, and once they are settled it raises none. Needs a log; ignored otherwise.
//!
//! `RISEX_LOG_DIR=<log dir> [RISEX_DELIST_FROM=27529171] [RISEX_DELIST_TO=27529360]
//! cargo test --release -p risex-indexer --test delist_log -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

use std::{collections::BTreeSet, path::Path};

use alloy::{
    hex,
    primitives::{Address, keccak256},
    sol_types::{SolEvent, SolValue},
};
use rise_log::Reader;
use risex_abi::RisexEvents::DelistedPositionSettled;
use risex_dapp::{Risex, history::LABELS};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The market that was delisted, the block its positions were settled in, and how many users that settled.
const MARKET: u16 = 21;
const SETTLED_AT: u64 = 27_529_353;
const SETTLED_USERS: usize = 35;

/// The users the perps manager's `DelistedPositionSettled` logs of `from..=to` name, by block and market.
fn settlements(dir: &Path, perps: Address, from: u64, to: u64) -> Vec<(u64, u16, u32)> {
    let mut found = Vec::new();
    for logged in Reader::open(dir).unwrap().blocks(from, to) {
        let block = logged.unwrap().into_block();
        for log in block.txs.iter().flat_map(|tx| &tx.logs) {
            if log.address == perps
                && log.topics().first() == Some(&DelistedPositionSettled::SIGNATURE_HASH)
            {
                let event = DelistedPositionSettled::decode_log_data(&log.data).unwrap();
                found.push((block.number, event.marketId, event.userId));
            }
        }
    }
    found
}

/// One intent line of `intents.jsonl`: the block it was raised at, the market and users its calldata names.
struct Raised {
    block: u64,
    market: u16,
    users: Vec<u32>,
}

/// The intents of a replay of `from..=to` with the plugin as `spec` names it, each checked to be the call it should be:
/// the perps manager's `settleDelisted` and the key `keccak256(abi.encode(market, users))` by alloy's encoder.
fn replay(dir: &Path, perps: Address, spec: &str, from: u64, to: u64) -> Vec<Raised> {
    let out = tempfile::tempdir().unwrap();
    let named = [spec.to_owned()];
    let plugins = risex_indexer::plugins::for_replay(&named, out.path()).unwrap();
    let report =
        rise_engine::replay::replay::<Risex>(dir, LABELS, from, to, plugins, out.path()).unwrap();
    assert!(report.healthy(), "{report:?}");
    let intents = std::fs::read_to_string(out.path().join("intents.jsonl")).unwrap_or_default();
    let selector = keccak256("settleDelisted(uint16,uint32[])");
    intents
        .lines()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(line["to"], perps.to_string());
            assert_eq!(
                line["deadline_block"],
                line["at"]["block"].as_u64().unwrap() + 600
            );
            let data = hex::decode(line["data"].as_str().unwrap()).unwrap();
            assert_eq!(data[..4], selector[..4]);
            let (market, users) = <(u16, Vec<u32>)>::abi_decode_params(&data[4..]).unwrap();
            assert_eq!(
                line["key"],
                keccak256((market, users.clone()).abi_encode_params()).to_string()
            );
            Raised {
                block: line["at"]["block"].as_u64().unwrap(),
                market,
                users,
            }
        })
        .collect()
}

#[test]
#[ignore = "needs RISEX_LOG_DIR, a recorded event log"]
fn the_users_of_the_delisted_markets_intents_are_the_users_that_were_settled_and_then_it_raises_none()
 {
    let Some(dir) = env("RISEX_LOG_DIR") else {
        eprintln!("RISEX_LOG_DIR is not set: nothing checked");
        return;
    };
    let from = env("RISEX_DELIST_FROM").map_or(27_529_171, |n| n.parse().unwrap());
    // The settlement is in block 27,529,353; the range runs past it to show that nothing follows.
    let to = env("RISEX_DELIST_TO").map_or(27_529_360, |n| n.parse().unwrap());
    let dir = Path::new(&dir);
    let before = risex_dapp::history::open(dir)
        .unwrap()
        .state_at(from - 1, None)
        .unwrap();
    let perps = before.state.contracts().perps_manager;

    let settled = settlements(dir, perps, from, to);
    let users: BTreeSet<u32> = settled.iter().map(|(_, _, user)| *user).collect();
    assert!(
        settled
            .iter()
            .all(|(block, market, _)| (*block, *market) == (SETTLED_AT, MARKET)),
        "{settled:?}"
    );
    assert_eq!((settled.len(), users.len()), (SETTLED_USERS, SETTLED_USERS));

    for (spec, batch) in [("delist", 50), ("delist:batch=10", 10)] {
        let intents = replay(dir, perps, spec, from, to);
        let before_settlement: Vec<_> = intents.iter().filter(|i| i.block < SETTLED_AT).collect();
        let named: BTreeSet<u32> = before_settlement
            .iter()
            .filter(|i| i.market == MARKET)
            .flat_map(|i| i.users.iter().copied())
            .collect();
        let sizes: Vec<_> = before_settlement
            .iter()
            .map(|i| (i.block, i.market, i.users.len()))
            .collect();
        let after: Vec<_> = intents.iter().filter(|i| i.block >= SETTLED_AT).collect();
        eprintln!(
            "{spec}: blocks {from}..={to}: {} intents before the settlement (block, market, users) {sizes:?}, the union \
             of market {MARKET}'s users is {} and equals the {} settled: {}, {} intents from block {SETTLED_AT}",
            before_settlement.len(),
            named.len(),
            users.len(),
            named == users,
            after.len()
        );
        assert_eq!(named, users, "{spec}");
        assert!(
            before_settlement.iter().all(|i| i.market == MARKET
                && i.users.len() <= batch
                && i.users.windows(2).all(|w| w[0] < w[1])),
            "{spec}: {sizes:?}"
        );
        // A user is named by one batch only, so the batches are the set cut up and not a set told twice.
        assert_eq!(
            before_settlement
                .iter()
                .map(|i| i.users.len())
                .sum::<usize>(),
            users.len(),
            "{spec}"
        );
        assert!(
            after.is_empty(),
            "{spec}: {:?}",
            after
                .iter()
                .map(|i| (i.block, i.market, i.users.len()))
                .collect::<Vec<_>>()
        );
    }
}
