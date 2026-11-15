# Liquidatable Monitor Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep the set of liquidatable accounts current as each pending transaction is applied, exactly equal to the full sweep, at a cost that follows what changed and that spreads over cores.

**Architecture:** The reducer reports which accounts and markets each transaction touched. A publisher on the follow loop folds each touched account once into a risk record (its inputs to the margin fold without the market-wide values) and publishes changed market rows. Shards, which own accounts by user id and never read the state, turn records and market rows into verdicts with the existing margin functions, first by re-checking a moved market's holders (step B), then by waking only accounts whose safety budget is used up (step C). One shard is a direct call on the loop; several are threads. Changes go to an in-process consumer through a bounded queue.

**Tech Stack:** Rust 1.96 (edition 2024), `risex-state`, `risex-views`, `risex-order`, the `risex-indexer` binary; `criterion` for benchmarks. No new dependency (shard threads use `std::thread` and the bounded channel the log writer already uses).

**Spec:** `docs/superpowers/specs/2026-11-15-liquidatable-monitor-design.md`. Read it whole; this plan argues from it.

**Depends on:** plan 19 (`2026-11-15-risex-indexer-19-refactor.md`) being merged: it gives the reducer's large arms their own methods, moves `Reducer` to `reducer.rs` and the drive loop to `drive.rs`, adds the replay fixture under `fixtures/replay/` and the `reduce` benchmark this plan measures against. Names below are the ones after plan 19; if a name differs, find the symbol, do not recreate it. This is plan 20; the query API moves to plan 21 and is independent of it.

## Global Constraints

- **Exact.** The monitor's units and verdicts equal the full pass (`risex_views::sweep`) on the same state: unhealthy units from `unhealthy`, unknown units as an account whose `cross_health` is `None` or an Isolated leg whose `unknown` is set. 0 differences everywhere the plan compares them.
- **One arithmetic.** A shard computes verdicts only by `risex_state::margin::{market_facts, balances, isolated, health}`. No formula is written a second time.
- **The reducer's results do not change.** `STATE_REVISION` and `SCHEMA_VERSION` stay; the end snapshot of the 1,000-block replay is identical to `main`'s; the reporting lists are not part of the encoded state.
- **Reporting off costs nothing.** With reporting off, the `reduce` benchmark and 15 interleaved replays against `main` are unchanged beyond noise. With it on, the cost is measured and stated (target under 3 % of the reducer's time).
- **The loop never waits** for a shard or a consumer, and nothing it does per transaction grows with the number of accounts.
- **A missed trigger is the failure.** Over-reporting a touched account or market is allowed. Any path found where state that the fold reads changes without a report stops the plan until it is fixed and has a test.
- Install nothing (no `cargo install`, no brew, no `sudo`). `cargo test --workspace` passes; `cargo clippy --workspace --all-targets -- -D warnings` is clean; CI's commands (plan 19) pass locally where the tool exists.
- Data: `/Users/tudo/repo/rise/risex-indexer/data/mainnet` is never written; work on a copy. `/Users/tudo/repo/rise/risex-liquidator` and `/Users/tudo/repo/rise/risex-contracts` are read only.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged.

## Review Focus

1. **A taken level.** The take event names no maker, yet every maker resting at the taken levels gets a pending fill that changes its projected position. Each of them must be in the touched accounts; and so must any maker whose order a settlement finalizes or whose resting size a take or a cancel changes without an event naming it.
2. **Inputs that are market-wide but live inside a record:** the market's maximum leverage (the effective leverage of a position with none set), the book's grid, a book appearing. A change re-folds every account active in that market; a book disappearing is one market row, not 25,000 unknown changes.
3. **Time.** A feed going stale at a block's time removes a market's mark with no event; the mark coming back restores it. Both must reach the shards, at a transaction of a new block and at a seal of a block without logs.
4. **Order and loss between the loop and a shard thread.** Updates arrive in the loop's order; a shard that falls behind is reset and sent its accounts again, and what it reports afterwards equals a fresh start. A rollback re-publishes what the block touched and the shards equal a fresh start from the restored state.
5. **Step C must never leave asleep an account that crossed the line:** rounding of each term, a mark moving up and back (the running total counts absolute moves), a unit with a zero sensitivity in a market, a slack of zero, a market whose mark disappears.

---

### Task 1: The reducer reports what it touched

**Files:** `crates/risex-state/src/{state.rs,reduce.rs,book.rs,book/}`, tests in `crates/risex-state/tests/touched.rs`.

**Interfaces:**

```rust
/// What one transaction may have changed that an account's margin fold reads.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Touched {
    /// Users with any per-account input changed, in any market. May repeat.
    pub users: Vec<u32>,
    /// Markets with a market-wide input changed: prices' inputs, accumulated funding, the maintenance
    /// factor, the maximum leverage, the book appearing, disappearing or changing grid. May repeat.
    pub markets: Vec<u16>,
    /// A feed or an oracle field was written (a feed names no market: the caller compares marks).
    pub oracle: bool,
}
impl State {
    pub fn report_touched(&mut self, on: bool);   // off by default; not encoded in a snapshot
    pub fn take_touched(&mut self) -> Touched;    // drains; empty when off
}
```

The lists are filled where the fields are written, not per event kind. Positions are written directly in several places of the reducer today: give them one private setter that reports, and route every write through it (a move, then the report). Likewise for balances, gaps, the isolated-unknown set, and the book's mutations (rest, cancel, take, settle, finalize), which report the order's owner. A `Clone`/`clone_from` of a state carries the flag and drops nothing silently: decide and test what a rollback's copy does to pending's flag and lists (the copy must leave reporting on if pending had it on).

- [ ] **Step 1: Failing tests,** one per way an input changes, each applying a fixture transaction and asserting the touched users and markets: a deposit and a withdrawal; a resting order placed, cancelled, and replaced; a take that crosses two levels with three makers (`all three makers and the taker are touched`, Review Focus 1); a maker chunk settled; a position opened, flipped, closed; leverage and margin mode set; a gaps update; funding accrued (`SnapshotPremiumIndex` and the dividend-yield event); an oracle update and a feed update (`oracle` is true); a market opened; its maintenance factor and maximum leverage changed; a book dropped by a book error. Then: `nothing_is_reported_when_off`; `the_lists_are_not_in_a_snapshot` (encode equal with reporting on and off); `a_rollback_copy_keeps_reporting_on`.
- [ ] **Step 2:** Run them; they fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `reduce` benchmark and 15 interleaved replays with reporting off against `main`: unchanged. With reporting on (drained per transaction): record the cost. End snapshot identical to `main`'s. **Commit** (`feat(state): report the accounts and markets a transaction touched`).

### Task 2: Risk records and the market table

**Files:** create `crates/risex-views/src/risk.rs`; modify `crates/risex-views/src/{lib.rs,account.rs}` (the fold's gathering is shared with the record, not copied); tests `crates/risex-views/tests/risk.rs`; bench `crates/risex-views/benches/risk.rs`.

**Interfaces:**

```rust
/// `risex_state::margin::MarketInput` without the three market-wide fields.
pub struct LegInput { pub position: Position, pub pnl: I256, pub buy: U256, pub sell: U256,
    pub order_notional: U256, pub gaps: Gaps }
pub struct Leg { pub market: u16, pub input: Result<LegInput, Unknown> }
pub struct RiskRecord { pub user: u32, pub address: Address, pub stored: Option<I256>, pub legs: Vec<Leg> }

pub struct MarketRow { pub market: u16, pub mark: Option<U256>, pub accumulated_funding: i128,
    pub maintenance_margin_factor: U256, pub has_book: bool }
pub struct MarketTable(/* by market id */);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict { Healthy, Liquidatable, Closeout, Unknown }
/// `(None, ..)` is the Cross unit, `(Some(market), ..)` an Isolated position. Balance and margin are
/// `None` for `Unknown`.
pub struct UnitVerdict { pub market: Option<u16>, pub verdict: Verdict, pub balance: Option<I256>, pub margin: Option<U256> }

/// The record of `user`: its active markets as the sweep defines them, each leg gathered as `fold_with` does.
pub fn record(state: &State, user: u32) -> RiskRecord;
/// The verdicts of a record against a table, by the margin functions the views use.
pub fn verdicts(record: &RiskRecord, table: &MarketTable, out: &mut Vec<UnitVerdict>);
pub fn market_row(state: &State, market: u16) -> MarketRow;
```

`fold_with` and `record` gather a leg through one shared function; the view's `Unknown::NoMark` moves to where the mark is joined (a leg with no mark in the table is unknown, and so is the account's Cross unit, as today).

- [ ] **Step 1: Failing tests.** `a_record_reproduces_the_view` on the fixture snapshot: for every account the sweep returns, `verdicts(record(state, user), table)` equals the view's `cross_health` and each leg's `isolated_health`, and unknown where the view is unknown, and the balances and margins equal (the design's "a record reproduces the fold"). The same on states with the largest market's mark moved by -20 %, -10 %, -5 %, +10 % (change the table's row, not the state, and compare with the sweep of a state whose mark was moved the same way). `a_leg_without_a_mark_makes_the_cross_unit_unknown`; `an_account_with_no_leg_and_a_negative_balance_is_closeout`; `a_market_without_a_book_is_a_row_not_a_leg_of_everyone` (with `has_book` false every Cross unit is unknown).
- [ ] **Step 2:** Run them; they fail.
- [ ] **Step 3:** Implement. Find first where today's 31 µs of `account_view` goes (the 256-slot probe in every market, the copy of each active book for the projection) and remove it from `record`: the account's markets with orders come from the book's per-user index, and one maker's pending chunks without projecting the whole book. If that needs a cache on the book that the reducer maintains, it is not part of the encoded state and Task 1's constraints hold for it.
- [ ] **Step 4: Benchmark** `record` for 1,000 accounts drawn from those with a leg (target about 1 µs median; state the number reached and what limits it), and `verdicts` per record. Tests, clippy. **Commit** (`feat(views): an account's risk record and its verdicts from a market table`).

### Task 3: The publisher and one shard (step B)

**Files:** create `crates/risex-views/src/{publish.rs,shard.rs}`; tests `crates/risex-views/tests/{monitor.rs,monitor_replay.rs}`; bench `crates/risex-views/benches/monitor.rs`.

**Interfaces:**

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct At { pub block: u64, pub tx: u32 }

pub enum Update {
    Record(RiskRecord),          // to the record's shard
    Market(MarketRow),           // to every shard
    Suspect(At),                 // a reducer error on the pending side; to every shard
    Settled,                     // the doubt is over (after a rollback's re-publish); to every shard
    Reset,                       // forget everything; a full publish follows
}
pub fn shard_of(user: u32, shards: usize) -> usize;

pub struct Publisher { /* marks last published; what was published since the last seal */ }
impl Publisher {
    pub fn new(shards: usize) -> Self;
    /// Everything: `Reset`, every market row, every account with anything at stake.
    pub fn start(&mut self, state: &State, emit: &mut dyn FnMut(Option<usize>, Update));
    /// After one pending transaction: drains `state.take_touched()`.
    pub fn after_tx(&mut self, state: &mut State, errors: bool, at: At, emit: &mut dyn FnMut(Option<usize>, Update));
    /// The pending state's time moved without a transaction (a seal of a block without logs).
    pub fn time_moved(&mut self, state: &State, emit: &mut dyn FnMut(Option<usize>, Update));
    pub fn sealed(&mut self);
    /// Pending was replaced by sealed: publish again what was published since the last seal, then `Settled`.
    pub fn rolled_back(&mut self, state: &State, emit: &mut dyn FnMut(Option<usize>, Update));
}

pub struct Change { pub user: u32, pub address: Address, pub market: Option<u16>, pub verdict: Verdict,
    pub balance: Option<I256>, pub margin: Option<U256> }
pub struct Shard { /* records, table, per-market holders, verdicts of units not healthy, markets without a book */ }
impl Shard {
    pub fn new() -> Self;
    /// Applies one update; pushes a `Change` for every unit whose verdict changed (to `Healthy` included).
    pub fn apply(&mut self, update: Update, changes: &mut Vec<Change>);
    /// Units not healthy now, unknown included, in `(user, market)` order.
    pub fn units(&self) -> Vec<(u32, Option<u16>, Verdict)>;
    pub fn bookless(&self) -> Vec<u16>;
    pub fn suspect(&self) -> Option<At>;
}
```

`emit(None, ..)` means every shard. `after_tx`: fold and emit each touched user once; for each touched market emit its row if it differs from the last one published; if `oracle` is set or the block changed, compare every market's row with the last published and emit the differences; for a market whose maximum leverage or grid changed or whose book appeared, re-fold every account active in it (one scan of that market's positions and orders: a rare event) (Review Focus 2). A book disappearing is its row with `has_book` false; while a shard has any such market every Cross unit of it is unknown, reported once through `bookless`, not unit by unit.

- [ ] **Step 1: Failing tests** (`monitor.rs`, small states): `a_touched_account_is_rechecked`; `a_moved_mark_rechecks_only_that_markets_holders` (count the re-checks); `a_verdict_change_is_reported_once_each_way`; `a_stale_feed_at_a_new_block_makes_units_unknown_and_back` and the same at a seal without logs (Review Focus 3); `a_maximum_leverage_change_refolds_the_markets_holders`; `a_dropped_book_is_one_market_not_every_unit`; `a_reducer_error_marks_suspect_until_settled`; `a_rollback_republishes_what_the_block_touched_and_equals_a_fresh_start` (Review Focus 4); `a_fresh_start_equals_the_maintained_shard`.
- [ ] **Step 2: The replay proof as a test** (`monitor_replay.rs`, on `fixtures/replay/`): apply the fixture's blocks with reporting on, a publisher and one shard; after **every transaction** compare `shard.units()` with the units of `sweep(state)`. Then the same with synthetic oracle transactions inserted every 10 blocks that move the largest market's mark by -5 %, -10 %, -20 %, then +10 % back (build them with the reducer's own test helpers for oracle events), so that units cross the line both ways; assert that at least 100 units became unhealthy at some point, so the test cannot pass vacuously. 0 differences.
- [ ] **Step 3:** Run them; they fail. Implement.
- [ ] **Step 4: Benchmark** on the fixture's snapshot and on the same state with accounts multiplied by 4 and 16 (copies under new user ids with the same positions and collateral): one transaction touching one account; a mark move in the largest market, in a median market and in the smallest; every market's mark moving in one transaction; a full `start`. Beside them the full pass (`sweep` + `unhealthy`) on the same states.
- [ ] **Step 5:** Tests, clippy. **Commit** (`feat(views): keep the liquidatable accounts current from records and market rows`).

### Task 4: In the follow loop

**Files:** `bin/risex-indexer/src/{reducer.rs,drive.rs,run.rs,main.rs,latency.rs}`, create `bin/risex-indexer/src/monitor.rs`; `crates/risex-order/src/orderer.rs` (a transaction carries the receive time of its shred); tests `bin/risex-indexer/tests/monitor.rs`.

`risex-indexer run --monitor [--shards N] [--monitor-queue 1024] [--monitor-out <file>]`. With `--monitor` the pending reducer has reporting on and owns a `Publisher`; after each pending transaction it publishes, the shard (one, called directly, in this task) produces changes, and the loop pushes a message to the consumer's bounded queue without waiting: `Changes { at, received: Instant, changes }` or `Full { at, units }`. A push that finds the queue full sets a flag; the next push that succeeds is a `Full` (design 5.4). The built-in consumer is a thread that writes one JSON line per change to `--monitor-out` and counts them: it stands where the keeper will. New latency stages: `detect` (publish plus shard, per transaction) and `shred_to_detected` (receive to the push). The run's report gains the monitor's counters (records published, market rows, re-checks, changes, queue overflows, rollbacks re-published, suspect periods).

- [ ] **Step 1: Failing tests** with the run tests' fake stream: `changes_reach_the_consumer_with_their_position`; `a_full_queue_does_not_stop_the_loop_and_the_next_message_is_the_full_set` (a consumer held shut; the run still applies every block, pending equals sealed); `a_rollback_is_followed_by_units_equal_to_a_fresh_start`; `a_pending_error_is_reported_suspect_and_cleared_at_the_seal`; `without_the_flag_nothing_changes` (the report and the state equal a run without `--monitor`).
- [ ] **Step 2:** Run them; they fail. Implement.
- [ ] **Step 3:** Tests, clippy. **Commit** (`feat(indexer): run the liquidatable monitor on the pending state`).

### Task 5: Several shards on threads

**Files:** `bin/risex-indexer/src/monitor.rs`, `crates/risex-views/src/shard.rs` (nothing new in the logic), tests in both crates, the `monitor` bench.

With `--shards N` above 1, each shard is a thread fed by its own bounded queue of updates; `Publisher::start` folds accounts on scoped threads over the cores. The loop pushes without waiting; a shard whose queue is full is marked behind, and when its queue has room again it is sent `Reset` and its accounts and the market table again (Review Focus 4). Each shard pushes its changes to the consumer itself, with its shard number.

- [ ] **Step 1: Failing tests.** `one_four_and_sixteen_shards_give_the_same_units` on the replay of Task 3 with the perturbed marks, compared after every block (join the shards at each block boundary in the test); `a_shard_that_fell_behind_is_reset_and_equals_a_fresh_start`; `updates_reach_a_shard_in_order` (a record then a market row that only together flip a verdict); `the_loop_does_not_wait_for_a_stopped_shard`.
- [ ] **Step 2:** Run them; they fail. Implement.
- [ ] **Step 3: Width benchmark:** the 16x state, a mark move in the largest market and every market's mark moving, on 1, 2, 4 and 8 shard threads: time until every shard has finished, and what the loop paid. State the crossover against one shard called directly (the queue hand-over costs 9 to 25 µs in this codebase).
- [ ] **Step 4:** Tests, clippy. **Commit** (`feat(indexer): shard the monitor over threads`).

### Task 6: Wake-up thresholds (step C)

**Files:** `crates/risex-views/src/shard.rs` (a `wake` module if it reads better), tests `crates/risex-views/tests/wake.rs`, the `monitor` bench.

Inside a shard, for healthy units only (design 5.3). Sensitivity of a Cross unit to market `m`: `|size_m| + ceil(skew_m * WAD / factor_m)`, in the units of the fold, taken from the leg's input (an Isolated leg contributes zero to the Cross unit); of an Isolated unit: `|size| + ceil(|size| * WAD / factor)` in its own market. Slack: balance minus margin. Allowed move in market `m`: `(slack - legs) / (legs * sensitivity_m)` rounded down, where `legs` is the number of markets with a non-zero sensitivity and the subtraction covers one unit of rounding per term; a zero sensitivity registers nothing; a slack that leaves no allowed move registers a threshold equal to the current total, so any move wakes the unit. Each market has a running total of `|mark_new - mark_old|` and a min-heap of `(threshold, unit, epoch)`; a unit's epoch rises at every exact check, and a popped entry with an old epoch is skipped. A market row with a moved mark: add to the total, pop and re-check every entry at or below it, plus every unit of the market that is not healthy now. Any other change of a row (funding, the factor, the mark appearing or disappearing, the book flag) re-checks all the market's holders as in step B. The switch between B and C is a field of the shard, so both can be run and compared.

- [ ] **Step 1: Failing tests.** A property test (the workspace's existing generator crate if it has one, otherwise a seeded loop of at least 10,000 cases written by hand): random records with one to six legs, random factors, a random walk of marks of 200 steps including moves up and back and marks disappearing; after every step the units under C equal the units under B and equal `verdicts` of every record. Then the cases of Review Focus 5 by name: `a_move_up_and_back_still_wakes` (the total counts absolute moves); `a_zero_sensitivity_leg_registers_nothing`; `a_zero_slack_unit_wakes_on_any_move`; `rounding_cannot_hide_a_crossing` (a unit placed one unit above its margin); `an_unhealthy_unit_is_always_rechecked`; `a_stale_entry_is_skipped`. And the replay proof of Task 3 with thresholds on: 0 differences after every transaction.
- [ ] **Step 2:** Run them; they fail. Implement.
- [ ] **Step 3: Benchmark** B against C on the 1x, 4x and 16x states: the same mark moves as Task 3, and a sequence of 1,000 small moves (the real case: marks tick every block), counting units woken. Keep C as the default only if it is faster on the sequence at 1x and at 16x and the equality holds; otherwise leave it off, keep the code only if it is the faster one at 16x, and say which.
- [ ] **Step 4:** Tests, clippy. **Commit** (`feat(views): wake only the accounts a mark move can have crossed`).

### Task 7: Mainnet proof and the comparison

Results to `docs/audit/2026-11-liquidatable-monitor.md`. Stop every process you start.

- [ ] **Step 1: Equality on the log.** A `risex-audit monitor --log <copy> --from --to [--shards N] [--perturb]` command (or an ignored test with the directory in an environment variable, whichever is smaller) replays the state ranges of a copy of `data/mainnet` with the monitor on and compares with the sweep after every block: 0 differences, for 1 and 4 shards, with thresholds on. Report blocks, transactions, records published, re-checks, units that changed verdict, the most accounts touched by one transaction, and the most woken by one mark move.
- [ ] **Step 2: Cost on the reducer.** The 15 interleaved replays against `main` with reporting off, and the replay with the monitor on: time per transaction for reducer, publish and shard.
- [ ] **Step 3: Live.** Measure the link first. A 20-minute `risex-indexer run --monitor` against a control without it in the same hour: the latency table with `detect` and `shred_to_detected`, exit 0, pending equal to sealed, the monitor's counters, queue overflows 0. At the end of the run, the shard's units equal the sweep of the run's end snapshot.
- [ ] **Step 4: Against the keeper.** Rerun the scratch comparison of 2026-11-15 (`/private/tmp/claude-501/-Users-tudo-repo-rise-risex-indexer/823868cd-0e84-4e41-8e65-297cf321d1a8/scratchpad/detect-bench`, if it still exists; otherwise quote its recorded figures: 1.2 ms, 5.0 ms and 19.5 ms at 1x, 4x, 16x) beside this plan's figures for the same state and the same price change. State both sides' numbers without rounding in either's favour, and what each side's figure leaves out.
- [ ] **Step 5:** Write the results document (the touched lists and their cost; records; step B; shards and width; step C and whether it was kept; equality on mainnet; live; against the keeper; not covered; reproduce). Update the design's sections 7 and 10 with what was measured. **Commit.**

## Not in this plan

- The keeper's integration (its executor and transaction sender, in another repository), and a leader or shard assignment between keeper replicas.
- A shard on another machine: the update and change types are plain data so that it can be added; no transport is built.
- An undo log or a structure-sharing state to remove the whole-state copy on rollback and snapshot.
- A sealed-side monitor, an API endpoint for the current set, liquidation prices for display.
- Parallel application of transactions.
