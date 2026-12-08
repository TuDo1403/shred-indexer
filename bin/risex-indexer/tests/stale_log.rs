//! The staleness alert over a stretch of a recorded event log: every raise and clear in `alerts.jsonl` equals what a
//! pass that reads the state at every block and evaluates the rule from scratch derives. Needs a log; ignored
//! otherwise.
//!
//! `RISEX_LOG_DIR=<log dir> [RISEX_ALERTS_FROM=27052811] [RISEX_ALERTS_TO=27065178]
//! cargo test --release -p risex-indexer --test stale_log -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

mod log_proof;

use std::{collections::BTreeMap, path::Path};

use alloy::primitives::{B256, LogData};
use alloy::sol_types::SolEvent;
use log_proof::{Change, alerts, before, blocks, env, range, walk};
use rise_source::Block;
use risex_abi::ValueUpdate;
use risex_dapp::{Risex, history::LABELS};
use risex_state::state::State;

const NS: i128 = 1_000_000_000;

/// A feed's subject, as the plugin documents it and the oracle derives it: the first six bytes of the id as a number.
fn subject(id: &B256) -> u64 {
    id.0[..6]
        .iter()
        .fold(0, |n, byte| n << 8 | u64::from(*byte))
}

/// The transitions of `stork_stale` for a feed older than `max_age_s`, from the state at every block: each feed
/// a market reads, its age in integers against the age, and what changed against the block before. The start state
/// is read first, at the block before the range and the time the state holds: a run starts by saying what is stale.
fn derived(blocks: &[Block], max_age_s: u64, start: State) -> Vec<Change> {
    let mut on: BTreeMap<B256, bool> = BTreeMap::new();
    let mut changes = Vec::new();
    let mut read = |number: u64, now: u64, state: &State| {
        let oracle = state.oracle();
        // Each feed a market names, with whether a market that is not delisted does: a delisted market reads no feed.
        let mut feeds: BTreeMap<B256, (u64, bool)> = BTreeMap::new();
        for (market, _) in state.markets() {
            let Some(m) = oracle.market(market) else {
                continue;
            };
            for id in [m.index_feed, m.mark_feed].into_iter().flatten() {
                if let Some(feed) = oracle.feed(&id) {
                    let watched = feeds.entry(id).or_insert((feed.stork_timestamp_ns, false));
                    watched.1 |= !m.delisted;
                }
            }
        }
        for (id, (timestamp_ns, watched)) in feeds {
            let age = i128::from(now) * NS - i128::from(timestamp_ns);
            // Never observed (0) is not stale; exactly the age is not; a feed no longer watched is not either.
            let stale = watched && timestamp_ns != 0 && age > i128::from(max_age_s) * NS;
            if on.insert(id, stale).unwrap_or(false) != stale {
                changes.push(Change::new(number, subject(&id), stale, "Page", age / NS));
            }
        }
    };
    read(blocks[0].number - 1, start.now(), &start);
    walk(blocks, start, |block, state| {
        read(block.number, block.timestamp, state);
    });
    changes
}

/// The first four feeds a market of `state` reads, by id, that stay valid for 150 s or more.
fn outaged(state: &State) -> Vec<B256> {
    let limit = |id: &B256| state.oracle().feed(id).map(|feed| feed.max_age_secs);
    read(state)
        .into_iter()
        .filter(|id| limit(id).is_some_and(|secs| secs == 0 || secs >= 150))
        .take(OUTAGES.len())
        .collect()
}

/// The feeds a market of `state` reads.
fn read(state: &State) -> Vec<B256> {
    let oracle = state.oracle();
    let mut ids: Vec<B256> = state
        .markets()
        .filter_map(|(market, _)| oracle.market(market))
        .flat_map(|m| [m.index_feed, m.mark_feed])
        .flatten()
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// How long each outaged feed's observation stands still, in blocks of a second.
const OUTAGES: [u64; 4] = [30, 70, 110, 140];

/// `blocks` with an outage of Stork's: from the 50th block of the range, the observation time of each of `feeds` (the
/// first four a market reads, by id, whose price stays valid for 150 s) stops at what it was, for [`OUTAGES`] blocks.
/// Its price stays what it was, so the reducer's own check of each mark holds, and its age grows a second a block.
/// Stork updates every feed every second or two, so no feed is ever stale in the recorded range, nor cleared: this is
/// the only way the proof sees one clear. The first is back before a default age of 60 s has passed and never raises.
fn with_outage(mut blocks: Vec<Block>, feeds: &[B256]) -> Vec<Block> {
    let first = blocks[0].number + 50;
    let mut frozen: Vec<Option<[u8; 8]>> = vec![None; feeds.len()];
    for block in &mut blocks {
        for ((feed, length), frozen) in feeds.iter().zip(OUTAGES).zip(&mut frozen) {
            if !(first..first + length).contains(&block.number) {
                continue;
            }
            for log in block.txs.iter_mut().flat_map(|tx| &mut tx.logs) {
                if log.topics() != [ValueUpdate::SIGNATURE_HASH, *feed] {
                    continue;
                }
                // `timestampNs` is the data's first word, a `uint64`.
                let mut data = log.data.data.to_vec();
                let stamp = frozen.get_or_insert_with(|| data[24..32].try_into().unwrap());
                data[24..32].copy_from_slice(stamp);
                log.data = LogData::new_unchecked(log.topics().to_vec(), data.into());
            }
        }
    }
    blocks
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
    // The defaults over the recorded range raise nothing: Stork's feeds are never two seconds old. So the proof
    // also runs with an age of one second, and over the range with an outage of some feeds.
    let mut total = 0;
    for (max_age_s, outage) in [(60, false), (1, false), (60, true)] {
        let (start, _) = before(dir, from);
        let mut blocks = blocks(dir, from, to);
        if outage {
            blocks = with_outage(blocks, &outaged(&start));
        }
        let out = tempfile::tempdir().unwrap();
        let named = [format!("stale:max_age_s={max_age_s}")];
        let plugins = risex_indexer::plugins::for_replay(&named, out.path()).unwrap();
        // The unchanged range is the replay's own; a changed one is handed to the loop the replay runs.
        let report = if outage {
            rise_engine::replay::run_from::<Risex>(
                start.clone(),
                from - 1,
                blocks.iter().cloned().map(Ok),
                plugins,
                out.path(),
            )
            .unwrap()
            .finish_into(out.path())
            .unwrap()
        } else {
            rise_engine::replay::replay::<Risex>(dir, LABELS, from, to, plugins, out.path())
                .unwrap()
        };
        assert!(report.healthy(), "{report:?}");
        let got = alerts(out.path(), "stork_stale");
        let want = derived(&blocks, max_age_s, start);
        let raises = got.iter().filter(|c| c.active).count();
        let feeds: std::collections::BTreeSet<_> = got.iter().map(|c| c.subject).collect();
        eprintln!(
            "blocks {from}..={to}, max_age_s={max_age_s}, outage {outage}: {raises} raises, {} clears, {} feeds, {} \
             transitions derived",
            got.len() - raises,
            feeds.len(),
            want.len()
        );
        assert_eq!(got, want, "max_age_s={max_age_s}, outage {outage}");
        total += got.len();
    }
    assert!(
        total > 0,
        "no case gave a transition: the proof proves nothing"
    );
}
