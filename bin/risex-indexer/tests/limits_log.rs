//! The limit keeper over a stretch of a recorded event log that holds the keeper's and the collateral token's logs: the
//! TVL the mirror computes equals the `tvl` of every `LimitsSynced`, and the plugin's intents equal a brute-force pass of
//! the threshold rule over every block. Needs such a log; ignored otherwise.
//!
//! `RISEX_LOG_DIR=<log dir> [RISEX_LIMITS_FROM=27052811] [RISEX_LIMITS_TO=27065178]
//! cargo test --release -p risex-indexer --test limits_log -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::Path;

use alloy::{
    hex,
    primitives::{B256, U256, keccak256},
    sol_types::{SolEvent, SolValue},
};
use rise_history::apply_block_with;
use rise_log::Reader;
use risex_abi::RisexEvents::LimitsSynced;
use risex_dapp::{Risex, history::LABELS};
use risex_limits::moved;
use risex_state::state::State;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// What the state says of the limits after a block: the manager's TVL and the one its global bucket stands on.
fn standing(s: &State) -> (U256, Option<U256>) {
    let policy = s.limit_policy();
    let derived = s
        .global_bucket()
        .filter(|_| policy.global_cap_bps != 0)
        .map(|b| U256::from(b.capacity) * U256::from(10_000) / U256::from(policy.global_cap_bps));
    (s.manager_tvl().unwrap(), derived)
}

/// The rule, over the series of `(block, tvl, derived)` one block at a time and with nothing of the plugin's: an intent at
/// each block whose TVL is more than `bps` basis points off the derived one, once for each derived TVL until its deadline
/// of 600 blocks has passed.
fn brute_force(series: &[(u64, U256, Option<U256>)], bps: u32) -> Vec<(u64, B256)> {
    let mut raised: Option<(U256, u64)> = None;
    let mut intents = Vec::new();
    for &(block, tvl, derived) in series {
        let Some(derived) = derived else {
            raised = None;
            continue;
        };
        let off = tvl.abs_diff(derived);
        // `|tvl - derived| * 10_000 > bps * derived`, in a wider integer than the plugin's.
        let beyond = alloy::primitives::U512::from(off) * alloy::primitives::U512::from(10_000)
            > alloy::primitives::U512::from(derived) * alloy::primitives::U512::from(bps);
        assert_eq!(beyond, moved(tvl, derived, bps));
        let in_flight = raised.is_some_and(|(held, deadline)| held == derived && block <= deadline);
        if beyond && !in_flight {
            intents.push((block, keccak256(derived.abi_encode())));
            raised = Some((derived, block + 600));
        } else if raised.is_some_and(|(held, _)| held != derived) {
            raised = None;
        }
    }
    intents
}

/// The intents of a replay of `from..=to` with the plugin as `spec` names it, each checked to be the call it should be:
/// the keeper's `sync()` and the key `keccak256(abi.encode(derived))`. As `(block, key)`.
fn replay(
    dir: &Path,
    keeper: alloy::primitives::Address,
    spec: &str,
    from: u64,
    to: u64,
) -> Vec<(u64, B256)> {
    let out = tempfile::tempdir().unwrap();
    let named = [spec.to_owned()];
    let plugins = risex_indexer::plugins::for_replay(&named, out.path()).unwrap();
    let report =
        rise_engine::replay::replay::<Risex>(dir, LABELS, from, to, plugins, out.path()).unwrap();
    assert!(report.healthy(), "{report:?}");
    let intents = std::fs::read_to_string(out.path().join("intents.jsonl")).unwrap_or_default();
    intents
        .lines()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(line["to"], keeper.to_string());
            let block = line["at"]["block"].as_u64().unwrap();
            assert_eq!(line["deadline_block"], block + 600);
            assert_eq!(
                hex::decode(line["data"].as_str().unwrap()).unwrap(),
                keccak256("sync()")[..4]
            );
            (block, line["key"].as_str().unwrap().parse().unwrap())
        })
        .collect()
}

#[test]
#[ignore = "needs RISEX_LOG_DIR, a recorded event log with the keeper's and the token's logs"]
fn the_tvl_equals_every_syncs_and_the_intents_equal_a_pass_of_the_rule_over_every_block() {
    let Some(dir) = env("RISEX_LOG_DIR") else {
        eprintln!("RISEX_LOG_DIR is not set: nothing checked");
        return;
    };
    let from = env("RISEX_LIMITS_FROM").map_or(27_052_811, |n| n.parse().unwrap());
    let to = env("RISEX_LIMITS_TO").map_or(27_065_178, |n| n.parse().unwrap());
    let dir = Path::new(&dir);
    let before = risex_dapp::history::open(dir)
        .unwrap()
        .state_at(from - 1, None)
        .unwrap();
    let keeper = before.state.contracts().collateral_limit_keeper;

    // The state, one transaction at a time: after the one that holds a `LimitsSynced`, the mirror's TVL is the event's.
    let mut risex = Risex::new(before.state.clone());
    // The start state is judged at the first block's time, as a replay's host does: the series begins there.
    let mut series = Vec::new();
    let (mut syncs, mut transfers) = (Vec::new(), 0_u64);
    for logged in Reader::open(dir).unwrap().blocks(from, to) {
        let block = logged.unwrap().to_block();
        let mut failed = None;
        apply_block_with(&mut risex, &block, None, |risex, tx| {
            use rise_plugin::Dapp;
            let errors = risex.apply(block.number, block.timestamp, tx, None).errors;
            if errors > 0 {
                failed.get_or_insert((tx.tx_index, risex.first_error().map(str::to_owned)));
            }
            transfers += tx
                .logs
                .iter()
                .filter(|log| {
                    log.topics().first()
                        == Some(&alloy::primitives::keccak256(
                            "Transfer(address,address,uint256)",
                        ))
                })
                .count() as u64;
            for log in tx.logs.iter().filter(|log| {
                log.address == keeper && log.topics().first() == Some(&LimitsSynced::SIGNATURE_HASH)
            }) {
                let tvl = LimitsSynced::decode_log_data(&log.data).unwrap().tvl;
                assert_eq!(
                    Some(tvl),
                    risex.state.manager_tvl(),
                    "block {} transaction {}",
                    block.number,
                    tx.tx_index
                );
                syncs.push((block.number, tvl));
            }
        });
        assert!(failed.is_none(), "block {}: {failed:?}", block.number);
        let (tvl, derived) = standing(&risex.state);
        series.push((block.number, tvl, derived));
    }
    assert!(!syncs.is_empty(), "the range holds no sync");

    let mut report = Vec::new();
    for (spec, bps) in [
        ("limits", 500),
        ("limits:move_bps=50", 50),
        ("limits:move_bps=10", 10),
        ("limits:move_bps=3", 3),
        ("limits:move_bps=1", 1),
    ] {
        let intents = replay(dir, keeper, spec, from, to);
        let expected = brute_force(&series, bps);
        let first_sync_after = |block: u64| syncs.iter().map(|(b, _)| *b).find(|b| *b >= block);
        let against: Vec<(u64, Option<u64>)> = intents
            .iter()
            .map(|(block, _)| (*block, first_sync_after(*block).map(|sync| sync - *block)))
            .collect();
        report.push(format!(
            "{spec}: {} intents (block, blocks to the next sync) {against:?}",
            intents.len()
        ));
        assert_eq!(intents, expected, "{spec}");
    }
    eprintln!(
        "limits: blocks {from}..={to}: {} syncs at {:?}, each tvl equal to the mirror's, {transfers} token transfers applied; {}",
        syncs.len(),
        syncs.iter().map(|(block, _)| *block).collect::<Vec<_>>(),
        report.join("; ")
    );
}
