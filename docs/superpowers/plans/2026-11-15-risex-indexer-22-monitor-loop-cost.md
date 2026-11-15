# Monitor Loop Cost Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the liquidatable monitor cheap enough per transaction that the follow loop with `--monitor` is indistinguishable from the loop without it, so that it can be switched on.

**Architecture:** Plan 20's monitor is exact but re-folds every touched account from scratch: on mainnet blocks that is 47 µs per transaction at the median, against under 1 µs without it, because the accounts touched are mostly market makers whose fold walks the book's pending fills and every resting order. This plan measures where that time goes, then makes one account's fold independent of how many orders and pending fills it has (a per-maker view of pending fills, and running per-account totals of what its orders add to the fold), and only if that is not enough, folds each touched account once per batch of transactions. Nothing about what the monitor reports changes.

**Tech Stack:** Rust 1.96 (edition 2024), `risex-state`, `risex-views`, the `risex-indexer` binary, `criterion`. No new dependency.

**Spec:** `docs/superpowers/specs/2026-11-15-liquidatable-monitor-design.md` (its goals "nothing on the loop grows with accounts" and "no cost to the live path", and section 8's target of about 1 µs for one account's fold) and the results of plan 20, `docs/audit/2026-11-liquidatable-monitor.md` (sections 2, 5, 6 and the unfixed review finding of section 8).

**Depends on:** plan 20's branch (`tudo/monitor-7bc227`), on which this branch is cut. If `main` has moved (it gained three CI-only commits), merge `main` into the working branch first; do not rebase.

## Global Constraints

- **Still exact.** Every equality of plan 20 holds on the final code: the monitor's units and verdicts equal `risex_views::sweep` after every transaction of the fixture and after every block of the mainnet ranges, 1 and 4 shards, thresholds on and off. 0 differences. Never weaken a comparison.
- **The reducer's results do not change.** `STATE_REVISION` and `SCHEMA_VERSION` stay. Anything this plan caches inside a book or the state is derived: not encoded in a snapshot, not part of state equality, rebuilt on load, and a state loaded from a snapshot gives the same folds as the state that wrote it.
- **A cache is never trusted without a check.** Each cached value has a test that compares it with the value recomputed from scratch for every account after every transaction of the fixture, and the recomputing function stays in the code as that reference.
- **The reducer without the monitor is not slower.** With reporting off, the `reduce` benchmark and 15 interleaved replays against `main` are unchanged beyond noise (compare benchmark executables interleaved, before and after alternating; this machine drifts 5 to 7 % between hours). If a cache must be maintained even with reporting off, its cost is measured and stated, and it is kept only if it is under 2 % of the reducer's time or pays for itself in the reducer.
- **One arithmetic.** No formula is written a second time; a running total is built from the same function that computes one order's contribution.
- Install nothing (no `cargo install`, no brew, no `sudo`). `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all --check`, `scripts/check-file-length.sh` and `scripts/check-commits.sh main..HEAD` pass.
- Data: `/Users/tudo/repo/rise/risex-indexer/data/mainnet` is never written; work on a copy.
- Commits: Conventional Commits (first line at most 100 characters), unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged.

## Targets

Goals to measure against, on the mainnet replay of range 2 (27,052,810 to 27,065,178, one direct shard, thresholds on), where plan 20 measured 47 µs / 191 µs / 1.4 ms / 8 ms (median / p99 / p99.9 / max) per transaction for publishing plus the shard:

| | Now | Target |
|---|---|---|
| Publish plus shard per transaction, median | 47 µs | under 3 µs |
| The same, p99 | 191 µs | under 30 µs |
| One account's `record`, the 20 busiest accounts of a mainnet state | to be measured in Task 1 | under 3 µs each, and no longer growing with its orders or pending fills |
| Live `shred_to_applied` p50 and p99 with `--monitor` | 351 µs / 4.1 ms against 15 / 175 µs | within what two control runs differ by |

If a target is not reached, say what was reached and what the remainder is made of; do not stop measuring at the first gain.

## Review Focus

1. **A running total that drifts.** An order's contribution to its owner's totals changes when it rests, is cancelled, is partly or wholly taken, when the queue ahead of it is taken (its open steps change with no event naming it), when a chunk settles, when it is finalized, and when the book is re-seeded or dropped. Every one must update the total, and the per-order rounding (each order's notional is floored on its own) must be kept: subtract the old contribution, add the new.
2. **A per-maker view of pending fills that is stale.** A take adds pending fills for several makers at once; a settlement removes them in order; a book re-seed replaces everything. The view for one maker must equal `Book::projected_chunks(user)` as it is computed today, order of chunks included, since the projection applies them in order.
3. **A state from a snapshot.** Caches are not encoded: a loaded state must rebuild them, and its folds must equal those of the live state it was written from, for every account.
4. **Batching (Task 4, if done) reorders nothing that matters.** Within a batch an account is folded once, from the state at the end of the batch; market rows are published after the records of the same batch; a batch never spans a seal, a rollback or a block-time change; and at every batch boundary the shard equals the full pass. A change that appears and disappears inside one batch is not reported, which is correct only because the consumer is told the state at the boundary.
5. **A rollback after any of this.** Pending is replaced by sealed: caches follow the copy, the publisher re-publishes what the block touched (and what an unflushed batch held), and the shard equals a fresh start.

---

### Task 1: Measure where the time goes

No product code except benchmarks and counters. Results to `docs/audit/2026-11-monitor-loop-cost.md` section 1.

- [ ] **Step 1: The accounts.** On a copy of `data/mainnet`, replay range 2 with the monitor (the harness of `bin/risex-indexer/tests/monitor_log.rs`) and record: records published per block and per transaction; **distinct** accounts touched per block, per 50 transactions and per 10 transactions (what batching could save at each size); the share of all records that the 10, 20 and 50 busiest accounts account for; for those accounts, their resting orders and pending fills at the time (median and maximum).
- [ ] **Step 2: One fold, by size.** Extend `crates/risex-views/benches/risk.rs` with a group that reads a state from the path in an environment variable (as the `views` bench does; it measures nothing without it, so CI is unaffected): `record` for the 20 accounts with the most resting orders in that state, for 20 with the most pending fills, and for 1,000 ordinary ones; time against the number of orders and of pending fills. Take the state from `risex-audit history state-at` at a block in range 2.
- [ ] **Step 3: Where it goes.** Profile the replay of step 1 with `/usr/bin/sample` and attribute the monitor's time: the walk over pending fills (`projected_chunks` and what it copies), the notionals of the account's orders, finding its active markets, the rest of `record`, the publisher's comparisons, the shard's check and its thresholds. A table of shares that sums to the total.
- [ ] **Step 4:** State what each of Tasks 2 to 4 can save according to these numbers, and whether Task 4 is likely to be needed. **Commit** (`docs(audit): where the monitor's time per transaction goes`).

### Task 2: A maker's pending fills without walking the book

**Files:** `crates/risex-state/src/book/{query.rs,settle.rs}`, `crates/risex-state/src/book.rs`, `crates/risex-views/src/account.rs` (the gather uses the new path); tests `crates/risex-state/tests/pending_view.rs`.

`Book::projected_chunks(user)` today projects through a copy of the book's pending state. Give the book a derived per-maker view of its pending fills, maintained where fills are created and settled, so that one maker's chunks are read in time proportional to that maker's own pending fills. The existing computation stays, renamed as the reference (`projected_chunks_from_scratch`), and is what the tests compare with.

- [ ] **Step 1: Failing tests.** `the_view_equals_the_reference_after_every_transaction`: replay `fixtures/replay/`; after every transaction, for every maker with an order in any book, the new `projected_chunks(user)` equals the reference, order included (Review Focus 2). `a_take_across_levels_updates_every_maker`; `a_settlement_removes_in_order`; `a_reseeded_book_rebuilds_the_view`; `a_dropped_book_has_no_view`; `a_loaded_snapshot_rebuilds_the_view` (encode, decode, compare every maker) (Review Focus 3); `the_view_is_not_in_a_snapshot` (bytes equal with and without it built).
- [ ] **Step 2:** Run them; they fail. Implement.
- [ ] **Step 3:** The Task 1 benchmark for the accounts with the most pending fills, before and after (interleaved); the `reduce` benchmark and 15 interleaved replays with reporting off. Keep only under the constraints above. **Commit** (`perf(state): a maker's pending fills without projecting the book`).

### Task 3: Running totals of what an account's orders add

**Files:** `crates/risex-state/src/book.rs`, `crates/risex-state/src/book/{query.rs,settle.rs}`, `crates/risex-views/src/account.rs`; tests `crates/risex-state/tests/order_totals.rs`.

The gather loops over an account's orders in a market to get its resting steps per side and the sum of the notionals of its ordinary open orders. Keep those three numbers per `(book, user)` as running totals, updated at every mutation that changes an order's resting or open steps, built from the one function that computes a single order's contribution. The loop stays as the reference.

- [ ] **Step 1: Failing tests.** `the_totals_equal_the_loop_after_every_transaction`: replay the fixture; after every transaction, for every user with an order in any book, the three totals equal the loop's (Review Focus 1). By name: `resting_then_cancelling_returns_to_zero`; `a_take_ahead_in_the_queue_changes_the_open_steps_of_the_orders_behind`; `a_partly_taken_order_keeps_its_rounding` (two orders whose notionals each floor away a remainder: the total is the sum of the floors, not the floor of the sum); `a_reduce_only_order_adds_size_and_no_notional`; `a_finalized_order_leaves_the_totals`; `a_reseeded_book_and_a_loaded_snapshot_rebuild_them`; `the_totals_are_not_in_a_snapshot`.
- [ ] **Step 2:** Run them; they fail. Implement.
- [ ] **Step 3:** The Task 1 benchmark for the accounts with the most orders, before and after; the `reduce` benchmark and the replays with reporting off. Then the whole: the replay of range 2 with the monitor, publish plus shard per transaction (median, p99, p99.9, max) against the 47 µs / 191 µs / 1.4 ms / 8 ms of plan 20 and against this plan's targets. **Commit** (`perf(state): running totals of an account's resting sizes and order notional`).

### Task 4: Fold a touched account once per batch (only if the targets are not met)

Do this task only if, after Tasks 2 and 3, publish plus shard is above 3 µs at the median or 30 µs at the 99th percentile on the replay of range 2. If it is skipped, say so with the numbers that justify it.

**Files:** `crates/risex-views/src/publish.rs`, `bin/risex-indexer/src/{monitor.rs,run.rs}`; tests in `crates/risex-views/tests/monitor.rs` and `bin/risex-indexer/tests/monitor.rs`.

**Interfaces:**

```rust
impl Publisher {
    /// Notes what the transaction touched; publishes nothing.
    pub fn note_tx(&mut self, state: &mut State, errors: bool, at: At);
    /// Publishes every account noted since the last flush once, from the state as it is now, then the
    /// market rows that changed; `after_tx` is `note_tx` followed by `flush`.
    pub fn flush(&mut self, state: &State, emit: Emit<'_>);
    pub fn pending_notes(&self) -> usize;
}
```

The loop flushes when it has no further transaction ready to apply, after at most `--monitor-batch N` transactions (default 32; 1 is plan 20's behaviour), before a seal, before a rollback is handled, and before the block time moves (Review Focus 4). A change message carries the position of the last transaction of its batch.

- [ ] **Step 1: Failing tests.** `an_account_touched_ten_times_in_a_batch_is_folded_once` (count the folds); `at_every_flush_the_shard_equals_the_full_pass` on the fixture replay with batches of 1, 8 and 32; `a_batch_never_spans_a_seal_or_a_time_change`; `a_rollback_with_notes_unflushed_republishes_them` (Review Focus 5); `batch_of_one_is_the_old_behaviour` (the same messages as `after_tx`).
- [ ] **Step 2:** Run them; they fail. Implement.
- [ ] **Step 3:** The replay of range 2 with batches of 1, 8, 32 and "per block": cost per transaction, and the delay a batch adds (transactions and microseconds between a transaction and its flush, median and maximum). Choose the default by these numbers and say why. **Commit** (`perf(views): fold a touched account once per batch`).

### Task 5: Proof

Results to `docs/audit/2026-11-monitor-loop-cost.md`. Stop every process you start.

- [ ] **Step 1: Equality, on the final code.** The four runs of plan 20's section 5 again (range 2 with 1 and 4 shards and thresholds; range 1; range 2 with step B), and the fixture after every transaction: 0 differences. Then with **rollbacks injected**, which plan 20's long runs lacked: in the harness, every 50th block apply half of the block's transactions to pending, restore pending from sealed, call the publisher's `rolled_back`, apply the whole block; compare after it. 0 differences, for 1 and 4 shards.
- [ ] **Step 2: Cost.** The table of this plan's targets, now and before. The reducer alone with reporting off against `main` (benchmark and 15 interleaved replays), and with reporting on.
- [ ] **Step 3: Live.** Measure the link first. Three runs of 20 minutes from one fresh snapshot, at the same time if the machine allows it: this branch with `--monitor`, this branch without, and `main`. The latency table of all three; exit codes; pending equal to sealed; the monitor's counters; at the end, the shard's units equal a full pass of the end snapshot. If the link is degraded, say so and report what the runs still show (the loop's own `on_tx` and `detect` stages do not depend on the link).
- [ ] **Step 4:** Write the results document (where the time went; each change with its number and whether it was kept; whether batching was needed; equality, rollbacks included; live; not covered; reproduce). Update the design's section 7 and plan 20's results document where a figure is superseded. **Commit.**

## Not in this plan

- The liquidation-price index for single-market accounts, the floating-point pre-filter, splitting step C's budget by exposure, reporting in order of urgency: the next step on price-change cost, after the loop cost is fixed.
- `Publisher::start` on several threads (458 ms at 16 times the accounts, once at start-up).
- The 54 market rows compared after a transaction that wrote to the oracle (3.9 µs of the 5.5 µs the loop pays for a mark move): an index from a feed to its markets would remove it; measure in Task 1 whether it matters, and leave it unless it is a visible share.
- The liquidator's integration, shards on other machines, an undo log.
