# The Monitor's Flush Cost Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Lower the time from a shred's arrival to the verdicts of its transactions by removing two pieces of work a flush repeats for nothing: comparing every market's row after any oracle write, and recomputing every leg of an account when one leg's inputs changed.

**Architecture:** The state reports the markets bound to a written feed instead of "the oracle was written", so the publisher compares only those rows. A shard keeps each leg's contribution to its account's fold and recomputes only the legs whose inputs or market row changed; the verdicts are still produced by one function in `risk.rs`. Before either change, the monitor learns to time its stages and to stamp a verdict where the shard produces it, because today's `shred_to_detected` stops at the publisher when shards run on threads.

**Tech Stack:** Rust 1.96, the existing crates `risex-state`, `risex-views`, `risex-indexer`; no new dependency.

**Spec:** `docs/superpowers/specs/2026-11-15-liquidatable-monitor-design.md` (the monitor's contract: exact, equal to `risex_views::sweep`), and the Design section below, which is this plan's own.

## Design

### What is known (recorded, not re-measured for this plan)

- `docs/audit/2026-11-monitor-loop-cost.md` §1.3, first profile: the 54 market rows compared after a transaction that wrote to the oracle were 11.3 % of the loop (4.3 µs a transaction), `verdicts` with one `market_facts` per leg 19.9 % (7.5 µs; the busiest account has up to 53 legs). Plan 22 cut the fold (`record`) from 25.3 to 2.67 µs and batched the flush; it left these two (§"Not done": "The market rows ... were not indexed").
- Over 2,673,107 transactions 948,662 market rows were published. A flush that wrote to the oracle compares 54 rows, so nearly all comparisons find nothing.
- Live (2026-11-17, `--monitor --shards 2`): shred to applied 29 µs at the median without the monitor, `shred_to_detected` 87 µs with it; 3.4 transactions a flush.
- **A gap found while writing this plan:** `Monitor::publish_noted` records `shred_to_detected` right after `Publisher::flush` returns. With one shard (`Runner::Direct`) that includes the shard's check. With more (`Runner::Thread`) it does not: the updates are only queued, and the wake of the shard's thread and its check come after the stamp. The two-shard live figures (79 and 87 µs) are therefore "shred to published", and the one-shard figure (119 µs at the median, 831 at p99) is the only end-to-end one so far.

### The three changes

1. **Stage times and a verdict stamp at the shard** (Task 1). Without it Tasks 2 and 3 cannot be judged live: Task 3's saving is inside the shard, which the current stamp does not see with threads.
2. **Feed to markets** (Task 2). A feed write touches the markets whose index or mark feed it is, found by a scan of the oracle's markets at the write (54 entries of two ids each; no index to keep in step with rebinding, and nothing added to the snapshot). `Touched::oracle` is left for the block's time moving and for a wholesale write through `State::oracle_mut`, where every row is still compared.
3. **A leg's contribution kept by the shard** (Task 3). `risk::verdicts` is split into the part per leg and the part that sums; the shard stores the per-leg part with the version of the market row it was computed against, and a recheck recomputes a leg only when its `Leg` differs from the stored one or its market's row version moved.

### Approaches considered

- *Feed index in `Oracle`* (a map from feed to markets): rejected, it is serialized state (a snapshot revision) or a second structure to keep in step, for a scan that costs tens of nanoseconds.
- *Feed index in the publisher*: rejected, the publisher would need the feed ids in `Touched` and its own copy of the bindings.
- *Per-leg updates from the publisher* (`Update::Leg`): rejected for now, it changes the shard protocol and the rollback republish; the fold is 2.67 µs and Task 1 says whether it is worth returning to.
- *One queue message per shard per flush* instead of one per update: not in this plan. Task 1's handover figure decides whether it is the next one.

## Global Constraints

- Exactness: after every flush the shards' units equal `risex_views::sweep` of the same state. No test of equality is weakened or skipped.
- Reporting too much is allowed; reporting too little is a missed liquidation (`touched.rs`). When in doubt a write reports more.
- No snapshot change: `STATE_REVISION` and `SCHEMA_VERSION` stay.
- Speed must not regress: 15 interleaved replays against `main` (`defc17b`), criterion `reduce` `replay/all`; a regression is investigated with `/usr/bin/sample`, not accepted.
- `data/mainnet` is never written: work on a clone-on-write copy. `/Users/tudo/repo/rise/risex-contracts` and `/Users/tudo/repo/rise/risex-liquidator` are read only.
- Serena for code reads and edits, `rtk` for shell; in a worktree call `activate_project` with the worktree's path first.
- Commits: unsigned (`--no-gpg-sign`), Conventional Commits, first line at most 100 characters, no AI or Claude attribution anywhere. Never commit `.serena/project.yml` or `.serena/.gitignore`. No push, no merge, no destructive git operation.
- Files stay under 800 lines (`scripts/check-file-length.sh`); `monitor.rs` is 792: Task 1 moves the runners out before adding to it.
- Install nothing, no `sudo`. Usage: check `get_usage` and pause at 90 % of the 5-hour or the weekly window; no extra usage.
- A task that does not pay is reverted and the audit document says so with its numbers.

## Review Focus

1. A feed bound to no market, then bound by `PerpsFeedsConfigured` in the same batch as its `ValueUpdate`: the market's row is published with the new price.
2. One feed that is the index of one market and the mark feed of another: both rows are compared.
3. A rollback (`Shard` gets `Update::Reset` or records republished): no kept leg contribution from before it survives where its inputs differ.
4. A market that loses and regains its book between two rechecks of an account: the account's leg in it is recomputed, and its Cross unit follows the table's bookless count.
5. A shard that fell behind and is rebuilt (`ToShard::Batch`): the verdict stamps and stage times neither panic nor count the rebuild as a verdict's latency.

---

### Task 1: Stage times, and the verdict stamped at the shard

**Files:**
- Create: `bin/risex-indexer/src/monitor/runner.rs` (move `Outbox`, `Direct`, `ToShard`, `Worker`, `WorkerEnd`, `work`, `Runner`, `Fanout` out of `monitor.rs`, unchanged)
- Modify: `bin/risex-indexer/src/monitor.rs`, `bin/risex-indexer/src/latency.rs`, `crates/risex-views/src/publish.rs`
- Test: `bin/risex-indexer/tests/monitor_shards.rs`, `bin/risex-indexer/src/latency.rs` (unit)

**Interfaces:**
- Produces: `Histogram::merge(&mut self, other: &Histogram)`; `MonitorReport { publish: Summary, check: Summary, shred_to_verdict: Summary, market_rows_compared: u64, .. }`; `Publisher::rows_compared(&self) -> u64`.
- `publish`: the loop thread's time in `Publisher::flush` with the hand-over to the shards, the check of a direct shard excluded.
- `check`: one shard's time in `Update::Commit` with `Outbox::deliver`, per commit.
- `shred_to_verdict`: from `received` to the end of that `deliver`, recorded where the commit runs (the loop for a direct shard, the worker thread otherwise) and merged from `WorkerEnd` at `finish`. Not recorded for `ToShard::Batch`.
- `shred_to_detected` keeps its meaning and its name so old runs stay comparable; its doc comment says it ends at the publisher when shards are on threads.

- [ ] **Step 1: Move the runners to `monitor/runner.rs`** with no change of behaviour; `cargo nextest run -p risex-indexer` passes and `scripts/check-file-length.sh` shows `monitor.rs` well under 800. Commit `refactor(indexer): the monitor's runners in a file of their own`.
- [ ] **Step 2: Write the failing tests**

```rust
// latency.rs
#[test]
fn merging_two_histograms_is_recording_into_one() {
    let (mut a, mut b, mut both) = (Histogram::default(), Histogram::default(), Histogram::default());
    for us in [3, 40, 900] { a.record(Duration::from_micros(us)); both.record(Duration::from_micros(us)); }
    for us in [7, 12_000] { b.record(Duration::from_micros(us)); both.record(Duration::from_micros(us)); }
    a.merge(&b);
    assert_eq!(a.summary(), both.summary());
}

// monitor_shards.rs: two shards on threads, each held 50 ms by `shard_hold` while one transaction
// that touches one account is noted with `received = Some(Instant::now())` and flushed.
#[test]
fn a_verdict_is_stamped_when_the_shard_has_checked_not_when_it_was_queued() {
    let report = run_held(Duration::from_millis(50));
    assert!(report.shred_to_detected.p50_us < 50_000, "{report:?}");
    assert!(report.shred_to_verdict.p50_us >= 50_000, "{report:?}");
    assert_eq!(report.shred_to_verdict.count, 1);
    assert!(report.check.count >= 1 && report.publish.count == 1);
}
```

- [ ] **Step 3: Run them**: both fail to compile (`merge`, `shred_to_verdict` missing).
- [ ] **Step 4: Implement** `Histogram::merge` (bucket-wise sum, count, max), the three histograms and the counter, `Publisher::rows_compared` (incremented once per `publish_market` call from `publish_checked`). The stamps cost two `Instant::now()` per commit and one per flush.
- [ ] **Step 5: Run** `cargo nextest run -p risex-indexer -p risex-views`: pass. With one direct shard assert in an existing test that `shred_to_verdict.count == shred_to_detected.count`.
- [ ] **Step 6: Commit** `feat(indexer): the monitor times its stages and stamps a verdict at the shard`.
- [ ] **Step 7: Record the baseline** in `docs/audit/2026-11-flush-cost.md` §1, from this commit:
  - offline, the monitor harness over mainnet 27,052,810 to 27,065,178 on a copy of `data/mainnet` (the run plan 22 used; `RISEX_MONITOR_BATCH=32` and `=3`): `publish`, `check`, `market_rows_compared` against `market_rows`, rechecks;
  - live, fresh `risex-audit bootstrap`, then 1,200 s of `run --monitor --shards 1` and `--shards 2` at the same time: `shred_to_applied`, `shred_to_detected`, `shred_to_verdict`, `publish`, `check`, each p50 / p90 / p99, and the exit codes (start the runs so that `wait` gives them).
  Commit `docs(audit): the flush's stages before the cuts`.

### Task 2: A feed write reports its markets

**Files:**
- Modify: `crates/risex-state/src/oracle.rs`, `crates/risex-state/src/state.rs`, `crates/risex-state/src/reduce.rs:251-311,773`, `crates/risex-state/src/touched.rs`, `crates/risex-views/src/publish.rs`
- Test: `crates/risex-state/tests/touched.rs` (new or the existing touched test file), `crates/risex-views/tests/monitor_replay.rs`

**Interfaces:**
- Produces: `Oracle::markets_of(&self, feed: &B256) -> impl Iterator<Item = u16> + '_` (the markets whose `index_feed` or `mark_feed` is `feed`); `pub(crate) fn State::feed_event(&mut self, id: B256) -> &mut Feed` and `pub(crate) fn State::seed_feed(&mut self, id: B256) -> &mut Feed` (touch every market of `markets_of(id)`, then `Oracle::feed_event` / `Oracle::feed_mut`); `pub(crate) fn State::market_oracle_event(&mut self, market: u16) -> &mut MarketOracle` and `seed_market_oracle` (touch the market); `Publisher::row(&self, market: u16) -> Option<&MarketRow>`.
- `State::oracle_mut` stays public and still sets `Touched::oracle` (bootstrap, verify and tests replace the oracle through it). No reducer arm calls it any more.
- `Touched::oracle` doc: "The block's time moved, or the oracle was written as a whole."

- [ ] **Step 1: Write the failing tests**

```rust
// risex-state: market 3 has index feed F, market 5 has mark feed F, market 7 neither; reporting on.
#[test]
fn a_feed_write_reports_the_markets_bound_to_it_and_not_the_oracle() {
    apply(&mut state, stork_value_update(F, price));
    let touched = take(&mut state);
    assert_eq!(sorted(touched.markets), vec![3, 5]);
    assert!(!touched.oracle);
}
#[test]
fn a_feed_bound_to_no_market_reports_nothing() { /* ValueUpdate of G: markets empty, oracle false */ }
#[test]
fn every_feed_event_reports_its_markets() {
    // FallbackPriceUpdated, FeedHaltUpdated, FeedFallbackOnlyUpdated, FeedConfigured, FeedRegistered of F:
    // each gives markets {3, 5}, oracle false.
}
#[test]
fn a_new_block_time_still_reports_the_oracle() { /* begin_block(now + 1): oracle true */ }
#[test]
fn a_binding_and_its_feed_written_in_one_batch_report_the_market() {
    // Review Focus 1: PerpsFeedsConfigured(market 7, mark G, index G) then ValueUpdate(G): 7 is in markets.
}

// risex-views monitor_replay.rs, in the loop that already compares the units after every flush:
for (market, _) in state.markets() {
    assert_eq!(publisher.row(market), market_row(&state, market).as_ref(), "market {market} at {at:?}");
}
```

- [ ] **Step 2: Run them**: the state tests fail (`markets` empty, `oracle` true); the replay assertion passes already (it pins what the change must keep).
- [ ] **Step 3: Implement.** The four accessors in `state.rs`; the ten reducer sites use them (the three market arms keep their one `touch_market`, now inside the accessor); `flush` sorts and dedups `noted.markets` before the loop, since a batch names a market many times. `markets_of` carries `// shortcut: a scan of every market's two feed ids, tens of nanoseconds at 54 markets; index it if markets pass a few hundred.`
- [ ] **Step 4: Run** `cargo nextest run --workspace` and `cargo nextest run -p risex-views --run-ignored all monitor_replay monitor_batch`: pass, 0 differences.
- [ ] **Step 5: Commit** `perf(state): a feed write reports the markets bound to it`.
- [ ] **Step 6: Measure** as Task 1 Step 7 offline: `market_rows_compared` per flush and `publish`. Expected: compared rows fall from 54 per oracle-writing flush to the markets written; `market_rows` (published) unchanged to the row. If `market_rows` differs, a row went stale: stop and find it.

### Task 3: The shard keeps each leg's contribution

**Files:**
- Modify: `crates/risex-views/src/risk.rs`, `crates/risex-views/src/shard.rs`
- Test: `crates/risex-views/tests/risk.rs`, `crates/risex-views/tests/wake.rs`, `crates/risex-views/src/shard.rs` (unit)

**Interfaces:**
- Produces, in `risk.rs`:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct LegUnit { pub facts: Option<Facts>, pub isolated: Option<UnitVerdict> }`
  - `pub fn leg_unit(leg: &Leg, table: &MarketTable) -> LegUnit`: `facts` is `None` where today's loop sets `total = None`; `isolated` is what today's loop pushes for the leg, or `None` when it pushes nothing.
  - `pub fn verdicts_from(record: &RiskRecord, table: &MarketTable, units: &[LegUnit], out: &mut Vec<UnitVerdict>)`: the Cross unit from the sum of `facts` in leg order (starting `None` when the table has a bookless market, `None` once a leg has none or `LibMarginTotals::add` fails), then the `isolated` units in leg order. `units.len() == record.legs.len()`.
  - `verdicts` becomes: compute `leg_unit` for each leg, call `verdicts_from`. It stays the only arithmetic.
- Produces, in `shard.rs`: `Shard::leg_computes(&self) -> u64` (how many `leg_unit` calls the shard made).
- Shard state: `versions: Vec<u64>` (per market, raised by every `Update::Market`), `units: HashMap<u32, Vec<(u64, LegUnit)>>` parallel to the record's legs. `set_record` carries an entry over only where the old record has a leg equal (`==`) to the new one; `recheck` recomputes an entry that is missing or whose version is not its market's; `Update::Reset` clears both.

- [ ] **Step 1: Write the failing tests**

```rust
// risk.rs tests: the split changes nothing.
#[test]
fn verdicts_from_the_leg_units_are_the_verdicts() {
    // For every record and table of the existing random populations (Cross, Isolated, unknown legs, a bookless
    // market, an overflowing sum): verdicts_from(record, table, &legs.map(leg_unit)) == verdicts(record, table).
}

// shard.rs unit tests: an account with legs in markets 1, 2, 3 (one Isolated), all rows known.
#[test]
fn a_mark_move_in_one_market_recomputes_one_leg() {
    let before = shard.leg_computes();
    apply(&mut shard, [Update::Market(row(2, new_mark)), Update::Commit]);
    assert_eq!(shard.leg_computes() - before, 1);
    assert_eq!(units_of(&shard, USER), fresh_verdicts(&shard, USER));
}
#[test]
fn a_record_that_changed_one_leg_recomputes_one_leg() { /* new record, leg of market 3 differs: 1 */ }
#[test]
fn a_reset_forgets_every_kept_leg() { /* Review Focus 3: Reset, same records again: 3 computes */ }
#[test]
fn a_book_that_goes_and_comes_back_recomputes_the_leg() { /* Review Focus 4: has_book false, then true */ }

// wake.rs, in step_c_equals_step_b_and_the_verdicts_on_random_populations: after every commit, for every
// account of the shard, the tracked units equal the unhealthy ones of a fresh `verdicts(record, table)`.
```

- [ ] **Step 2: Run them**: fail to compile (`leg_unit`, `verdicts_from`, `leg_computes`).
- [ ] **Step 3: Implement** `leg_unit` and `verdicts_from` by moving the body of `verdicts`; then the shard's versions and kept units. `fresh_verdicts` in the tests calls `verdicts` on the shard's record and table through test-only accessors.
- [ ] **Step 4: Run** `cargo nextest run --workspace` and the ignored replay suites of Task 2 Step 4: pass, 0 differences.
- [ ] **Step 5: Commit** `perf(views): a shard recomputes only the legs whose inputs changed`.
- [ ] **Step 6: Measure** offline as before: `check` per commit and `leg_computes` per recheck (expected median 1), and the criterion bench `crates/risex-views/benches/monitor.rs`.

### Task 4: Proof and numbers

**Files:**
- Modify: `docs/audit/2026-11-flush-cost.md`, `docs/audit/2026-11-monitor-loop-cost.md` (one line in "Not done" pointing here)

- [ ] **Step 1: Equality.** The monitor against the full sweep over mainnet 27,052,810 to 27,065,178 (12,368 blocks) on a copy of `data/mainnet`, 247 rollbacks injected (`RISEX_ALTER_EVERY=50`), 1, 2 and 4 shards, and 2 shards with `RISEX_MONITOR_BATCH=32`: 0 differences each. `risex-audit shadow` over `recordings/replay-26946853`: end snapshot equal to `main`'s.
- [ ] **Step 2: No regression of the reducer.** 15 interleaved replays against `main` and criterion `reduce` `replay/all`, medians and minima.
- [ ] **Step 3: The stages offline**, before (Task 1 Step 7) against after, batch 32 and 3: `publish`, `check`, compared rows, leg computes, mean per transaction.
- [ ] **Step 4: Live**, fresh bootstrap, then 1,200 s at the same time: Task 1's commit and the branch head, each with `--monitor --shards 1` and `--monitor --shards 2` (four processes, or two pairs one after the other if the machine cannot hold four; say which). Report for each: exit code, errors, rollbacks, `states_equal`, `shred_to_applied`, `shred_to_detected`, `shred_to_verdict`, `publish`, `check` at p50 / p90 / p99.
- [ ] **Step 5: Verdict per task** in the document: kept or reverted, with its numbers. Targets: compared rows per oracle-writing flush at most the markets written (not 54); leg computes per recheck 1 at the median; `publish` and `check` each lower offline; live `shred_to_verdict` lower at the median than the baseline's with the same shard count, and not higher at p99 beyond what the two controls differ by. State what the handover (`shred_to_verdict` minus `shred_to_detected` minus `check`) is: it decides whether one message per shard per flush is the next plan.
- [ ] **Step 6: Checks.** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, `cargo test --workspace --doc`, `cargo bench --workspace --no-run`, `typos`, `scripts/check-file-length.sh`, `scripts/check-commits.sh main..HEAD`.
- [ ] **Step 7: Commit** `docs(audit): the flush's cost after the feed index and the kept legs`. No push, no merge.
