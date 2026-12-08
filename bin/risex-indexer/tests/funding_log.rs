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
    /// The block's timestamp.
    ts: u64,
    market: u16,
    end: u64,
}

/// The settlements of `from..=to` the funding contract emitted, and the timestamp of each block of the range.
fn settlements(
    dir: &Path,
    funding: alloy::primitives::Address,
    from: u64,
    to: u64,
) -> (Vec<Settled>, Vec<u64>) {
    let mut found = Vec::new();
    let mut times = Vec::new();
    for logged in Reader::open(dir).unwrap().blocks(from, to) {
        let block = logged.unwrap().into_block();
        times.push(block.timestamp);
        for log in block.txs.iter().flat_map(|tx| &tx.logs) {
            if log.address != funding
                || log.topics().first() != Some(&SettleFundingRate::SIGNATURE_HASH)
            {
                continue;
            }
            let event = SettleFundingRate::decode_log_data(&log.data).unwrap();
            found.push(Settled {
                block: block.number,
                ts: block.timestamp,
                market: event.marketId,
                end: u64::try_from(event.endTimestamp).unwrap(),
            });
        }
    }
    (found, times)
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

    let before = risex_dapp::history::open(dir)
        .unwrap()
        .state_at(from - 1, None)
        .unwrap();
    let funding = before.state.contracts().funding;
    let (settled, times) = settlements(dir, funding, from, to);

    // The intent is raised a second ahead of the interval's end, which holds only if a block is stamped a second
    // later than the one before it at the least: the range's consecutive timestamps, the block before it included.
    let mut previous = before.timestamp;
    let mut deltas = Vec::new();
    let mut not_rising = Vec::new();
    for (at, &ts) in (from..).zip(&times) {
        match ts.checked_sub(previous) {
            Some(delta) if delta >= 1 => deltas.push(delta),
            _ => not_rising.push(format!("block {at}: {ts} after {previous}")),
        }
        previous = ts;
    }

    // Every intent line with the block it was raised at, and each key with the first of them.
    let intents = std::fs::read_to_string(out.path().join("intents.jsonl")).unwrap_or_default();
    let mut raised: HashMap<B256, u64> = HashMap::new();
    let mut lines: Vec<(B256, u64)> = Vec::new();
    for line in intents.lines() {
        let line: serde_json::Value = serde_json::from_str(line).unwrap();
        let key: B256 = line["key"].as_str().unwrap().parse().unwrap();
        let block = line["at"]["block"].as_u64().unwrap();
        raised.entry(key).or_insert(block);
        lines.push((key, block));
    }
    let count = lines.len();

    // Every settlement has an intent for its market and interval, raised in an earlier block.
    let mut unannounced = Vec::new();
    let mut leads = Vec::new();
    for s in &settled {
        match raised.get(&interval_key(s.market, s.end)) {
            Some(&block) if block < s.block => leads.push(s.block - block),
            Some(&block) => unannounced.push(format!(
                "market {} interval ending {} settled at block {} (time {}), intent raised at {block}",
                s.market, s.end, s.block, s.ts
            )),
            None => unannounced.push(format!(
                "market {} interval ending {} settled at block {} (time {}), no intent",
                s.market, s.end, s.block, s.ts
            )),
        }
    }
    // No intent line, a key raised again included, is for an interval a settlement had already closed at or
    // before its block.
    let settled_at: HashMap<B256, u64> = settled
        .iter()
        .map(|s| (interval_key(s.market, s.end), s.block))
        .collect();
    let stale: Vec<_> = lines
        .iter()
        .filter(|(key, block)| settled_at.get(key).is_some_and(|at| at <= block))
        .collect();

    leads.sort_unstable();
    eprintln!(
        "blocks {from}..={to}: {} settlements, {count} intents, lead in blocks min {:?} median {:?}, {} settlements \
         without an earlier intent, {} intents for a settled interval; block timestamps rise by {:?}..={:?} s, {} \
         pairs do not rise",
        settled.len(),
        leads.first(),
        leads.get(leads.len() / 2),
        unannounced.len(),
        stale.len(),
        deltas.iter().min(),
        deltas.iter().max(),
        not_rising.len()
    );
    assert!(not_rising.is_empty(), "{not_rising:#?}");
    assert!(!settled.is_empty(), "the range holds no settlement");
    assert!(unannounced.is_empty(), "{unannounced:#?}");
    assert!(stale.is_empty(), "{stale:?}");
}
