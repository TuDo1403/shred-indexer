# Live Ordering (Shreds, Seal Check, Rollback) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn the live shred stream and the sealed blocks into one ordered stream of transactions, seals and
rollbacks, and keep a pending state that is always the sealed state plus the unsealed transactions.

**Architecture:** A new pure crate `risex-order` holds a synchronous state machine, `Orderer`, that buffers shreds
per block, emits their transactions in chain order, and checks each block against its sealed receipts. A generic
`Follower` keeps two copies of any state, sealed and pending; a rollback is `pending = sealed.clone()`. The
`risex-indexer follow` command wires the existing shred stream and `RpcSource` to them and proves the mechanism on
mainnet with a digest state.

**Tech Stack:** Rust 2024, alloy 2, tokio only in `bin/risex-indexer`, `proptest` as a dev-dependency.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` sections 5, 6, 8, 12.

**Branch:** `feat/live-order`, cut from the head of `feat/mark-margin` once plan 5 is finished there. The code
touches only `crates/risex-order` (new) and `bin/risex-indexer`.

## Global Constraints

- `risex-order` is pure: no I/O, no async, no clock, no dependency on `risex-state`. It depends on `risex-source`
  (types only) and `alloy`.
- Sealed receipts are the truth. Shreds only make state available earlier; nothing a shred said survives a seal
  that disagrees.
- Pending state is applied strictly in chain order. A transaction is emitted to pending only when every
  transaction before it has been emitted.
- No `unwrap`, workspace lints clean (`cargo clippy --workspace --all-targets`).
- Serena for code, `rtk` for shell. Commits unsigned (`git commit --no-gpg-sign`), Conventional Commits, no AI
  attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.

## Decisions in this plan that differ from the spec

Each is recorded in spec section 8 by Task 5.

1. **Two states, no undo journal.** The spec asks for inverse operations per unsealed transaction. That touches
   every mutation site of the reducer and the book. Instead the follower keeps a sealed copy and a pending copy;
   a rollback clones the sealed one. Cost: state memory doubles (mainnet today: about 25,000 users, 54 markets)
   and every transaction is applied twice (about 1 µs each). A rollback costs one clone and is expected to be
   rare; the run in Task 5 measures how rare.
2. **The seal check compares with fetched receipts**, the fallback the spec names, not a recomputed
   `receiptsRoot`. One `eth_getBlockReceipts` per block, off the hot path, which also feeds the sealed state.
3. **A block matches when its log-bearing transactions match**: the same `(tx_hash, logs)` sequence and the same
   block timestamp. Transactions without logs change no reducer state; whether shreds carry them (the system
   deposit transaction, for example) is measured and reported, not required.
4. **Sealed blocks are treated as final.** A reorg of a sealed block is not handled; `Block` carries no parent
   hash to detect one.

## Review Focus

1. Shreds lost at the end of a block across a reconnect: the buffer looks complete, the next block starts at
   index 0. The stream's `Gap` must mark the buffer broken so nothing more is emitted from it. Test in Task 1.
2. The process joins mid-block: shreds of a block whose index 0 was never seen are never emitted. Test in Task 1.
3. Sealed blocks lag shreds by more than one block: shreds of later blocks are buffered, not dropped, and are
   emitted when the pending tip reaches them. Test in Task 2.
4. Catch-up with no shreds must not clone state per block: a sealed block is applied without a rollback when
   pending holds nothing at or after it. Test in Task 2.
5. After a rollback, later buffered blocks that were already emitted are emitted again. Test in Task 2, and the
   property test in Task 3.

---

### Task 1: `risex-order` and the shred path

**Files:**
- Create: `crates/risex-order/Cargo.toml`, `crates/risex-order/src/lib.rs`, `crates/risex-order/src/orderer.rs`
- Modify: root `Cargo.toml` (`risex-order = { path = "crates/risex-order" }` under internal dependencies)
- Test: `crates/risex-order/tests/shreds.rs`, `crates/risex-order/tests/common/mod.rs`

**Interfaces:**
- Consumes: `risex_source::{Block, TxLogs}`, `risex_source::shred::{Shred, ShredTx}`.
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum Ordered {
      /// Apply to pending.
      Tx { block: u64, timestamp: u64, tx: TxLogs },
      /// Pending no longer matches the chain from this block on: reset pending to sealed, which is at `block - 1`.
      Rollback { block: u64 },
      /// Apply to sealed. `from_shreds` is true when pending already held exactly this block.
      Seal { block: Block, from_shreds: bool },
  }
  #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
  pub struct Stats { pub shred_txs: u64, pub seals_from_shreds: u64, pub seals_from_receipts: u64,
      pub rollbacks: u64, pub broken_blocks: u64, pub timestamp_mismatches: u64, pub logless_differences: u64 }
  impl Orderer {
      /// `start` is the first block not yet in the state.
      pub fn new(start: u64) -> Self;
      pub fn on_shred(&mut self, shred: &Shred, out: &mut Vec<Ordered>);
      /// The stream reported a discontinuity before its next shred.
      pub fn on_gap(&mut self);
      pub const fn next_sealed(&self) -> u64;
      pub const fn pending_tip(&self) -> u64; // the block pending is in: all earlier blocks are fully emitted
      pub const fn stats(&self) -> &Stats;
  }
  /// The transaction of a shred as a source transaction; a failed transaction has no logs.
  pub fn tx_logs(tx: &ShredTx, tx_index: u32) -> TxLogs;
  ```
- Shred path rules:
  1. A shred of a block below `next_sealed` is ignored.
  2. A block gets a buffer only when its shred index 0 arrives. Without a buffer, the shred is ignored.
  3. A shred whose index is not the buffer's next index marks the buffer broken (`broken_blocks += 1`, once);
     a broken buffer takes no more shreds.
  4. `on_gap` marks the buffer of the highest buffered block broken.
  5. After every change, drain: while the buffer of `pending_tip` exists, is not broken, and has transactions not
     yet emitted, emit them as `Ordered::Tx` with a running `tx_index`; when all are emitted and a buffer exists
     for `pending_tip + 1`, advance `pending_tip` and continue.
- `out` is a caller-owned buffer so the hot path does not allocate per shred.

- [ ] **Step 1: Write the failing tests.** `common/mod.rs` gets `shred(block, idx, tx_seed)` (one transaction with
  one log derived from the seed, timestamp `block * 10`) and `sealed(block, &[tx_seed])`.

  | Test | Sequence (orderer started at 10) | Emitted |
  |---|---|---|
  | `shreds_of_the_start_block_are_emitted_in_order` | `(10,0) (10,1)` | two `Tx` of block 10, indexes 0 and 1 |
  | `next_block_follows_when_it_starts_at_zero` | `(10,0) (11,0)` | `Tx` 10, `Tx` 11; `pending_tip() == 11` |
  | `joining_mid_block_emits_nothing_for_that_block` | `(10,3) (10,4)` | nothing |
  | `skipped_index_breaks_the_block` | `(10,0) (10,2) (10,3)` | only the first `Tx`; `broken_blocks == 1` |
  | `gap_before_the_next_block_breaks_the_open_buffer` | `(10,0)`, `on_gap()`, `(11,0)` | the first `Tx` only: block 11 is buffered, not emitted |
  | `shred_below_the_sealed_tip_is_ignored` | `(9,0)` | nothing |
  | `failed_transaction_has_no_logs` | a shred whose receipt status is 0 with one log | `tx_logs(..).logs.is_empty()` |
  | `shred_with_two_transactions_counts_two_indexes` | `(10,0)` holding two transactions, then `(10,1)` | indexes 0, 1, 2 |

- [ ] **Step 2: Run** `rtk cargo test -p risex-order --test shreds`. Expected: FAIL to compile (crate missing).
- [ ] **Step 3: Implement.** Buffers in a `BTreeMap<u64, Buf>` with `Buf { timestamp, txs: Vec<TxLogs>,
  next_idx: u32, emitted: usize, broken: bool }`. Convert wire logs with `Log::new_unchecked`, as
  `crates/risex-source/src/record.rs` does.
- [ ] **Step 4: Run** the same command. Expected: PASS, 8 tests.
- [ ] **Step 5: Commit** `feat(order): buffer shreds and emit their transactions in chain order`.

### Task 2: The sealed path

**Files:**
- Modify: `crates/risex-order/src/orderer.rs`
- Test: `crates/risex-order/tests/seals.rs`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, thiserror::Error, PartialEq, Eq)]
  pub enum OrderError { #[error("sealed block {got} arrived, {expected} was next")] OutOfOrder { expected: u64, got: u64 } }
  impl Orderer { pub fn on_sealed(&mut self, block: Block, out: &mut Vec<Ordered>) -> Result<(), OrderError>; }
  ```
- Rules for sealed block `N` (must equal `next_sealed`), with `buf` the removed buffer of `N`:
  1. **Match**: `buf` exists, is not broken, every transaction of it was emitted, its timestamp equals the
     block's, and its log-bearing `(tx_hash, logs)` sequence equals the block's. Emit
     `Seal { block, from_shreds: true }`. If `pending_tip == N`, set it to `N + 1`.
  2. **Nothing pending**: pending holds nothing at or after `N` (`pending_tip == N` and no transaction of `N` was
     emitted). Emit a `Tx` per transaction of the block, then `Seal { from_shreds: false }`; `pending_tip = N + 1`.
  3. **Otherwise**: emit `Rollback { block: N }`, a `Tx` per transaction of the block, `Seal { from_shreds:
     false }`; `pending_tip = N + 1`; reset `emitted` to 0 in every later buffer; `rollbacks += 1`.
  4. Then `next_sealed = N + 1` and drain as in Task 1.
- Counters: `timestamp_mismatches` when rule 1 failed only on the timestamp; `logless_differences` when rule 1
  held but the full transaction lists (hash and index of every transaction) differ.

- [ ] **Step 1: Write the failing tests.**

  | Test | Sequence | Emitted by `on_sealed` |
  |---|---|---|
  | `matching_block_seals_from_shreds` | `(10,0) (11,0)`, sealed 10 | `Seal { from_shreds: true }` only |
  | `open_block_that_matches_seals_and_advances` | `(10,0)`, sealed 10 | `Seal { true }`; `pending_tip() == 11` |
  | `catch_up_without_shreds_does_not_roll_back` | sealed 10, sealed 11 | per block: `Tx`, `Seal { false }`; `rollbacks == 0` |
  | `different_logs_roll_back` | `(10,0)` seed 1, sealed 10 seed 2 | `Rollback { 10 }`, `Tx` (seed 2), `Seal { false }` |
  | `incomplete_block_rolls_back` | `(10,0)`, sealed 10 with two transactions | `Rollback`, two `Tx`, `Seal` |
  | `broken_block_with_nothing_emitted_does_not_roll_back` | `(10,3)`, sealed 10 | `Tx`, `Seal { false }` |
  | `timestamp_difference_rolls_back` | `(10,0)`, sealed 10 same logs, timestamp + 1 | `Rollback`, `Tx`, `Seal`; `timestamp_mismatches == 1` |
  | `later_blocks_are_emitted_again_after_a_rollback` | `(10,0) (11,0) (12,0)`, sealed 10 different | `Rollback`, `Tx` 10, `Seal`, then `Tx` 11 and `Tx` 12 again |
  | `buffered_future_block_is_emitted_when_the_tip_arrives` | `(12,0) (13,0)`, sealed 10, sealed 11 | after sealed 11: `Tx` of 12, then `Tx` of 13 |
  | `logless_transaction_missing_from_shreds_still_matches` | `(10,0)`, sealed 10 with a log-less transaction first | `Seal { true }`; `logless_differences == 1` |
  | `sealed_out_of_order_is_an_error` | sealed 11 | `Err(OutOfOrder { expected: 10, got: 11 })`, nothing emitted |

- [ ] **Step 2: Run** `rtk cargo test -p risex-order --test seals`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test -p risex-order`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(order): check each block against its sealed receipts`.

### Task 3: The follower

**Files:**
- Create: `crates/risex-order/src/follower.rs`; modify `lib.rs`, `Cargo.toml` (`proptest` dev-dependency)
- Test: `crates/risex-order/tests/follower.rs`

**Interfaces:**
- Produces:
  ```rust
  /// A state that transactions are applied to. Errors are the implementor's to record.
  pub trait Apply { fn apply(&mut self, block: u64, timestamp: u64, tx: &TxLogs); }
  #[derive(Debug, Clone)]
  pub struct Follower<S> { /* sealed, pending */ }
  impl<S: Apply + Clone> Follower<S> {
      pub fn new(state: S) -> Self;          // both copies start equal
      pub fn on(&mut self, item: &Ordered);  // Tx -> pending; Seal -> sealed, every tx of the block; Rollback -> pending = sealed.clone()
      pub const fn pending(&self) -> &S;
      pub const fn sealed(&self) -> &S;
  }
  ```
- [ ] **Step 1: Write the failing tests.** A test state `Trace(Vec<(u64, B256)>)` records `(block, tx_hash)` of
  every log-bearing transaction applied.
  - `rollback_restores_the_sealed_state`: apply a pending `Tx`, then `Rollback`: `pending() == sealed()`.
  - `seal_applies_every_transaction_to_sealed`.
  - Property `pending_equals_sealed_once_everything_is_sealed` (proptest, 256 cases): generate 1 to 6 blocks of 0
    to 4 transactions; derive shreds from them; then apply a random mix of faults to the shred sequence (drop a
    shred, duplicate one, change one's log, swap two neighbours, insert `on_gap`, start mid-block) and a random
    interleaving of shreds and in-order sealed blocks. Feed an `Orderer` and a `Follower<Trace>`. Assert after the
    last sealed block: `pending() == sealed()`, and `sealed()` equals the log-bearing transactions of the blocks
    in order. Assert additionally that with no fault and shreds delivered before each seal, `rollbacks == 0`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-order --test follower`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test -p risex-order`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(order): follower with a sealed and a pending state`.

### Task 4: The `follow` command

**Files:**
- Create: `bin/risex-indexer/src/follow.rs`; modify `bin/risex-indexer/src/lib.rs`, `main.rs`, `Cargo.toml`
- Test: `bin/risex-indexer/tests/follow.rs`

**Interfaces:**
- Consumes: `Orderer`, `Follower`, `Apply`; `risex_source::shred::{run_stream_with_stats, StreamConfig,
  StreamItem}`; `RpcSource`, `BlockSource`, `SourceError::NotYetAvailable`.
- Produces:
  ```rust
  /// A running hash of the log-bearing transactions applied: keccak(prev ‖ block ‖ timestamp ‖ tx_hash ‖ logs).
  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct Digest { pub txs: u64, pub hash: B256 }
  impl Apply for Digest { .. }
  #[derive(Debug, Default, serde::Serialize)]
  pub struct FollowReport { pub blocks: u64, pub stats: Stats /* flattened */, pub stream_gaps: u64,
      pub lead_ms_p50: u64, pub lead_ms_p99: u64, pub digests_equal: bool }
  /// Runs until `stop` resolves, then keeps fetching sealed blocks until every block pending holds is sealed.
  pub async fn run<B: BlockSource>(start: u64, shreds: mpsc::Receiver<StreamItem>, sealed: B,
      poll: Duration, stop: impl Future<Output = ()>) -> eyre::Result<FollowReport>;
  ```
- `lead_ms` is, per block sealed from shreds, the time from the receipt of its last shred (`StreamItem`'s receive
  instant) to the moment its sealed block was fetched: how much earlier pending had the block.
- The sealed side polls `sealed.block(next_sealed)`; on `NotYetAvailable` it sleeps `poll` (default 200 ms). Any
  other error is retried with the same sleep and logged at `warn`.
- Logging with `tracing`: `warn` for each rollback with the block number and which rule-1 condition failed,
  `info` once per 60 s with the counters. No log per transaction.
- CLI: `risex-indexer follow --config <toml> --ws <url> --rpc <url> --seconds <n> [--out <json>]`. `start` is the
  latest sealed block at launch plus one. Exit code is non-zero when `digests_equal` is false.

- [ ] **Step 1: Write the failing tests** with a `BlockSource` over a `Vec<Block>` that answers
  `NotYetAvailable` past its end, and shreds synthesized from the same blocks (one transaction per shred):
  `clean_stream_seals_every_block_from_shreds` (3 blocks; `seals_from_shreds == 3`, `rollbacks == 0`,
  `digests_equal`), `corrupted_shred_is_rolled_back_and_digests_still_agree`,
  `no_shreds_at_all_catches_up_from_receipts` (`seals_from_receipts == 3`, `rollbacks == 0`),
  `digest_ignores_logless_transactions`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-indexer --test follow`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.** One task owns the `Orderer` and the `Follower<Digest>` and selects over the shred
  channel, the sealed poll and `stop`; no lock.
- [ ] **Step 4: Run** `rtk cargo test --workspace` and `rtk cargo clippy --workspace --all-targets`. Expected:
  PASS, no warnings.
- [ ] **Step 5: Commit** `feat(indexer): follow the live stream and check every block at its seal`.

### Task 5: Mainnet run and the record

**Files:**
- Create: `docs/audit/2026-11-live-ordering.md`
- Modify: spec sections 8 and 15

- [ ] **Step 1: Run** in the background, output in the session scratchpad:

  ```bash
  cargo run --release -p risex-indexer -- follow --config config/mainnet.toml --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --seconds 600 --out <scratchpad>/follow.json
  ```

  Expected if the design holds: `digests_equal` true, about 600 blocks, nearly all sealed from shreds, rollbacks
  at or near 0. A rollback rate above a few per cent means decision 3 is wrong for this chain (for example shreds
  and receipts disagree on something systematic): triage with `superpowers:systematic-debugging`, find which
  rule-1 condition fails from the `warn` logs, and fix with a failing test first. Do not loosen the match to make
  the number look good.
- [ ] **Step 2: Write `docs/audit/2026-11-live-ordering.md`**: the counters, the lead time, every rollback with
  its cause, whether shreds carry log-less transactions (`logless_differences`), whether shred and sealed
  timestamps ever differ, what the run did not exercise (a node restart, a reconnect, a reorg), and the reproduce
  command.
- [ ] **Step 3: Update the spec.** Section 8: the three decisions above with the measured rollback rate. Section
  15: sealed-block reorgs are not handled; wiring the reducer state into the follower waits for the bootstrap
  plan, because a state needs a full start state to be applied live.
- [ ] **Step 4: Commit** `docs(audit): live ordering against mainnet shreds`.

## Out of this plan

- `impl Apply` for the reducer `State` and a live shadow run of the reducer: needs the full-state bootstrap.
- Snapshots, the delta ring, views, metrics export.
- Patching fields from a shred's storage diff, and comparing reducer output with shred storage diffs.
- Detecting a reorg of a sealed block.
