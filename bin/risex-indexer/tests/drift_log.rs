//! The book-drift alert over a stretch of a recorded event log: every raise and clear in `alerts.jsonl` equals what a
//! pass that reads the state at every block and evaluates the rule from scratch derives. Needs a log; ignored
//! otherwise.
//!
//! `RISEX_LOG_DIR=<log dir> [RISEX_DRIFT_OPTIONS=raise_bps=10,clear_bps=5,blocks=3] [RISEX_ALERTS_FROM=27052811]
//! [RISEX_ALERTS_TO=27065178] cargo test --release -p risex-indexer --test drift_log -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

mod log_proof;

use std::{collections::BTreeMap, path::Path};

use alloy::primitives::U256;
use log_proof::{Change, alerts, before, blocks, env, range, walk};
use risex_dapp::{Risex, history::LABELS};

/// What the pass holds of a market: blocks in a row over the raise bound, and whether the alert is on.
#[derive(Default)]
struct Run {
    over: u32,
    on: bool,
}

/// The transitions of `book_drift` from the state at every block: each market's prices at the block's time,
/// the mid as `(bid + ask) / 2` rounded down, and the rule in integers.
fn derived(
    dir: &Path,
    from: u64,
    to: u64,
    raise: u64,
    clear: u64,
    need: u32,
) -> (Vec<Change>, u64) {
    let mut runs: BTreeMap<u16, Run> = BTreeMap::new();
    let mut changes = Vec::new();
    let mut none = 0;
    let (start, _) = before(dir, from);
    walk(&blocks(dir, from, to), start, |block, state| {
        let mut markets: Vec<u16> = state.markets().map(|(market, _)| market).collect();
        markets.sort_unstable();
        for market in markets {
            let run = runs.entry(market).or_default();
            let Some(p) = state.prices(market).filter(|p| !p.index.is_zero()) else {
                // No price, or an index of 0: neither counts nor clears, and the run is over.
                run.over = 0;
                none += 1;
                continue;
            };
            let mid = (p.bid + p.ask) / U256::from(2);
            let scaled = mid.abs_diff(p.index) * U256::from(10_000);
            run.over = if scaled > U256::from(raise) * p.index {
                run.over + 1
            } else {
                0
            };
            let bps = i128::try_from(scaled / p.index).unwrap();
            if !run.on && run.over >= need {
                run.on = true;
                changes.push(Change::new(
                    block.number,
                    u64::from(market),
                    true,
                    "Warn",
                    bps,
                ));
            } else if run.on && scaled < U256::from(clear) * p.index {
                run.on = false;
                changes.push(Change::new(
                    block.number,
                    u64::from(market),
                    false,
                    "Warn",
                    bps,
                ));
            }
        }
    });
    (changes, none)
}

/// `raise_bps=<n>,clear_bps=<m>,blocks=<k>` as the option string of a case; its three numbers.
fn numbers(options: &str) -> (u64, u64, u32) {
    let mut found = options
        .split(',')
        .map(|pair| pair.split_once('=').unwrap().1);
    let mut next = || found.next().unwrap();
    (
        next().parse().unwrap(),
        next().parse().unwrap(),
        next().parse().unwrap(),
    )
}

#[test]
#[ignore = "needs RISEX_LOG_DIR, a recorded event log"]
fn every_raise_and_clear_equals_a_pass_that_reads_the_state_at_every_block() {
    let Some(dir) = env("RISEX_LOG_DIR") else {
        eprintln!("RISEX_LOG_DIR is not set: nothing checked");
        return;
    };
    let dir = Path::new(&dir);
    let (from, to) = range();
    // The defaults, then two tighter ones: more markets cross them, one of them on a single block.
    let cases = env("RISEX_DRIFT_OPTIONS").map_or_else(
        || {
            vec![
                "raise_bps=100,clear_bps=50,blocks=5".to_owned(),
                "raise_bps=10,clear_bps=5,blocks=3".to_owned(),
                "raise_bps=2,clear_bps=1,blocks=1".to_owned(),
            ]
        },
        |options| options.split(';').map(str::to_owned).collect(),
    );
    let mut total = 0;
    for options in cases {
        let (raise, clear, need) = numbers(&options);
        let out = tempfile::tempdir().unwrap();
        let named = [format!("drift:{options}")];
        let plugins = risex_indexer::plugins::for_replay(&named, out.path()).unwrap();
        let report =
            rise_engine::replay::replay::<Risex>(dir, LABELS, from, to, plugins, out.path())
                .unwrap();
        assert!(report.healthy(), "{report:?}");
        let got = alerts(out.path(), "book_drift");
        let (want, none) = derived(dir, from, to, raise, clear, need);
        let raises = got.iter().filter(|c| c.active).count();
        let markets: std::collections::BTreeSet<_> = got.iter().map(|c| c.subject).collect();
        eprintln!(
            "blocks {from}..={to}, {options}: {raises} raises, {} clears, {} markets, {} transitions derived, {none} market-blocks with no price",
            got.len() - raises,
            markets.len(),
            want.len()
        );
        assert_eq!(got, want, "{options}");
        total += got.len();
    }
    assert!(
        total > 0,
        "no case gave a transition: the proof proves nothing"
    );
}
