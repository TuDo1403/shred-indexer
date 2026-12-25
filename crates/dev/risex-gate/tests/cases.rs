//! The gate's cases run, two of them end in a state known from elsewhere, and the allocation counter is
//! repeatable.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{collections::BTreeMap, path::Path, process::Command};

use rise_feed::Step;
use risex_gate::{
    CASES, DelistExtract, DriftExtract, FeedReplay, FundingExtract, HostPass, LimitsExtract,
    MonitorReplay, Reduce, RulesExtract, StaleExtract,
};
use risex_risk::Verdict;

#[test]
fn every_case_runs_to_completion() {
    assert_eq!(CASES.len(), 19);
    for case in CASES {
        let mut data = (case.setup)();
        (case.run)(&mut *data);
    }
}

#[test]
fn reduce_all_ends_in_the_recorded_end_state() {
    let mut reduce = Reduce::all();
    reduce.run();
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/replay"
    ));
    let recorded = zstd::decode_all(&std::fs::read(dir.join("end.snap.zst")).unwrap()[..]).unwrap();
    let (_, recorded) = rise_store::decode_compatible::<risex_state::state::State>(
        &recorded,
        &risex_state::reducer_version(),
    )
    .unwrap();
    assert!(
        reduce.state == recorded,
        "reduce_all no longer ends in fixtures/replay/end.snap.zst"
    );
}

#[test]
fn the_oracle_case_has_oracle_transactions_and_fewer_than_all() {
    let (oracle, all) = (Reduce::oracle(), Reduce::all());
    assert!(
        oracle.txs() > 0,
        "no oracle-only transactions in the fixture"
    );
    assert!(oracle.txs() < all.txs());
}

#[test]
fn monitor_replay_ends_with_the_units_of_the_full_pass() {
    let mut replay = MonitorReplay::new();
    replay.run();
    let mut got: Vec<_> = replay
        .shard
        .units()
        .into_iter()
        .filter(|(_, _, verdict)| matches!(verdict, Verdict::Liquidatable | Verdict::Closeout))
        .collect();
    got.sort_unstable_by_key(|unit| (unit.0, unit.1));
    assert_eq!(got, risex_testkit::reference_units(&replay.state, false));
}

/// `decode_block` is counted for decoding the logs of the fixture's largest block: they are mostly the contracts'
/// own events, which decode, and the case's `run` would not notice one that stopped (it drops the result).
#[test]
fn decode_block_decodes_the_logs_it_is_counted_for() {
    let case = CASES
        .iter()
        .find(|case| case.name == "decode_block")
        .unwrap();
    let logs = (case.setup)()
        .downcast::<Vec<alloy::primitives::Log>>()
        .unwrap();
    let decoded = logs
        .iter()
        .filter(|log| risex_abi::decode(log).is_ok())
        .count();
    assert!(
        !logs.is_empty() && decoded * 2 > logs.len(),
        "{decoded} of {} logs decode",
        logs.len()
    );
}

/// The feed's two cases: what the writer's pass leaves in the ring is, read back by a mirror, the units the
/// shard it fed alongside ended with, and what the other case reads is the same ring.
#[test]
fn feed_write_leaves_a_ring_that_a_mirror_reads_back_to_the_same_units() {
    let mut replay = FeedReplay::new();
    replay.run();
    let mut mirror = replay.mirror();
    let mut frames = 0u64;
    while !matches!(mirror.step().unwrap(), Step::Idle) {
        frames += 1;
    }
    assert!(frames > 1_000, "{frames} frames: the pass wrote little");
    assert_eq!(mirror.worker().shard().units(), replay.shard.units());
}

#[test]
fn the_feed_write_ring_file_is_removed_with_the_case() {
    let path = {
        let replay = FeedReplay::new();
        let path = replay.path().to_owned();
        assert!(path.exists());
        path
    };
    assert!(!path.exists());
}

/// The funding case notes a settlement of every market and extracts one record for each, every round: it does the
/// work it is counted for.
#[test]
fn the_funding_case_extracts_a_record_for_every_market() {
    let mut case = FundingExtract::new();
    let markets = risex_testkit::replay_state().markets().count();
    assert!(markets > 2, "the fixture has markets");
    assert_eq!(case.round(), markets);
    assert_eq!(case.round(), markets);
}

/// The staleness case notes an update of every feed a market reads and extracts one record for each, every round.
#[test]
fn the_stale_case_extracts_a_record_for_every_feed_a_market_reads() {
    let mut case = StaleExtract::new();
    let state = risex_testkit::replay_state();
    let mut feeds: Vec<_> = state
        .markets()
        .filter_map(|(market, _)| state.oracle().market(market))
        .flat_map(|m| [m.index_feed, m.mark_feed])
        .flatten()
        .collect();
    feeds.sort_unstable();
    feeds.dedup();
    assert!(feeds.len() > 2, "the fixture has feeds");
    assert_eq!(case.round(), feeds.len());
    assert_eq!(case.round(), feeds.len());
}

/// The drift case moves the time and extracts one record for every market, every round, and some have prices.
#[test]
fn the_drift_case_extracts_a_record_for_every_market() {
    let mut case = DriftExtract::new();
    let markets = risex_testkit::replay_state().markets().count();
    assert!(markets > 2, "the fixture has markets");
    assert_eq!(case.round(), markets);
    assert_eq!(case.round(), markets);
}

/// The delist case notes a transaction with two logs for every market and none of them is a delisting: it extracts
/// nothing, every round, which is the case it is counted for.
#[test]
fn the_delist_case_notes_every_log_and_extracts_nothing() {
    let mut case = DelistExtract::new();
    let markets = risex_testkit::replay_state().markets().count();
    assert!(markets > 2, "the fixture has markets");
    assert_eq!(case.logs(), 2 * markets);
    assert_eq!(case.round(), 0);
    assert_eq!(case.round(), 0);
}

/// The limits case sums the manager's balances and derives the TVL of the global bucket every round, and the fixture's
/// start state holds both and has not moved: it says nothing, which is the case it is counted for.
#[test]
fn the_limits_case_sums_a_tvl_and_extracts_nothing() {
    let mut case = LimitsExtract::new();
    assert!(case.tvl().is_some_and(|tvl| !tvl.is_zero()));
    assert_eq!(case.round(), 0);
    assert_eq!(case.round(), 0);
}

/// The rules case asks about two accounts whose spot amounts the state knows, one with a pending fill and a lock, and
/// nothing is broken: it says nothing, which is the case it is counted for.
#[test]
fn the_rules_case_works_out_two_accounts_spot_amounts_and_extracts_nothing() {
    let mut case = RulesExtract::new();
    let spot = case.state().spot().unwrap();
    for (user, busy) in RulesExtract::USERS.into_iter().zip([true, false]) {
        let amounts = spot.amounts(user).unwrap();
        assert_eq!(amounts.len(), 3);
        assert!(amounts.values().all(|of| of.available.is_positive()));
        assert_eq!(amounts.values().any(|of| of.balance != of.stored), busy);
        assert_eq!(amounts.values().any(|of| !of.locked.is_zero()), busy);
    }
    assert_eq!(case.round(), 0);
    assert_eq!(case.round(), 0);
}

/// The host case runs the fixture through risk (a direct call) and the five other plugins (a worker thread each) and
/// loses nothing: it ends in the state `reduce_all` ends in, with every thread whole and every frame taken.
#[test]
fn the_host_case_ends_in_the_end_state_with_every_thread_whole() {
    let mut pass = HostPass::new();
    pass.run();
    let report = pass.report.as_ref().unwrap();
    assert_eq!((report.panicked, report.shards_dead), (0, 0), "{report:?}");
    assert_eq!((report.shard_overflows, report.queue_overflows), (0, 0));
    assert_eq!(report.plugins.len(), 6);
    assert!(report.flushes > 100, "{} flushes", report.flushes);
    let mut reduce = Reduce::all();
    reduce.run();
    assert!(
        pass.state() == &reduce.state,
        "the host case's state differs from reduce_all's"
    );
}

/// One line per case from one run of the counting binary: `(allocs, bytes)` by name.
fn count() -> BTreeMap<String, (u64, u64)> {
    let out = Command::new(env!("CARGO_BIN_EXE_alloc-count"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            (
                row["name"].as_str().unwrap().to_owned(),
                (
                    row["allocs"].as_u64().unwrap(),
                    row["bytes"].as_u64().unwrap(),
                ),
            )
        })
        .collect()
}

/// The gate's thresholds: a case is stable (its allocations are those of the code alone) unless the file says
/// `allocs_stable: false`, because it iterates a hash map seeded at random. Returns the stable case names and
/// the widest slack of the others, in percent.
fn thresholds() -> (Vec<String>, f64) {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/gate-thresholds.json"
    );
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let listed = |name: &str| {
        json["cases"]
            .get(name)
            .and_then(|c| c["allocs_stable"].as_bool())
    };
    let stable = CASES
        .iter()
        .map(|case| case.name)
        .filter(|name| listed(name) != Some(false))
        .map(str::to_owned)
        .collect();
    let slack = json["cases"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(|c| c["allocs_slack_pct"].as_f64())
        .fold(0.0, f64::max);
    (stable, slack)
}

/// The instruction bench names each case in its `#[bench::<name>(args = ("<name>"))]` line (a Linux-only file this
/// test cannot build): every case once, with its own name as the argument, so no reordering of `CASES` moves an
/// instruction count to another case.
#[test]
fn the_instruction_bench_names_every_case_once() {
    let source = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/benches/instructions.rs"
    ))
    .unwrap();
    let mut named: Vec<&str> = source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("#[bench::"))
        .map(|rest| {
            let (id, args) = rest.split_once("(args = (\"").unwrap();
            assert_eq!(
                args.split('"').next().unwrap(),
                id,
                "the argument is the case's name"
            );
            id
        })
        .collect();
    let mut cases: Vec<&str> = CASES.iter().map(|case| case.name).collect();
    named.sort_unstable();
    cases.sort_unstable();
    assert_eq!(named, cases);
}

#[test]
fn the_allocation_counter_sees_the_clone_and_two_runs_agree() {
    let (first, second) = (count(), count());
    let (stable, slack) = thresholds();
    let mut names: Vec<_> = CASES.iter().map(|case| case.name).collect();
    names.sort_unstable();
    assert_eq!(first.keys().map(String::as_str).collect::<Vec<_>>(), names);
    assert!(first["state_clone"].0 > 0);
    // The ring's writer allocates nothing: its pass allocates what `monitor_replay`'s does, bar the hash-seed noise.
    let (written, replayed) = (first["feed_write"].0, first["monitor_replay"].0);
    assert!(
        written.abs_diff(replayed) * 1000 <= replayed,
        "{written} against {replayed}"
    );
    // A plugin's extract does not allocate in steady state, and a pass is a thousand of them.
    assert_eq!(first["funding_extract"].0, 0);
    assert_eq!(first["stale_extract"].0, 0);
    assert_eq!(first["drift_extract"].0, 0);
    assert_eq!(first["delist_extract"].0, 0);
    assert_eq!(first["limits_extract"].0, 0);
    // Only the map of an account's spot amounts, one node for each of the two accounts asked about.
    assert_eq!(first["rules_extract"].0, 2 * 1000);
    for (name, counts) in &first {
        let other = second[name];
        if stable.contains(name) {
            assert_eq!(*counts, other, "{name}: allocations differ between runs");
        } else {
            let (a, b) = (counts.0, other.0);
            // The widest `allocs_slack_pct` of `scripts/gate-thresholds.json` (`sweep`).
            #[allow(clippy::cast_precision_loss)]
            let within = a.abs_diff(b) as f64 * 100.0 <= a as f64 * slack;
            assert!(within, "{name}: {a} against {b} allocations");
        }
    }
}
