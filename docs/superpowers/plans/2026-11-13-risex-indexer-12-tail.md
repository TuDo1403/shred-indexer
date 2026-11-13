# Tail Latency Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Tighten the tail of the live path: stop paying a whole-state rollback when a sealed block merely arrives before the block's last shreds, and find out what the loop's rare long stalls are.

**Architecture:** Two independent parts. (1) Every rollback seen on mainnet has the cause `Incomplete`: pending holds a clean prefix of the sealed block. The orderer then needs no rollback; it can hand pending the transactions it lacks. That is a change of the orderer's rule, proven by its tests, by pending equalling sealed at the end of a mainnet run, and by a fresh-import comparison. (2) The slowest consumer calls are named in the report (block, transaction, time), and `risex-audit shadow` learns to time each transaction, so a slow one can be replayed offline: slow offline too means the transaction is costly, fast offline means the thread was not running.

**Tech Stack:** Rust 1.96 (edition 2024), tokio, the `Histogram` of `bin/risex-indexer/src/latency.rs`.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md`. Baseline: `docs/audit/2026-11-first-shred-and-queue.md` (run B).

## Global Constraints

- Edition 2024, `rust-version = "1.96.0"`; `cargo clippy --workspace --all-targets -- -D warnings` stays clean.
- No new dependency.
- The reducer (`crates/risex-state`) is not changed.
- The sealed side is untouched by Task 1: a sealed block is applied to the sealed state exactly as today. Only what pending is given changes.
- No log line per shred or per transaction. New figures go to the report and the 60-second `following` line.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.
- Chain data: subgraph first, then `https://archive.rpc.risechain.com`; no chunked log scans over the public RPC.
- Nothing is pushed, merged or published.

## Review Focus

1. Pending is already in a later block when the incomplete block seals (a shred of block N+1 was emitted before N's receipts came): the missing transactions of N cannot be appended after N+1's. It must roll back, as today.
2. The prefix matches but the block timestamp the first shred gave differs from the sealed one: pending applied the prefix at the wrong time. It must roll back.
3. A log-less transaction in the prefix differs from the sealed block's (the system deposit's hash usually does): completion must still happen, and the transactions handed to pending must start right after the last log-bearing transaction pending holds, never repeating one and never skipping one.
4. Shreds of a completed block that arrive afterwards: they must be dropped as late shreds and must not be counted as shreds of a rolled-back block.
5. A sealed block with no transaction pending lacks other than log-less ones (the prefix holds every log-bearing transaction): that is not `Incomplete` today and must stay a seal from shreds.

Each has its test in Task 1.

---

### Task 1: Complete an incomplete block instead of rolling back

**Files:**
- Modify: `crates/risex-order/src/orderer.rs` (`Orderer::on_sealed`, `Stats`, the module documentation)
- Modify: `bin/risex-indexer/src/follow.rs` (the `following` line), `bin/risex-indexer/src/run.rs` only if `Stats` is not already flattened into the report (it is: nothing to do)
- Test: `crates/risex-order/tests/seals.rs`, `crates/risex-order/tests/follower.rs`

**Interfaces:**
- `Stats` gains `pub completed_blocks: u64`: blocks whose sealed receipts came before their last shreds and that pending completed without a rollback.
- Rule, in `on_sealed`, when `Buf::mismatch` gives `Some(Cause::Incomplete)`: if `self.pending_tip == n` and the buffer's timestamp equals the block's, push no `Rollback`; push `Ordered::Tx` for every transaction of the sealed block after the last log-bearing transaction pending holds (block `n`, the sealed timestamp), then `Ordered::Seal { block, from_shreds: false }`; count `completed_blocks` and `seals_from_receipts`; set `pending_tip = n + 1`. In every other case the code path is today's.
- `Ordered` and `Cause` are unchanged. A completed block still counts as sealed from receipts: pending was not ahead for its tail.

- [ ] **Step 1: Write the failing tests.** In `tests/seals.rs` (the helpers of `tests/common/mod.rs` build shreds and sealed blocks):

```rust
#[test]
fn an_incomplete_block_is_completed_without_a_rollback() {
    // Shreds: (N,0) with log-bearing tx a; (N,1) with b. Sealed N holds a, b, c, d (all log-bearing).
    // out after on_sealed: [Tx c, Tx d, Seal { from_shreds: false }], with tx_index 2 and 3 as sealed.
    assert_eq!((stats.rollbacks, stats.completed_blocks, stats.seals_from_receipts), (0, 1, 1));
    assert_eq!(orderer.pending_tip(), N + 1);
}

#[test]
fn an_incomplete_block_rolls_back_when_pending_is_in_a_later_block() {     // Review Focus 1
    // Shreds: (N,0) a; (N+1,0) x  (so pending_tip is N+1). Sealed N holds a, b.
    // out: [Rollback { block: N, cause: Incomplete }, Tx a, Tx b, Seal].
    assert_eq!((stats.rollbacks, stats.completed_blocks), (1, 0));
}

#[test]
fn an_incomplete_block_rolls_back_when_the_timestamp_differs() {          // Review Focus 2
    // Shred (N,0) a with timestamp T; sealed N holds a, b with timestamp T + 1.
    assert_eq!((stats.rollbacks, stats.completed_blocks), (1, 0));
}

#[test]
fn completion_starts_after_the_last_log_bearing_transaction_pending_holds() { // Review Focus 3
    // Shreds of N: deposit' (no logs, hash differing from the sealed one), a (logs).
    // Sealed N: deposit (no logs), a, e (no logs), b (logs).
    // out: [Tx e, Tx b, Seal]: a is not repeated, e and b are not skipped.
}

#[test]
fn late_shreds_of_a_completed_block_are_dropped() {                       // Review Focus 4
    // After the completion above, on_shred((N,2)) appends nothing and changes no counter but none.
}

#[test]
fn a_block_missing_only_logless_transactions_still_seals_from_shreds() {  // Review Focus 5
    // Shreds of N: a (logs). Sealed N: a, e (no logs). Seal { from_shreds: true }, completed_blocks 0.
}
```

  In `tests/follower.rs`, with the recording `Apply` the file already uses:

```rust
#[test]
fn pending_equals_sealed_after_a_completion() {
    // The first script above through Orderer and Follower: the pending recorder and the sealed recorder
    // hold the same log-bearing transactions in the same order, each once.
}
```

- [ ] **Step 2: Run them.** `rtk cargo test -p risex-order` — Expected: the first, fourth and seventh fail (a `Rollback` is emitted, `completed_blocks` not found); the others pass already and stay as regression tests.
- [ ] **Step 3: Implement** the rule, the counter, and `completed_blocks` in the `following` line. Update the module documentation: a rollback now means pending held something the chain does not, or held it in the wrong block or at the wrong time.
- [ ] **Step 4: Run the suite.** `rtk cargo test --workspace`; clippy. Expected: all pass, clean. Tests of `bin/risex-indexer` that expected a rollback for an incomplete block are updated to expect a completion; list each one in the commit message.
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "perf(order): complete an incomplete block instead of rolling back"`

---

### Task 2: Name the slowest calls and time the late tail

**Files:**
- Modify: `bin/risex-indexer/src/follow.rs` (`drive`, `LatencyReport`)
- Test: `bin/risex-indexer/tests/follow.rs`

**Interfaces:**
- `LatencyReport` gains:

```rust
/// The slowest consumer calls for a pending transaction, slowest first, at most 16.
pub slowest_tx: Vec<SlowCall>,
/// The slowest consumer calls for a sealed block, slowest first, at most 8.
pub slowest_seal: Vec<SlowCall>,
/// For blocks applied from their receipts after catch-up: from the end of the sealed fetch to the
/// arrival of each shred of that block that came afterwards. How far the receipts beat the stream.
pub tail_shred_late: Summary,
```

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlowCall {
    pub block: u64,
    /// The transaction's index and hash; `None` for a seal.
    pub tx_index: Option<u32>,
    pub tx_hash: Option<B256>,
    /// Logs of the transaction, or transactions of the sealed block.
    pub items: u32,
    pub micros: u64,
    /// Wall clock at the start of the call, milliseconds since the Unix epoch: to find the log lines around it.
    pub at_unix_ms: u64,
}
```

- The wall clock is read only when a call enters one of the two lists (it is then among the slowest so far), not per call.
- `tail_shred_late` is recorded in the late-shred branch of `drive` for shreds of the last block sealed from receipts.

- [ ] **Step 1: Write the failing tests:**

```rust
#[tokio::test]
async fn the_slowest_calls_are_named() {
    // Live script; the consumer sleeps 5 ms on the transaction with hash H and on the seal of block N+2.
    let l = &report.latency;
    assert_eq!(l.slowest_tx[0].tx_hash, Some(H));
    assert!(l.slowest_tx[0].micros >= 5_000 && l.slowest_tx[0].at_unix_ms > 1_700_000_000_000);
    assert_eq!((l.slowest_seal[0].block, l.slowest_seal[0].tx_hash), (N + 2, None));
    assert!(l.slowest_tx.len() <= 16 && l.slowest_seal.len() <= 8);
    assert!(l.slowest_tx.windows(2).all(|w| w[0].micros >= w[1].micros));
}

#[tokio::test]
async fn shreds_after_a_block_sealed_from_receipts_are_timed() {
    // After catch-up: block N+2 seals from receipts with one shred missing; that shred arrives next.
    assert_eq!(report.latency.tail_shred_late.count, 1);
}
```

- [ ] **Step 2: Run them.** Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite;** clippy. Expected: all pass, clean.
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(indexer): name the slowest calls and time shreds that follow their receipts"`

---

### Task 3: Time each transaction in an offline replay

**Files:**
- Modify: `bin/risex-audit/src/shadow.rs` (`ShadowReport`, the apply loop)
- Test: `bin/risex-audit/tests/` (the shadow test that exists, extended)

**Interfaces:**
- `ShadowReport` gains `pub apply_micros_total: u64` and `pub slowest_txs: Vec<SlowTx>` (at most 16, slowest first), `SlowTx { block: u64, tx_index: u32, tx_hash: B256, logs: u32, micros: u64 }`. Only the reducer's apply of the transaction is timed, not reading or decoding the file.

- [ ] **Step 1: Write the failing test:** the existing shadow test over recorded blocks also asserts `report.slowest_txs.len() <= 16`, that they are sorted, that every one names a transaction of the replayed range, and that `apply_micros_total >= report.slowest_txs[0].micros`.
- [ ] **Step 2: Run it.** Expected: does not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite;** clippy.
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(audit): time each transaction of a shadow replay"`

---

### Task 4: Mainnet run, the replay of what was slow, and the results

**Files:**
- Create: `docs/audit/2026-11-tail.md`
- Modify: `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (the orderer's rule for an incomplete block; the new report fields)

- [ ] **Step 1: Run.** A fresh `risex-audit bootstrap`, then a release `risex-indexer run --snapshot-every 600` for 30 minutes after `caught up`, SIGTERM. Keep every periodic snapshot (copy the file when its `snapshot written` line appears): Step 3 replays from one. Measure the link first. Expected: exit 0, 0 reducer errors, `states_equal` true, stream not starved.
- [ ] **Step 2: Correctness.** A fresh bootstrap at the run's end block and `risex-audit diff-snapshots` against the run's end snapshot. Expected: 0 different. This is the proof that completing a block leaves the sealed state as it was.
- [ ] **Step 3: Replay what was slow.** For each of the three slowest entries of `slowest_tx` that took 1 ms or more: record the blocks from the last kept snapshot before it up to its block (`risex-indexer scan --rpc https://archive.rpc.risechain.com --record`), run `risex-audit shadow` over them five times, and read that transaction's time from `slowest_txs` or, if it is not among them, state that it is below the 16th. If no call took 1 ms, say so and replay nothing.
- [ ] **Step 4: Write `docs/audit/2026-11-tail.md`:**
  1. The run's conditions and its latency table beside plan 11's run B, same columns, with the activity of each.
  2. Rollbacks and completions: `rollbacks`, `completed_blocks`, blocks from receipts after catch-up; every remaining rollback with its cause and why it was not completed. `on_rollback` count and `shred_to_applied` at p99, p99.9 and max against run B.
  3. `tail_shred_late`: how far the receipts beat the block's last shreds. State what it suggests about the cause (the stream lagging this machine, or the endpoint serving receipts before the stream sends the tail) and that it is not proof.
  4. The slowest calls, live against offline. For each replayed transaction: live microseconds, offline microseconds (minimum and median of five), and the verdict by this rule: offline at least half of live means the transaction is costly, and the section names its events; offline under a tenth of live means the thread was not running for most of it; between the two is undecided.
  5. What is still unexplained, and the next ranked list. If the stalls are scheduling, say that the fix belongs to the deployment host (this run is on a laptop) and name what to check there; change nothing here.
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "docs(audit): the tail after completing incomplete blocks"`

## Not in this plan

- Waiting for a block's last shreds before applying its receipts: completion makes the wait unnecessary for correctness, and `tail_shred_late` says whether it would ever help freshness.
- Thread priority, pinning or a dedicated runtime thread: only if Task 4 shows scheduling, and then on the deployment host.
- The hand-over between the stream task and the loop, the state copy, incremental views.
