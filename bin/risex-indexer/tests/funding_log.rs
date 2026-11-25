//! The funding keeper over a stretch of a recorded event log: every `SettleFundingRate` is preceded by the
//! plugin's intent for that market and interval, and no intent names an interval already settled. Needs a log;
//! ignored otherwise.
//!
//! `RISEX_LOG_DIR=<log dir> [RISEX_FUNDING_FROM=27052811] [RISEX_FUNDING_TO=27065178]
//! cargo test --release -p risex-indexer --test funding_log -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

use std::{collections::HashMap, path::Path};

use alloy::{primitives::B256, sol_types::SolEvent};
use rise_log::Reader;
use risex_abi::RisexEvents::SettleFundingRate;
use risex_dapp::{Risex, history::LABELS};
use risex_funding::interval_key;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// What a settlement of the range says: its block, its market and the end of the interval it settled.
struct Settled {
    block: u64,
    market: u16,
    end: u64,
}

/// The settlements of `from..=to` the funding contract emitted.
fn settlements(
    dir: &Path,
    funding: alloy::primitives::Address,
    from: u64,
    to: u64,
) -> Vec<Settled> {
    let mut found = Vec::new();
    for logged in Reader::open(dir).unwrap().blocks(from, to) {
        let block = logged.unwrap().to_block();
        for log in block.txs.iter().flat_map(|tx| &tx.logs) {
            if log.address != funding
                || log.topics().first() != Some(&SettleFundingRate::SIGNATURE_HASH)
            {
                continue;
            }
            let event = SettleFundingRate::decode_log_data(&log.data).unwrap();
            found.push(Settled {
                block: block.number,
                market: event.marketId,
                end: u64::try_from(event.endTimestamp).unwrap(),
            });
        }
    }
    found
}

#[test]
#[ignore = "needs RISEX_LOG_DIR, a recorded event log"]
fn every_settlement_has_an_earlier_intent_and_no_intent_names_a_settled_interval() {
    let Some(dir) = env("RISEX_LOG_DIR") else {
        eprintln!("RISEX_LOG_DIR is not set: nothing checked");
        return;
    };
    let from = env("RISEX_FUNDING_FROM").map_or(27_052_811, |n| n.parse().unwrap());
    let to = env("RISEX_FUNDING_TO").map_or(27_065_178, |n| n.parse().unwrap());
    let dir = Path::new(&dir);
    let out = tempfile::tempdir().unwrap();
    let named = ["funding".to_owned()];
    let plugins = risex_indexer::plugins::for_replay(&named, out.path()).unwrap();
    let report =
        rise_engine::replay::replay::<Risex>(dir, LABELS, from, to, plugins, out.path()).unwrap();
    assert!(report.healthy(), "{report:?}");

    let funding = risex_dapp::history::open(dir)
        .unwrap()
        .state_at(from - 1, None)
        .unwrap()
        .state
        .contracts()
        .funding;
    let settled = settlements(dir, funding, from, to);

    // Each intent by its key, with the block it was raised at (the first, were a key ever raised twice).
    let intents = std::fs::read_to_string(out.path().join("intents.jsonl")).unwrap_or_default();
    let mut raised: HashMap<B256, u64> = HashMap::new();
    let mut count = 0;
    for line in intents.lines() {
        let line: serde_json::Value = serde_json::from_str(line).unwrap();
        let key: B256 = line["key"].as_str().unwrap().parse().unwrap();
        raised
            .entry(key)
            .or_insert_with(|| line["at"]["block"].as_u64().unwrap());
        count += 1;
    }

    // Every settlement has an intent for its market and interval, raised in an earlier block.
    let mut unannounced = Vec::new();
    let mut earliest_lead = u64::MAX;
    for s in &settled {
        match raised.get(&interval_key(s.market, s.end)) {
            Some(&block) if block < s.block => earliest_lead = earliest_lead.min(s.block - block),
            Some(&block) => unannounced.push(format!(
                "market {} interval ending {} settled at {}, intent raised at {block}",
                s.market, s.end, s.block
            )),
            None => unannounced.push(format!(
                "market {} interval ending {} settled at {}, no intent",
                s.market, s.end, s.block
            )),
        }
    }
    // No intent was raised for an interval a settlement had already closed at or before the intent's block.
    let settled_at: HashMap<B256, u64> = settled
        .iter()
        .map(|s| (interval_key(s.market, s.end), s.block))
        .collect();
    let stale: Vec<_> = raised
        .iter()
        .filter(|(key, block)| settled_at.get(*key).is_some_and(|at| at <= block))
        .collect();

    eprintln!(
        "blocks {from}..={to}: {} settlements, {count} intents, earliest lead {} blocks, {} settlements without an \
         earlier intent, {} intents for a settled interval",
        settled.len(),
        if earliest_lead == u64::MAX {
            0
        } else {
            earliest_lead
        },
        unannounced.len(),
        stale.len()
    );
    assert!(!settled.is_empty(), "the range holds no settlement");
    assert!(unannounced.is_empty(), "{unannounced:#?}");
    assert!(stale.is_empty(), "{stale:?}");
}
