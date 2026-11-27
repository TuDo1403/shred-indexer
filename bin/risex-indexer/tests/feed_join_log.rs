//! Joining late against following from the start, over a stretch of a recorded event log: the real monitor, a
//! sealed side that trails the pending one by a few blocks (and writes the full set from its own state), pending
//! replaced by sealed at intervals and applying again what sealed has not, a reader that followed from the first
//! frame, and readers that joined at regular points. After every later block a joined reader equals the follower
//! on every market row, every unit and the doubt, and on every account the pending side published after the cut;
//! on the others it holds the full set's record, which is listed when it is not the follower's, with its cause
//! and how many blocks it stayed different. Needs a log; ignored otherwise. The same checks as
//! `feed_join.rs`, streaming the blocks.
//!
//! `RISEX_MONITOR_LOG=<copy of data/mainnet> RISEX_MONITOR_FROM=<anchor block> RISEX_MONITOR_TO=<last block>
//! [RISEX_MONITOR_SHARDS=1] [RISEX_MONITOR_WAKE=1] [RISEX_JOIN_LAG=3] [RISEX_JOIN_EVERY=250] [RISEX_JOIN_FOLLOW=60]
//! [RISEX_MONITOR_ROLLBACKS=<every n blocks>]
//! cargo test --release -p risex-indexer --test feed_join_log -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{env, monitor_options, start_monitor, write_full};
use rise_engine::host::Host;
use rise_feed::{
    Mirror, Opened, Reader, Step,
    frame::Frame,
    full::{full_path, read_full},
};
use rise_plugin::At;
use rise_source::Block;
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_risk::RiskRecord;
use risex_risk::{RING_ID, RiskItem, RiskWorker, mirror_worker};
use risex_state::state::State;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::PathBuf,
    time::{Duration, Instant},
};

fn apply_plain(state: &mut State, block: &Block) {
    state.begin_block(block.timestamp);
    for tx in &block.txs {
        state.apply_tx(&tx.logs);
        state.opened_markets();
        state.take_inexact();
    }
}

fn apply_pending(monitor: &mut Host<Risex>, state: &mut Risex, block: &Block) {
    state.state.begin_block(block.timestamp);
    for tx in &block.txs {
        monitor.before_tx(state, block.number);
        let report = state.state.apply_tx(&tx.logs);
        state.state.opened_markets();
        state.state.take_inexact();
        let at = At {
            block: block.number,
            tx: tx.tx_index,
        };
        monitor.note_tx(state, tx, !report.is_clean(), at, None);
    }
    monitor.flush(state);
}

fn seal(monitor: &mut Host<Risex>, state: &Risex, block: &Block) {
    monitor.flush(state);
    monitor.time_moved(
        state,
        At {
            block: block.number,
            tx: 0,
        },
        block.timestamp,
    );
    monitor.sealed(state, block.number);
}

fn drain(mirror: &mut Mirror<RiskWorker>, last: &mut HashMap<u32, u64>) {
    let mut users = Vec::new();
    loop {
        match mirror.step_seen(|item| users.extend(item.user())).unwrap() {
            Step::Idle => return,
            Step::Applied => {}
            Step::Committed { .. } => {
                let position = mirror.reader().position();
                for user in users.drain(..) {
                    last.insert(user, position);
                }
            }
        }
    }
}

struct Joined {
    mirror: Mirror<RiskWorker>,
    block: u64,
    cut: u64,
    full: HashMap<u32, RiskRecord>,
    /// Users that differed from the follower right after the join: the cause and the blocks (since the join)
    /// they were still different at.
    differed: BTreeMap<u32, (&'static str, u64)>,
    still: BTreeMap<u32, bool>,
    joined_at: u64,
    index: usize,
    /// Writing the full set (the sealed side's cost), joining from it, and catching up to the ring's head.
    time: [Duration; 3],
}

/// Why `joined` and `follower` hold different records of an account.
fn cause(j: Option<&RiskRecord>, f: Option<&RiskRecord>) -> &'static str {
    match (j, f) {
        (None, Some(held)) if !held.active => {
            "inactive at the join's block: the full set carries active accounts only"
        }
        (Some(a), Some(b)) if a.stored != b.stored && a.legs == b.legs => {
            "the collateral differs, the legs are equal"
        }
        (Some(a), Some(b)) if a.stored == b.stored && a.legs != b.legs => {
            "a leg differs, the collateral is equal"
        }
        (Some(_), Some(_)) => "the collateral and a leg differ",
        (None, Some(_)) => "the account is active at the follower and absent from the full set",
        (Some(_), None) => "the full set has an account the follower never published",
        (None, None) => "none",
    }
}

#[test]
#[ignore = "needs RISEX_MONITOR_LOG, a recorded event log"]
#[expect(clippy::too_many_lines, reason = "one replay, start to report")]
fn joined_readers_equal_the_follower_over_the_log() {
    let (Some(dir), Some(from), Some(to)) = (
        env("RISEX_MONITOR_LOG"),
        env("RISEX_MONITOR_FROM"),
        env("RISEX_MONITOR_TO"),
    ) else {
        eprintln!("RISEX_MONITOR_LOG, _FROM and _TO are not set: nothing checked");
        return;
    };
    let (dir, from, to) = (
        PathBuf::from(dir),
        from.parse::<u64>().unwrap(),
        to.parse::<u64>().unwrap(),
    );
    let shards = env("RISEX_MONITOR_SHARDS").map_or(1, |n| n.parse().unwrap());
    let wake = env("RISEX_MONITOR_WAKE").is_none_or(|v| v == "1");
    let lag = env("RISEX_JOIN_LAG").map_or(3, |n| n.parse::<usize>().unwrap());
    let every = env("RISEX_JOIN_EVERY").map_or(250, |n| n.parse::<u64>().unwrap());
    let follow = env("RISEX_JOIN_FOLLOW").map_or(60, |n| n.parse::<u64>().unwrap());
    let rollbacks = env("RISEX_MONITOR_ROLLBACKS").map(|n| n.parse::<u64>().unwrap());
    let ring_dir = tempfile::tempdir().unwrap();
    let ring = ring_dir.path().join("updates.ring");
    let history = risex_dapp::history::open(&dir).unwrap();
    let start = history.state_at(from, None).unwrap().state;
    let mut sealed = start.clone();
    let mut state = Risex::new(start);
    let markets: Vec<u16> = state.state.markets().map(|(id, _)| id).collect();
    let mut monitor = start_monitor(
        &MonitorOptions {
            shards,
            wake,
            batch: 1,
            feed: Some((ring.clone(), 1 << 30)),
            ..monitor_options()
        },
        &mut state,
    )
    .unwrap();
    let mut follower = Mirror::open(&ring, RING_ID, mirror_worker(wake)).unwrap();
    let (mut last, mut scratch) = (HashMap::new(), HashMap::new());
    drain(&mut follower, &mut last);
    let mut window: VecDeque<Block> = VecDeque::new();
    let mut joins: Vec<Joined> = Vec::new();
    let (mut blocks, mut rolled, mut comparisons, mut suspect_joins) = (0u64, 0u64, 0u64, 0u64);
    let began = Instant::now();
    let reader = rise_log::Reader::open(&dir).unwrap();
    for block in reader.blocks(from + 1, to) {
        let block = block.unwrap().into_block();
        if rollbacks.is_some_and(|every| (blocks + 1) % every == 0) && !window.is_empty() {
            // Pending is replaced by the sealed state and applies again what the sealed side has not.
            state.state.restore_from(&sealed);
            monitor.rolled_back(
                &state,
                At {
                    block: block.number,
                    tx: 0,
                },
            );
            for again in &window {
                apply_pending(&mut monitor, &mut state, again);
            }
            rolled += 1;
        }
        apply_pending(&mut monitor, &mut state, &block);
        window.push_back(block);
        blocks += 1;
        if window.len() > lag {
            let done = window.pop_front().unwrap();
            apply_plain(&mut sealed, &done);
            seal(&mut monitor, &state, &done);
        }
        drain(&mut follower, &mut last);
        let users: Vec<u32> = {
            let mut users: Vec<u32> = state
                .state
                .accounts()
                .map(|(user, _)| user)
                .chain(sealed.accounts().map(|(user, _)| user))
                .collect();
            users.sort_unstable();
            users.dedup();
            users
        };
        for join in joins.iter_mut().filter(|j| blocks - j.joined_at <= follow) {
            drain(&mut join.mirror, &mut scratch);
            for &market in &markets {
                assert_eq!(
                    join.mirror.worker().shard().row(market),
                    follower.worker().shard().row(market),
                    "market {market} after block {} (join {}, block {})",
                    block_number(&window),
                    join.index,
                    join.block
                );
            }
            let mut differ = 0u64;
            for &user in &users {
                let (j, f) = (
                    join.mirror.worker().shard().record(user),
                    follower.worker().shard().record(user),
                );
                let republished = last.get(&user).is_some_and(|&at| at > join.cut);
                let expected = if republished { f } else { join.full.get(&user) };
                assert_eq!(
                    j, expected,
                    "join {} (block {}): account {user}, republished since the cut: {republished}",
                    join.index, join.block
                );
                if j != f {
                    differ += 1;
                    join.differed
                        .entry(user)
                        .or_insert_with(|| (cause(j, f), 0))
                        .1 = blocks - join.joined_at;
                    join.still.insert(user, true);
                } else if let Some(still) = join.still.get_mut(&user) {
                    *still = false;
                }
            }
            comparisons += users.len() as u64;
            let (ju, fu) = (
                join.mirror.worker().shard().units(),
                follower.worker().shard().units(),
            );
            for unit in ju.iter().chain(&fu) {
                if ju.contains(unit) != fu.contains(unit) {
                    assert!(
                        join.mirror.worker().shard().record(unit.0)
                            != follower.worker().shard().record(unit.0),
                        "a unit of account {} differs and its record does not: {unit:?}",
                        unit.0
                    );
                }
            }
            assert_eq!(
                join.mirror.worker().shard().suspect(),
                follower.worker().shard().suspect(),
                "the doubt"
            );
            let _ = differ;
        }
        if blocks.is_multiple_of(every) && !window.is_empty() && blocks as usize > lag {
            let sealed_number = block_number(&window) - window.len() as u64;
            let began_write = Instant::now();
            write_full(
                &full_path(&ring),
                follower.reader().run_id(),
                sealed_number,
                &sealed,
            )
            .unwrap();
            let wrote = began_write.elapsed();
            let began_join = Instant::now();
            let mirror = Mirror::join(&ring, RING_ID, Duration::ZERO, mirror_worker(wake)).unwrap();
            let joined = began_join.elapsed();
            let Opened::Joined { block, .. } = *mirror.opened() else {
                panic!("a join is a join");
            };
            assert_eq!(block, sealed_number);
            let cut = Reader::attach(&ring, RING_ID)
                .unwrap()
                .entry_after(block)
                .unwrap()
                .unwrap()
                .position;
            let mut full = HashMap::new();
            for frame in read_full::<RiskItem>(&full_path(&ring), RING_ID)
                .unwrap()
                .frames
            {
                if let Frame::Record(RiskItem::Record(record)) = frame {
                    full.insert(record.user, record);
                }
            }
            let mut join = Joined {
                mirror,
                block,
                cut,
                full,
                differed: BTreeMap::new(),
                still: BTreeMap::new(),
                joined_at: blocks,
                index: joins.len(),
                time: [wrote, joined, Duration::ZERO],
            };
            let began_catch_up = Instant::now();
            drain(&mut join.mirror, &mut scratch);
            join.time[2] = began_catch_up.elapsed();
            suspect_joins += u64::from(join.mirror.worker().shard().suspect().is_some());
            let _ = &mut join;
            joins.push(join);
        }
    }
    // Account for the joins: what differed right after, by cause, and how long.
    let mut by_cause: BTreeMap<&'static str, (u64, u64, u64)> = BTreeMap::new();
    let mut times: [Vec<u128>; 3] = Default::default();
    for join in &joins {
        for (all, one) in times.iter_mut().zip(join.time) {
            all.push(one.as_micros());
        }
        for (user, (cause, blocks_different)) in &join.differed {
            let entry = by_cause.entry(cause).or_default();
            entry.0 += 1;
            entry.1 = entry.1.max(*blocks_different);
            entry.2 += u64::from(join.still.get(user).copied().unwrap_or(false));
            println!(
                "join {} (block {}): account {user}: {cause}; different for {blocks_different} blocks of the {follow} followed{}",
                join.index,
                join.block,
                if join.still.get(user).copied().unwrap_or(false) {
                    ", still different at the end"
                } else {
                    ""
                }
            );
        }
    }
    times.iter_mut().for_each(|all| all.sort_unstable());
    let report = monitor.finish();
    println!(
        "{}",
        serde_json::json!({
            "from": from, "to": to, "blocks": blocks, "lag": lag, "join_every": every, "followed_blocks": follow,
            "rollbacks_injected": rolled, "joins": joins.len(), "joins_while_suspect": suspect_joins,
            "record_comparisons": comparisons,
            "differing_accounts_by_cause": by_cause.iter().map(|(cause, (n, longest, still))| serde_json::json!({
                "cause": cause, "accounts": n, "longest_blocks": longest, "still_different_at_the_end": still})).collect::<Vec<_>>(),
            "write_full_micros_median": times[0].get(times[0].len() / 2), "write_full_micros_max": times[0].last(),
            "join_micros_median": times[1].get(times[1].len() / 2), "join_micros_max": times[1].last(),
            "catch_up_micros_median": times[2].get(times[2].len() / 2), "catch_up_micros_max": times[2].last(),
            "test_seconds": began.elapsed().as_secs(),
            "feed_frames": report.feed_frames, "feed_lost": report.feed_lost,
        })
    );
    assert_eq!(report.feed_lost, 0);
}

/// The number of the newest block in the window.
fn block_number(window: &VecDeque<Block>) -> u64 {
    window.back().map_or(0, |block| block.number)
}
