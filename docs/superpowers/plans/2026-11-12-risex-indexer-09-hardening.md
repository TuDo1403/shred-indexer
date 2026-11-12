# Hardening for Unattended Operation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `risex-indexer run` safe to leave running: it must stop loudly when its state can no longer be
trusted, survive a slow or failing endpoint, keep a recent snapshot on disk, and stay fast as books grow. Close the
proof gaps the review found.

**Architecture:** No new component. The reducer gets three exactness fixes. `run` gets a stop policy, start-up
checks, a bounded and backed-off sealed fetch, periodic and shutdown snapshots, and visible stream loss. Two book
indexes are added only if a measurement of mainnet state says they are needed. A two-hour soak run with a forced
restart proves the result.

**Tech Stack:** Rust 2024, alloy 2, tokio. No new dependency.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` sections 8, 10, 12, 15.
**Source of the work:** the four-part review of 2026-11-12 (reducer and book; oracle, margin, views, store; live
pipeline; proof tooling). Seven of its findings are already fixed on this branch.

**Branch:** `feat/hardening`, cut from `tudo/views-7518f9`.

## Global Constraints

- A wrong state must never be served or saved silently. When in doubt the process stops with a non-zero exit and
  a log line that names the block, the transaction and the cause.
- No change to what the reducer computes on a path that returns `Ok` today, except Task 2's gap recovery, which
  the Solidity determines.
- Measure before optimizing: Task 6 is done only where Task 1's numbers cross the stated thresholds.
- `risex-state`, `risex-order` and `risex-views` stay pure. Timeouts, signals and file writes live in
  `bin/risex-indexer`.
- A field added to `State` or `Level` bumps `STATE_REVISION` and updates the pinned-encoding test.
- Serena for code, `rtk` for shell. Commits unsigned (`git commit --no-gpg-sign`), Conventional Commits, no AI
  attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.
- Historical data: archive RPC `https://archive.rpc.risechain.com`; subgraph first for event history. No log scans
  on the public RPC. No personal or project-identifying data in requests.

## Decisions in this plan

1. **`run` stops on the first sealed-side reducer error** and on an undecodable log from a tracked contract (how
   a contract upgrade shows). It exits non-zero and does not write a snapshot of the bad state; the last periodic
   snapshot stays. `--on-error continue` keeps today's record-and-continue behaviour for verification runs. This
   implements the stop-and-re-seed decision; the re-seed itself is a fresh `risex-audit bootstrap` by whoever
   supervises the process.
2. **A market opened after the bootstrap is onboarded from its `OpenMarket` event.** The event carries
   `perpsConfig.stepSize` and `.stepPrice`. The contract stores the grid from a second argument, `bookConfig`,
   which no event carries (R§5.3), so the two can differ if the caller passes different numbers; they are equal
   in all 54 mainnet markets. The reducer takes the event's grid and starts the market with an empty book. `run`
   confirms the grid with one `getBookConfig` call at the block that sealed the `OpenMarket`, and stops under
   decision 1 if it differs. This is the one chain read `run` makes besides blocks, and it happens once per
   listing. The contracts-team request to emit the stored grid is added to the results document.
3. **Half-applied state after an error is not repaired.** With decision 1 the state is discarded. The wrong
   sentence in the `ReduceError::Book` documentation is corrected.
4. **A stream gap keeps marking the newest buffer broken.** It can cost a needless rollback and never a wrong
   state; telling a skipped block from a lost tail is not possible from the stream.
5. **No per-seal equality check of pending against sealed in `run`.** Pending is ahead of sealed by design; the
   check at the end and plan 6's digest runs cover it.

## Review Focus

1. A request to the sealed endpoint that is accepted and never answered: the fetch must time out, log, back off
   and retry, and the process must say it is behind. Test in Task 4.
2. SIGTERM while the sealed side lags: a snapshot of the sealed state at its last block must still be written.
   Test in Task 5.
3. A snapshot from another chain, or from a fork the endpoint does not have: refused at start, before anything is
   applied. Test in Task 3.
4. An account whose gaps were unknown places an order while it has no resting size: its gaps are known again and
   equal the contract's. Test in Task 2.
5. A reducer error on the pending copy only (a shred that the seal later replaces) must not stop the process.
   Test in Task 3.

---

### Task 1: Measure the mainnet state

**Files:**
- Create: `bin/risex-audit/src/stats.rs`; modify `main.rs`, `lib.rs`
- Create: `docs/audit/2026-11-hardening.md` (section 1)
- Test: `bin/risex-audit/tests/stats.rs`

**Interfaces:**
- Produces: `risex-audit stats --snapshot <file>` printing JSON, from a pure
  `pub fn state_stats(state: &State) -> StateStats`:
  ```rust
  #[derive(Debug, Default, Serialize, PartialEq, Eq)]
  pub struct StateStats { pub books: u16, pub levels: u64, pub levels_max_per_book: u64, pub orders: u64,
      pub level_entries_max: u64, pub level_entries_p99: u64, pub leading_tombstones_max: u64,
      pub leading_tombstones_p99: u64, pub pending_segments: u64, pub legs: u64 }
  ```
- [ ] **Step 1: Write the failing test** `stats_count_levels_entries_and_leading_tombstones` (a book with one level
  of five entries, the first three tombstones: `level_entries_max == 5`, `leading_tombstones_max == 3`).
- [ ] **Step 2: Run** `rtk cargo test -p risex-audit --test stats`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** it on a fresh bootstrap at the latest block and on the end snapshot of a 600-second
  `risex-indexer run` from it. Record both in section 1 of the results document, with the thresholds of Task 6
  and which of its parts they trigger.
- [ ] **Step 5: Commit** `feat(audit): state size statistics`.

### Task 2: Reducer exactness

**Files:**
- Modify: `crates/risex-state/src/reduce.rs`, `book.rs`
- Test: `crates/risex-state/tests/reduce_gaps.rs`, `book_model.rs`, `reduce_other.rs`

**Changes:**
1. **Unknown gaps recover.** In `rest_gap`, when the account has no resting size on either side before the order
   and no own cancel earlier in this transaction touched that market, the contract does not read the stored
   gaps (`LibPerpsMargin._liveGaps` re-bases an empty side to zero): compute the staged gaps from zero, store
   them, and clear the unknown mark. Read `_stage` and `_liveGaps` at v0.1.30 before writing the test values.
2. **Seeded cursors are validated.** `Book::seed_level` returns `BookError::Inconsistent` when the segment offset
   exceeds the head segment's size or an order's claimed steps exceed its queued steps.
3. **`CollectedLiquidationFees` is filtered by protocol** like the other fee-manager events: ignored unless
   `protocol == perps_manager`.
4. **A new market is onboarded.** `OpenMarket` for a market the state does not hold creates it from the event:
   max leverage, quote token, maintenance margin factor, step size and step price from `perpsConfig`, zero open
   interest, default funding, an empty book on that grid, and complete (empty) gaps. Its oracle inputs arrive
   through `PerpsFeedsConfigured` and the feed events, as for any market. `OpenMarket` for a market the state
   already holds keeps today's behaviour (the grid is not overwritten). Read R§5.5 and the funding handlers
   first: the market's first funding call sets its timestamps without an event, so check what the first
   `SnapshotPremiumIndex` and `SettleFundingRate` of a fresh market need and cover it in the tests. `State`
   exposes `pub fn opened_markets(&mut self) -> Vec<u16>` (markets created by an event since the last call) for
   `run`'s confirmation in Task 3.
5. The documentation of `ReduceError::Book` says what is true: the book is dropped, and settled state may hold
   part of the failing transaction, so the state must be discarded.

- [ ] **Step 1: Write the failing tests.** `unknown_gaps_recover_when_both_sides_are_empty` (gaps set unknown, no
  orders, a resting buy 3 above the mark: `gaps == Some((3e18, 0))`, no `RestingGap` reported),
  `unknown_gaps_stay_unknown_with_resting_size`, `unknown_gaps_stay_unknown_after_an_own_cancel_in_the_transaction`,
  `seed_rejects_an_offset_past_the_head_segment`, `seed_rejects_claimed_above_queued`,
  `liquidation_fee_of_another_protocol_is_ignored`, `open_market_creates_a_market_with_an_empty_book` (the
  event's grid, `book(m)` is `Some` and empty, `gaps(m, u) == Some(default)`), `a_new_market_takes_its_first_order_and_fill`
  (rest, take, maker chunk, position and open interest move), `a_new_market_settles_its_first_funding`,
  `open_market_of_a_known_market_keeps_its_grid`, `opened_markets_is_drained_by_reading_it`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-state`. Expected: the new tests FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit** `fix(state): gaps recover on an empty account, seeds are validated, fees are filtered by protocol`.

### Task 3: Stop policy and start-up checks

**Files:**
- Modify: `bin/risex-indexer/src/run.rs`, `main.rs`
- Test: `bin/risex-indexer/tests/run.rs`

**Changes:**
1. `--on-error stop|continue`, default `stop`. With `stop`, the first reducer error applied to the **sealed**
   copy, or the first log from a tracked contract that does not decode there, ends the run: `error!` with block,
   transaction index, transaction hash and the error; exit code 2; no final snapshot. Errors on the pending copy
   are counted and logged at `debug` only.
2. Before applying anything: the endpoint's chain id must equal the snapshot header's, and the endpoint's hash of
   block `header.block` must equal `header.block_hash`. A mismatch is an error exit with both values in the
   message.
3. `begin_block` is called for every block, also one with no log-bearing transaction, on both copies.
4. After a sealed block that opened a market (`State::opened_markets` on the sealed copy), call the order book's
   `getBookConfig` for that market at that block's hash and compare step size and step price with the market's.
   A difference, or a call that fails after the fetch's retries, stops the run under `--on-error stop` with the
   market and both grids in the message. If a mainnet `OpenMarket` since block 26,616,862 exists (subgraph),
   record it as a `verify` fixture and assert its grid; if none exists, say so in the results document.

**Interfaces:**
- Produces: `pub enum OnError { Stop, Continue }`; `RunReport` gains `stopped_on: Option<Stopped>` with
  `pub struct Stopped { pub block: u64, pub tx_index: u32, pub tx_hash: B256, pub cause: String }`.

- [ ] **Step 1: Write the failing tests.** `sealed_reducer_error_stops_the_run_without_a_snapshot`,
  `on_error_continue_records_and_goes_on`, `pending_only_error_does_not_stop` (a corrupt shred whose sealed
  block is fine), `undecodable_log_of_a_tracked_contract_stops_the_run`, `snapshot_of_another_chain_is_refused`,
  `snapshot_block_hash_must_match_the_endpoint`, `a_block_without_logs_advances_the_block_time`,
  `opened_market_with_a_matching_grid_goes_on`, `opened_market_with_another_grid_stops_the_run`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-indexer --test run`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and clippy. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `feat(indexer): stop on a reducer error and check the snapshot against the endpoint`.

### Task 4: A sealed fetch that cannot hang or hammer

**Files:**
- Modify: `bin/risex-indexer/src/follow.rs` (`fetch`), `run.rs` (`Ahead`)
- Test: `bin/risex-indexer/tests/follow.rs`, `tests/run.rs`

**Changes:**
1. Each `source.block(n)` call is wrapped in a 10-second timeout; a timeout is treated as a transport error.
2. Errors other than `NotYetAvailable` back off: 200 ms doubling to 5 s, reset on success. `warn!` on the first
   failure and then at most once per 30 s, with the count since the last line.
3. `NotYetAvailable` keeps polling at `poll`, and logs `warn!` once per 30 s when the same block has been
   unavailable for 30 s ("sealed side stalled at block N").
4. `Ahead` returns to its full depth of 16 whenever the newest block seen in shreds is at least 8 ahead of
   `next_sealed`, and drops to 1 only while within 8.
5. `FollowReport`/`RunReport` gain `fetch_timeouts`, `fetch_errors`, `stalled_seconds_max`.

- [ ] **Step 1: Write the failing tests** with a `BlockSource` scripted per call (tokio paused time):
  `hung_fetch_times_out_and_is_retried`, `errors_back_off_and_reset_on_success` (sleeps of 200, 400, 800 ms, then
  200 again after a success), `stall_is_logged_and_counted`, `catch_up_depth_returns_after_falling_behind`
  (depth 1 at the tip; 20 blocks behind afterwards: depth 16 again).
- [ ] **Step 2: Run** `rtk cargo test -p risex-indexer`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and clippy. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `fix(indexer): time out, back off and recover the sealed fetch`.

### Task 5: Snapshots that survive, and a visible stream

**Files:**
- Modify: `bin/risex-indexer/src/run.rs`, `follow.rs`, `main.rs`
- Test: `bin/risex-indexer/tests/run.rs`

**Changes:**
1. `--snapshot-every <blocks>` (default 600; 0 disables): after that many sealed blocks, clone the sealed state
   and write it with `risex_store::write` on `spawn_blocking`, to the `--out-snapshot` path (the store already
   writes to a temporary file and renames). At most one write in flight; a failed write is `error!` and counted,
   and does not stop the run.
2. SIGTERM stops the run like Ctrl-C. A second signal during the drain ends it at once.
3. When the drain times out, the sealed state is still written at its last block, and the exit code is 3 with a
   message saying which blocks were left unsealed.
4. Stream visibility: `warn!` when the shred channel closes, and when no shred arrived for 10 s while sealed
   blocks advanced (then once per 60 s). The 60-second status line carries seconds since the last shred and
   blocks sealed from receipts since the last from shreds. `RunReport` gains `stream_silent_seconds_max` and
   `ok()` is false when the last 60 sealed blocks all came from receipts after shreds had taken over.
5. Bounded memory: the reducer wrapper keeps error and inexact counts plus the most recent 1,000 rows of each;
   lead times go into a fixed histogram; per-block shred receive times are dropped for blocks below `next_sealed`.

- [ ] **Step 1: Write the failing tests.** `periodic_snapshot_is_written_at_the_interval` (interval 2, five
  blocks: a readable snapshot at block 2 or 4 exists while the run continues),
  `sigterm_writes_the_sealed_snapshot` (use the stop future the tests already inject; assert the signal handler
  wiring in `main.rs` by a unit test of the function that builds it), `drain_timeout_still_writes_the_sealed_state`,
  `closed_stream_is_reported_and_the_run_is_not_ok`, `error_rows_are_capped`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-indexer --test run`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and clippy. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `feat(indexer): periodic and shutdown snapshots, visible stream loss, bounded reports`.

### Task 6: Book indexes, where the measurement asks for them

Do each part only if Task 1 measured its trigger on either snapshot; otherwise write "not needed at this size"
with the number in the results document and skip it.

**Part A, trigger: `leading_tombstones_max > 1,000` or `level_entries_p99 > 500`.**
`Level` keeps the index of its first live entry (`first_live: u32`), maintained where a head is finalized,
trimmed, reset or compacted; every prefix scan starts there. Files: `crates/risex-state/src/book.rs`,
`book/settle.rs`, `book/query.rs`. Test in `tests/book_model.rs`:
`scans_skip_leading_tombstones` (behavioural: results equal with and without 10,000 leading tombstones) and a
property test that `first_live` always equals a recomputed scan after random operations.

**Part B, trigger: `levels_max_per_book > 2,000`.**
`Book` keeps an ordered set of `(head match sequence, tick)` for levels with pending segments, so the settlement
walk takes the minimum without scanning levels. File: `book/settle.rs`. Property test: the set's first element
equals the scan's answer after random takes and settlements.

Both add serialized fields: bump `STATE_REVISION`, update the pin, and have `seed_level` and the import derive
the new fields so a snapshot cannot carry a wrong one.

- [ ] **Step 1: Write the failing tests** for the triggered parts.
- [ ] **Step 2: Run** `rtk cargo test -p risex-state`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace`, clippy, and the recorded-window proof (`bootstrap` at
  26708333 and 26708573, `shadow`, `diff-snapshots`): 0 errors and 0 differences. Expected: PASS.
- [ ] **Step 5: Commit** `perf(state): index live entries and pending levels`.

### Task 7: Proof gaps

**Files:**
- Modify: `bin/risex-audit/src/verify.rs`; `crates/risex-store/tests/snapshot.rs`;
  `bin/risex-audit/tests/bootstrap.rs`
- Create: `fixtures/verify/fee_tier/{receipt,pre,diff}.json`

**Changes:**
1. **Fee tiers are checked per transaction.** `verify` seeds and checks the user, market and default fee-tier
   slots an `UpdateFeeTier`-family event names, and the fee namespace enters `in_scope`. Find one mainnet
   transaction for each event of that family that has ever fired since block 26,616,862 (subgraph), record it as
   a fixture the way the existing ones were, and assert no mismatch and the fee fields among the compared values.
   An event of the family with no transaction is listed in the results document as unproven.
2. **The pinned snapshot fixture uses a distinct non-default value in every field** of every type the state
   holds, including the fee-tier maps, the transaction-scoped lists, both feed flags and both feed timestamps,
   so that swapping two fields changes the pinned hash. A test asserts the fixture has no two equal field values
   within one struct.
3. **The position enumeration is checked in full, once.** The ignored mainnet test reads the first position word
   and the gap word of every (market, user) whose second word is zero, at block 26,708,573, and asserts all are
   zero. Record the count and the time.

- [ ] **Step 1: Write the failing tests** (`fee_tier_fixture_verifies`, `pinned_fixture_has_distinct_fields`).
- [ ] **Step 2: Run** `rtk cargo test --workspace`. Expected: FAIL.
- [ ] **Step 3: Implement**, then run the full enumeration check by hand in the background.
- [ ] **Step 4: Run** `rtk cargo test --workspace` and clippy. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `test(audit): check fee tiers per transaction, pin every state field, prove the position scan`.

### Task 8: Soak run and the record

**Files:**
- Modify: `docs/audit/2026-11-hardening.md`, spec sections 8, 10, 12, 15

- [ ] **Step 1: Soak**, in the background, files in the session scratchpad:
  1. `risex-audit bootstrap` at the latest block.
  2. `risex-indexer run --snapshot-every 600` for 3,600 seconds, then `kill -TERM`.
  3. Start again from the snapshot the first run left, for another 3,600 seconds, and stop with SIGTERM.
  4. `risex-audit bootstrap` at the second run's end block, `diff-snapshots`, and `risex-audit views` on the
     run's end snapshot.

  Expected: both runs exit 0, the first leaves a snapshot no older than 600 blocks at its end, the second
  catches up from it without a rollback, 0 reducer errors, 0 state differences, 0 view differences. During the
  second run, block the sealed endpoint for 60 seconds (point `--rpc` at a local port that forwards to it and
  stop the forwarder; if that cannot be arranged, say so and rely on Task 4's tests): the log must show the
  stall and the recovery to depth 16, and the run must still end clean.
- [ ] **Step 2: Write the results document**: Task 1's measurements and what they triggered, the soak (blocks,
  rollbacks, snapshots written, restart catch-up time, the stall and its recovery, apply time per transaction if
  measured), the fee-tier fixtures and what stays unproven, the full enumeration check, the request to the
  contracts team (emit the book grid in `OpenMarket`), and what is still not handled: a sealed-block reorg, a
  automatic re-seeding, metrics export, the stream-gap attribution.
- [ ] **Step 3: Update the spec**: section 8 (stop policy, no reorg handling), 10 (periodic snapshots, schema 2),
  12 (what stops the process), 15 (close what closed, keep what did not).
- [ ] **Step 4: Commit** `docs(audit): hardening and soak run on mainnet`.

## Out of this plan

- Automatic re-bootstrap inside the process, metrics export, alerts.
- Sealed-block reorg detection.
- An incremental account index for the views (the sweep is 38 to 52 ms on mainnet).
- The risk bot integration.
