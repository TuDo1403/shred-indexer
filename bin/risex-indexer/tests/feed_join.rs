//! Joining late against following from the start: the real monitor over the replay fixture with the sealed
//! side lagging the pending one, a reader that followed from the first frame, and readers that joined from the
//! sealed side's full set at many points. After every later block a joined reader equals the follower, except
//! on the accounts the test itself computes as different: those the pending side has not published since the
//! cut, whose sealed record at the join's block is not the record the pending side last published. They are
//! listed with their cause and counted.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{SlowBook, glue, start_monitor, write_full};
use rise_engine::{glue::Glue, host::Host};
use rise_feed::{
    Mirror, Opened, Reader, Step,
    frame::Frame,
    full::{full_path, read_full},
};
use rise_plugin::Partition;
use rise_source::Block;
use risex_dapp::Risex;
use risex_indexer::monitor::MonitorOptions;
use risex_risk::RiskRecord;
use risex_risk::{RING_ID, Risk, RiskItem, RiskWorker, mirror_worker};
use risex_state::state::State;
use risex_testkit::replay_fixture;
use risex_views::At;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::Arc,
    time::Duration,
};

fn options(path: &Path) -> MonitorOptions {
    MonitorOptions {
        shards: 1,
        wake: true,
        queue: 1_024,
        shard_queue: 65_536,
        batch: 1,
        out: None,
        hold: None,
        shard_hold: None,
        feed: Some((path.to_path_buf(), 256 << 20)),
    }
}

/// How a run is driven.
#[derive(Default, Clone, Copy)]
struct Plan {
    /// Blocks the sealed side trails the pending one by.
    lag: usize,
    /// A join is made after every this many blocks.
    join_every: usize,
    /// Pending is replaced by the sealed state at this block (an index in the run) and replays what it had.
    rollback_at: Option<usize>,
    /// A reducer error in the last transaction of this block, settled by its seal.
    doubt_at: Option<usize>,
    /// The run goes on past a cause at this block (index): the state is suspect from there for good, whatever the
    /// seals say, so a join after the failure's own block starts suspect from the entry's doubt alone.
    condemn_at: Option<usize>,
    /// The sealed state the full set is made from has one account's position changed by hand (a different
    /// account for each join): a sealed record that is not what pending published, to show what the test
    /// measures. Everything else about the join is as it is.
    perturb: bool,
}

/// A reader that joined: where, from which records, and what it has differed on.
struct Joined {
    mirror: Mirror<RiskWorker>,
    block: u64,
    /// The ring position it follows from.
    cut: u64,
    /// The records of the full set it was given.
    full: HashMap<u32, RiskRecord>,
    /// The users it differed from the follower on right after the join, with the blocks it took to stop.
    differed: BTreeMap<u32, (&'static str, Option<usize>)>,
    index: usize,
    /// The index in the run of the block after which it joined.
    joined_at: usize,
}

/// What a run found.
#[derive(Debug, Default)]
struct Outcome {
    joins: usize,
    comparisons: u64,
    /// Accounts that differed right after a join, by cause.
    differing: BTreeMap<&'static str, usize>,
    /// The most blocks a difference lasted before the account was published again, and the differences still
    /// there at the end.
    longest: usize,
    remaining: usize,
    /// Joins made while the pending state was suspect: each started suspect and ended as the follower did.
    suspect_joins: usize,
}

/// How many blocks after its join a joined reader is compared with the follower.
const FOLLOWED: usize = 12;

fn apply_plain(state: &mut State, block: &Block) {
    state.begin_block(block.timestamp);
    for tx in &block.txs {
        state.apply_tx(&tx.logs);
        state.opened_markets();
        state.take_inexact();
    }
}

/// One block as the pending loop applies it. Returns whether a failure was injected.
fn apply_pending(monitor: &mut Host<Risex>, state: &mut Risex, block: &Block, fail_last: bool) {
    state.state.begin_block(block.timestamp);
    for (i, tx) in block.txs.iter().enumerate() {
        monitor.before_tx(state, block.number);
        let report = state.state.apply_tx(&tx.logs);
        state.state.opened_markets();
        state.state.take_inexact();
        let at = At {
            block: block.number,
            tx: tx.tx_index,
        };
        let errors = !report.is_clean() || (fail_last && i + 1 == block.txs.len());
        monitor.note_tx(state, tx, errors, at, None);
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

/// Steps `mirror` to the end of the ring.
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

/// The accounts that differ between `joined` and `follower`, with why.
fn differing(
    joined: &Joined,
    follower: &Mirror<RiskWorker>,
    last: &HashMap<u32, u64>,
    users: &[u32],
) -> BTreeMap<u32, &'static str> {
    let mut out = BTreeMap::new();
    for &user in users {
        let (j, f) = (
            joined.mirror.worker().shard().record(user),
            follower.worker().shard().record(user),
        );
        // The rule being tested: an account the pending side published after the cut is the follower's; any
        // other is what the full set said, or nothing when it did not carry the account.
        let republished = last.get(&user).is_some_and(|&at| at > joined.cut);
        let expected = if republished {
            f
        } else {
            joined.full.get(&user)
        };
        assert_eq!(
            j, expected,
            "join {} (block {}): account {user}, republished since the cut: {republished}",
            joined.index, joined.block
        );
        if j != f {
            out.insert(
                user,
                match (j, f) {
                    (None, Some(held)) if !held.active => {
                        "inactive at the join's block: the full set carries active accounts only"
                    }
                    _ => "the sealed record at the join's block is not what pending last published",
                },
            );
        }
    }
    out
}

/// Joined and follower hold the same markets and, but for the accounts in `differ`, the same units.
fn same_market_and_units(
    joined: &Mirror<RiskWorker>,
    follower: &Mirror<RiskWorker>,
    markets: &[u16],
    differ: &BTreeMap<u32, &'static str>,
    at: &str,
) {
    for &market in markets {
        assert_eq!(
            joined.worker().shard().row(market),
            follower.worker().shard().row(market),
            "market {market} {at}"
        );
    }
    let (j, f) = (
        joined.worker().shard().units(),
        follower.worker().shard().units(),
    );
    for unit in j.iter().chain(&f) {
        if (j.contains(unit) != f.contains(unit)) && !differ.contains_key(&unit.0) {
            panic!(
                "a unit of account {} differs and the account does not {at}: {unit:?}",
                unit.0
            );
        }
    }
    assert_eq!(
        joined.worker().shard().suspect(),
        follower.worker().shard().suspect(),
        "the doubt {at}"
    );
}

#[expect(clippy::too_many_lines, reason = "one run, start to outcome")]
fn run(start: State, blocks: &[Block], plan: Plan) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("updates.ring");
    let mut sealed = start.clone();
    let mut history = vec![sealed.clone()];
    let mut state = Risex::new(start);
    let mut monitor = start_monitor(&options(&ring), &mut state).unwrap();
    let mut follower = Mirror::open(&ring, RING_ID, mirror_worker(true)).unwrap();
    let (mut last, mut scratch) = (HashMap::new(), HashMap::new());
    drain(&mut follower, &mut last);
    let mut joins: Vec<Joined> = Vec::new();
    let mut outcome = Outcome::default();
    let markets: Vec<u16> = state.state.markets().map(|(id, _)| id).collect();
    for (i, block) in blocks.iter().enumerate() {
        if plan.rollback_at == Some(i) && i >= plan.lag && plan.lag > 0 {
            // Pending is replaced by the sealed state (block i - lag) and applies again what the sealed side
            // has not: the blocks after it, up to this one.
            state.state.restore_from(&sealed);
            monitor.rolled_back(
                &state,
                At {
                    block: block.number,
                    tx: 0,
                },
            );
            for again in &blocks[i - plan.lag..i] {
                apply_pending(&mut monitor, &mut state, again, false);
            }
        }
        apply_pending(&mut monitor, &mut state, block, plan.doubt_at == Some(i));
        if plan.condemn_at == Some(i) {
            monitor.condemned(
                &state,
                At {
                    block: block.number,
                    tx: 0,
                },
            );
        }
        if i >= plan.lag {
            let sealed_block = &blocks[i - plan.lag];
            apply_plain(&mut sealed, sealed_block);
            history.push(sealed.clone());
            seal(&mut monitor, &state, sealed_block);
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
        // A join is followed for a while, not for the rest of the run: the comparison is every account, every block.
        for join in joins
            .iter_mut()
            .filter(|join| i - join.joined_at <= FOLLOWED)
        {
            drain(&mut join.mirror, &mut scratch);
            let differ = differing(join, &follower, &last, &users);
            same_market_and_units(&join.mirror, &follower, &markets, &differ, "after a block");
            outcome.comparisons += users.len() as u64;
            for (user, (_, stopped)) in &mut join.differed {
                if stopped.is_none() && !differ.contains_key(user) {
                    *stopped = Some(i);
                }
            }
        }
        if i >= plan.lag && (i + 1) % plan.join_every == 0 {
            let sealed_block = &blocks[i - plan.lag];
            let mut content = history[history.len() - 1].clone();
            if plan.perturb {
                let mut keys: Vec<(u16, u32)> = content
                    .positions()
                    .filter(|(_, position)| position.size != 0)
                    .map(|(key, _)| key)
                    .collect();
                keys.sort_unstable();
                let (market, user) = keys[joins.len() % keys.len()];
                let mut position = *content
                    .positions()
                    .find(|(key, _)| *key == (market, user))
                    .unwrap()
                    .1;
                position.quote += 1_000_000_000_000_000_000;
                content.set_position(market, user, position);
            }
            let run_id = follower.reader().run_id();
            write_full(&full_path(&ring), run_id, sealed_block.number, &content).unwrap();
            let mut mirror =
                Mirror::join(&ring, RING_ID, Duration::ZERO, mirror_worker(true)).unwrap();
            let Opened::Joined { block, .. } = *mirror.opened() else {
                panic!("a join is a join");
            };
            assert_eq!(block, sealed_block.number);
            let cut = Reader::attach(&ring, RING_ID)
                .unwrap()
                .entry_after(block)
                .unwrap()
                .unwrap()
                .position;
            let mut records = HashMap::new();
            for frame in read_full::<RiskItem>(&full_path(&ring), RING_ID)
                .unwrap()
                .frames
            {
                if let Frame::Record(RiskItem::Record(record)) = frame {
                    records.insert(record.user, record);
                }
            }
            drain(&mut mirror, &mut scratch);
            let mut join = Joined {
                mirror,
                block,
                cut,
                full: records,
                differed: BTreeMap::new(),
                index: joins.len(),
                joined_at: i,
            };
            let differ = differing(&join, &follower, &last, &users);
            same_market_and_units(&join.mirror, &follower, &markets, &differ, "at the join");
            for (&user, &cause) in &differ {
                *outcome.differing.entry(cause).or_default() += 1;
                join.differed.insert(user, (cause, None));
            }
            outcome.suspect_joins += usize::from(join.mirror.worker().shard().suspect().is_some());
            joins.push(join);
            outcome.joins += 1;
        }
    }
    for join in &joins {
        for (user, (cause, stopped)) in &join.differed {
            match stopped {
                Some(at) => outcome.longest = outcome.longest.max(at - join.joined_at),
                None => outcome.remaining += 1,
            }
            println!(
                "join {} (block {}): account {user} differed: {cause}; {}",
                join.index,
                join.block,
                stopped.map_or("never put right".to_owned(), |at| format!(
                    "put right at block index {at}"
                ))
            );
        }
    }
    println!("{outcome:?}");
    monitor.finish();
    outcome
}

fn fixture() -> (State, Vec<Block>) {
    let (state, blocks) = replay_fixture(100);
    (state, blocks.into_iter().take(36).collect())
}

#[test]
fn a_joined_reader_equals_the_follower_after_every_block_with_the_sealed_side_behind() {
    let (state, blocks) = fixture();
    let outcome = run(
        state,
        &blocks,
        Plan {
            lag: 3,
            join_every: 5,
            ..Plan::default()
        },
    );
    assert!(outcome.joins >= 6, "{outcome:?}");
    assert!(outcome.comparisons > 0);
    assert!(outcome.differing.is_empty(), "{outcome:?}");
}

#[test]
fn a_joined_reader_equals_the_follower_through_a_rollback() {
    let (state, blocks) = fixture();
    let outcome = run(
        state,
        &blocks,
        Plan {
            lag: 3,
            join_every: 4,
            rollback_at: Some(20),
            ..Plan::default()
        },
    );
    assert!(outcome.joins >= 6, "{outcome:?}");
    assert!(outcome.differing.is_empty(), "{outcome:?}");
}

#[test]
fn a_join_between_a_failure_and_its_settling_starts_suspect() {
    let (state, blocks) = fixture();
    let outcome = run(
        state,
        &blocks,
        Plan {
            lag: 4,
            join_every: 2,
            doubt_at: Some(12),
            ..Plan::default()
        },
    );
    assert!(outcome.joins >= 12, "{outcome:?}");
    assert!(outcome.suspect_joins >= 2, "{outcome:?}");
}

#[test]
fn a_sealed_record_unlike_the_pending_one_differs_exactly_on_the_accounts_not_republished() {
    let (state, blocks) = fixture();
    let outcome = run(
        state,
        &blocks,
        Plan {
            lag: 3,
            join_every: 4,
            perturb: true,
            ..Plan::default()
        },
    );
    assert!(
        outcome.differing.values().sum::<usize>() > 0,
        "the made difference must show: {outcome:?}"
    );
}

/// The doubt of a join that comes from the entry alone: the `Suspect` frame is before the cut, so a reader that
/// ignored the entry's doubt would start trusting a state the follower does not.
#[test]
fn a_join_after_a_condemning_cause_starts_suspect_from_the_doubt_of_the_entry_alone() {
    let (state, blocks) = fixture();
    let outcome = run(
        state,
        &blocks,
        Plan {
            lag: 3,
            join_every: 4,
            condemn_at: Some(10),
            ..Plan::default()
        },
    );
    assert!(outcome.suspect_joins >= 5, "{outcome:?}");
    assert!(outcome.differing.is_empty(), "{outcome:?}");
}

/// The accounts a reader holds that are active: the full set carries no other, so an inactive record the monitor
/// kept is the same as none.
fn active(record: Option<&RiskRecord>) -> Option<RiskRecord> {
    record.filter(|record| record.active).cloned()
}

/// At N = 2 with a feed, the full set partition K writes holds exactly K's accounts, and a reader that joins
/// through it and follows the ring to the end holds what that partition's monitor holds: the same accounts with
/// the same records, and none of the other partition's, which the ring does not carry either.
#[test]
fn a_reader_joined_through_a_partitions_full_set_ends_with_that_partitions_accounts() {
    let (start, blocks) = fixture();
    for k in 0..2 {
        let partition: Partition = format!("{k}/2").parse().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ring = dir.path().join("updates.ring");
        let mut state = Risex::new(start.clone());
        let mut plugins = options(&ring).plugins().unwrap();
        plugins.options.partition = partition;
        let mut monitor = Host::start(plugins.hosted, &plugins.options, &mut state).unwrap();
        let run_id = Reader::open(&ring, RING_ID).unwrap().run_id();
        let glue = glue(SlowBook(Duration::ZERO)).with_partition(partition);
        let (mut joined, mut scratch) = (None, HashMap::new());
        let mut sealed = None;
        for (i, block) in blocks.iter().enumerate() {
            apply_pending(&mut monitor, &mut state, block, false);
            // A join needs the ring to hold the start of the block after the one sealed, as it does live: the
            // sealed state is the one before it, and this block's accounts are followed from the ring.
            if let Some((at, state_at)) = sealed.take_if(|_| i == 11) {
                glue.write_full(&ring, run_id, at, &state_at).unwrap();
                let held: BTreeSet<u32> = read_full::<RiskItem>(&full_path(&ring), RING_ID)
                    .unwrap()
                    .frames
                    .into_iter()
                    .filter_map(|frame| match frame {
                        Frame::Record(RiskItem::Record(record)) => Some(record.user),
                        _ => None,
                    })
                    .collect();
                let mut whole = Vec::new();
                rise_plugin::Plugin::<Risex>::full(
                    &mut Risk::new(1, false),
                    &state_at,
                    &rise_plugin::Keys::all(),
                    &mut whole,
                );
                let want: BTreeSet<u32> = whole
                    .iter()
                    .filter_map(RiskItem::user)
                    .filter(|&user| partition.owns(u64::from(user)))
                    .collect();
                assert!(
                    !want.is_empty() && want.len() < whole.len(),
                    "partition {k}/2"
                );
                assert_eq!(held, want, "the full set of partition {k}/2");
                joined = Some(
                    Mirror::join(&ring, RING_ID, Duration::ZERO, mirror_worker(true)).unwrap(),
                );
            }
            seal(&mut monitor, &state, block);
            if i == 10 {
                sealed = Some((block.number, state.state.clone()));
            }
            if let Some(mirror) = &mut joined {
                drain(mirror, &mut scratch);
            }
        }
        let joined = joined.unwrap();
        let users: Arc<Vec<u32>> = Arc::new(state.state.accounts().map(|(user, _)| user).collect());
        let wanted = Arc::clone(&users);
        let monitors = monitor.probe::<Risk, _>(move |worker: &RiskWorker| {
            wanted
                .iter()
                .map(|&user| (user, active(worker.shard().record(user))))
                .collect::<Vec<_>>()
        });
        let monitors: HashMap<u32, Option<RiskRecord>> = monitors.into_iter().flatten().collect();
        let mut held = 0;
        for &user in users.iter() {
            let got = active(joined.worker().shard().record(user));
            assert_eq!(got, monitors[&user], "account {user} of partition {k}/2");
            held += usize::from(got.is_some());
        }
        assert!(held > 0, "partition {k}/2 holds no account");
        monitor.finish();
    }
}
