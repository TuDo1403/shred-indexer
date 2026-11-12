# Bootstrap, Snapshot and Shadow Run Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Import the whole perps state at one block, save and load it as a snapshot, and prove the reducer end to
end: a state carried over every transaction of a window must equal a fresh import at the window's end, first on the
recorded blocks and then live from shreds.

**Architecture:** `risex-audit bootstrap` reads every field of `State` from raw storage at one block through the
existing `Storage` trait and writes a snapshot. A new crate `risex-store` owns the snapshot file. `risex-audit
shadow` applies recorded blocks to a snapshot and writes the resulting snapshot; `risex-audit diff-snapshots`
compares two. `risex-indexer run` loads a snapshot into plan 6's `Follower` and follows the chain live.

**Tech Stack:** Rust 2024, alloy 2, serde, `bincode` 2 (serde mode) as the one new dependency.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` sections 10, 11a, 12.
**Inventory:** `docs/audit/bootstrap-fields.md` lists each field's storage path and how its keys are enumerated.

**Branch:** `feat/bootstrap`, cut from `feat/mark-margin` once plan 5 is finished there. Task 5 also needs plan
6's branch `tudo/live-order-6277b5`; merging it in is the user's call and is asked before Task 5.

## Global Constraints

- Every read of one import is at one block number. The first block applied on top of a snapshot is that block + 1.
- Raw storage only, through `Storage` (`RpcStorage` on chain, `MapStorage` in tests). No `eth_call` in the import.
- Never guess: a field the import cannot read is left absent in a way the reducer reports (`Inexact`, a market
  without a book), never filled with a default that looks real.
- One decoder per stored struct. The verifier's `Seeder` and the import decode a position, a market, a funding
  state and a balance with the same function.
- `risex-state` stays pure. `risex-store` does file I/O and nothing else.
- Historical data: archive RPC `https://archive.rpc.risechain.com`; subgraph first for event history. No log scans
  on the public RPC. No personal or project-identifying data in requests.
- Serena for code, `rtk` for shell. Commits unsigned (`git commit --no-gpg-sign`), Conventional Commits, no AI
  attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.

## Decisions in this plan

1. **The bootstrap is a command of `risex-audit`**, not a new `risex-bootstrap` binary: the importers, the layout
   and the roots already live there. The snapshot file is the only interface to the indexer.
2. **Snapshots are bincode, not compressed.** The spec asks for zstd. The mainnet state is small (about 25,000
   users); compression is added when a snapshot is large enough to matter. Task 1 measures the size.
3. **Positions are found by scanning the second position slot of every (market, user).** Leverage and margin mode
   survive a flat position and the active-market bitmaps do not cover them, so the bitmaps cannot be the
   enumeration. The first slot and the gap slot are read only where the second slot is non-zero. This rests on
   "second slot zero implies no position and no gap", which the smoke test in Task 2 samples.
4. **A market whose book import fails** (a legacy queue entry, for example) is imported without a book and
   listed. The reducer then handles it from fill events alone, as it does today.
5. **On a reducer error the shadow run records it and continues.** Stop-and-re-seed is the production policy
   (spec section 15); a verification run has to see everything that goes wrong.

## Review Focus

1. An account that set leverage or Isolated mode in a market and is flat there now: the import must keep both.
   Test in Task 2.
2. A relayer fee tier is keyed by address and cannot be enumerated from storage. The set of relayers comes from
   event history; a relayer missed there has no tier in the snapshot. Task 2 states how the set is built and
   counts it.
3. A snapshot written by one reducer version and read by another must be refused, not misread. Test in Task 1.
4. A window with a liquidation flip or a market without a book leaves known-inexact positions: the state
   comparison must exclude exactly those and report how many, not hide other differences. Test in Task 3.
5. The live run starts from a snapshot that is thousands of blocks old: catch-up from receipts must not roll back
   per block and must finish before the comparison block is chosen. Covered by plan 6's rule; asserted in Task 5.

---

### Task 1: Serializable state and `risex-store`

**Files:**
- Modify: `crates/risex-state` (`serde` dependency; `Serialize`/`Deserialize` on `State` and every type it
  holds: `Contracts`, `Market`, `Funding`, `FeeTier`, `CustomFee`, `Position`, `MarginMode`, `Book`, `Level`,
  `Segment`, `Order`, `Oracle`, `Feed`, `MarketOracle`, `GapBook`, `Gaps`, `Side`, the id types, `Inexact`, the
  transaction-scoped helpers)
- Create: `crates/risex-store/Cargo.toml`, `src/lib.rs`; root `Cargo.toml` (`risex-store`, `bincode`)
- Test: `crates/risex-store/tests/snapshot.rs`

**Interfaces:**
- Produces:
  ```rust
  pub const SCHEMA_VERSION: u32 = 1;
  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct Header { pub schema: u32, pub reducer: String, // risex-state's CARGO_PKG_VERSION + contracts tag "v0.1.30"
      pub chain_id: u64, pub block: u64, pub block_hash: B256, pub timestamp: u64, pub checksum: B256 } // keccak of the body
  #[derive(Debug, thiserror::Error)]
  pub enum StoreError { Io(..), Decode(..), Schema { found: u32 }, Reducer { found: String }, Checksum }
  pub fn write(path: &Path, chain_id: u64, block: u64, block_hash: B256, timestamp: u64, state: &State)
      -> Result<Header, StoreError>;            // writes to `path.tmp`, then renames
  pub fn read(path: &Path) -> Result<(Header, State), StoreError>;
  pub fn reducer_version() -> String;
  ```
- File layout: `u32` little-endian header length, bincode header, bincode body. The checksum is over the body
  bytes. `read` checks schema, reducer version and checksum in that order before decoding the body.
- Look up the bincode 2 serde API in its documentation (Context7) before writing; do not rely on memory of
  bincode 1.

- [ ] **Step 1: Write the failing tests.** `round_trip_preserves_the_state` (a state with one market, one
  position, one balance, one book with a level and a segment, one feed, one gap; `read` returns an equal `State`
  and the header's block, hash and timestamp), `flipped_body_byte_fails_the_checksum`,
  `other_reducer_version_is_refused` (rewrite the header with `reducer = "0.0.0+other"`),
  `other_schema_is_refused`, `truncated_file_is_a_decode_error`, `write_leaves_no_partial_file` (the `.tmp` file
  is gone after a successful write).
- [ ] **Step 2: Run** `rtk cargo test -p risex-store`. Expected: FAIL to compile (crate missing).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(store): snapshot file for the reducer state`.

### Task 2: Import the whole state

**Files:**
- Create: `bin/risex-audit/src/decode.rs` (the shared decoders), `bin/risex-audit/src/bootstrap.rs`
- Modify: `bin/risex-audit/src/verify.rs` (`Seeder` uses `decode.rs`), `import.rs` (reuse `Reader`), `lib.rs`,
  `main.rs`, `Cargo.toml` (`risex-store`)
- Modify: `crates/risex-state/src/state.rs` (seeding setters the import needs and `State` lacks: fee tiers,
  default fees, market fee tiers, relayer fee tiers; iterators over positions, balances, markets for Task 3)
- Test: `bin/risex-audit/tests/bootstrap.rs`

**Interfaces:**
- Consumes: `Storage`, `ImportCtx`, `locate`, `import_book`, `import_oracle`, `import_gaps`, `oracle_market_count`.
- Produces:
  ```rust
  /// Reads a word that may be absent (a pre-state) or always present (storage).
  pub trait Words { fn word(&self, contract: &Address, slot: U256) -> Option<U256>; }
  pub fn decode_position(slot0: U256, slot1: U256) -> Position;   // and decode_market, decode_funding, decode_fee_tier
  #[derive(Debug, Default, Serialize)]
  pub struct ImportReport { pub users: u32, pub markets: u16, pub positions: u64, pub nonzero_positions: u64,
      pub balances: u64, pub books: u16, pub books_failed: Vec<(u16, String)>, pub gaps: u64,
      pub fee_tiers: u64, pub relayers: u64, pub requests: u32, pub seconds: u64 }
  pub fn import_state(storage: &mut impl Storage, ctx: &BootstrapCtx<'_>) -> eyre::Result<(State, ImportReport)>;
  pub struct BootstrapCtx<'a> { pub import: ImportCtx<'a>, pub contracts: Contracts,
      pub tokens: &'a [(Address, u8)], pub relayers: &'a [Address] }
  ```
- What `import_state` reads, in this order (paths in `docs/audit/bootstrap-fields.md`):
  1. Registry: the user counter, then each id's address (`s_packedAddresses`; read its packing from the layout
     and the v0.1.30 source). `State::register` for each.
  2. Markets: `oracle_market_count` gives the count; config, open interest and funding per market with the
     shared decoders. Step size and step price come from the book config.
  3. Positions: the second position slot of every (market, user); where non-zero, the first slot and the gap
     slot. `nonzero_positions` counts sizes that are not zero.
  4. Balances: `Token.balance[token][user]` for each configured token and every user. Token decimals from config.
  5. Fee tiers: default fees, each market's tier, each user's tier, and each relayer in `ctx.relayers`.
  6. Oracle (`import_oracle`), then per market the book (`import_book`; a failure goes to `books_failed` and the
     market gets no book), and `set_gaps_complete` for every market.
- CLI: `risex-audit bootstrap --config --roots --layout --rpc --block <n> [--relayers <file>] --out <snapshot>`,
  printing the `ImportReport` as JSON. The block hash and timestamp for the header come from the block header.
  Relayers: one address per line. Build the file from the subgraph: every address ever named by the event that
  sets a relayer fee tier (find the event in `risex-abi` and the query in the subgraph schema); say in the
  results document how many there were and that the set is only as complete as the subgraph.

- [ ] **Step 1: Write the failing tests** with `MapStorage`, words placed with `locate`:
  `flat_position_keeps_leverage_and_mode` (second slot holds leverage 7 and Isolated, first slot zero: the state's
  position has both and size 0), `zero_second_slot_reads_nothing_else` (the first slot and gap slot of that
  account are never requested: count requests through a wrapping `Storage`), `registry_maps_both_directions`,
  `market_with_a_failing_book_is_imported_without_one` (a legacy entry in the level queue: the market exists,
  `book(m)` is `None`, `books_failed` names it), `balances_and_fee_tiers_are_imported`,
  `seeder_and_import_decode_a_position_identically` (the same two words through `Seeder` and through
  `import_state` give equal `Position`s).
- [ ] **Step 2: Run** `rtk cargo test -p risex-audit --test bootstrap`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.** Move the field decoding out of `Seeder` into `decode.rs` first and keep the
  verifier's tests green, then build the import on it.
- [ ] **Step 4: Run** `rtk cargo test --workspace` and `rtk cargo clippy --workspace --all-targets`. Expected:
  PASS, no warnings.
- [ ] **Step 5: Mainnet smoke test** (`#[ignore]`, run by hand at block 26,708,333): for 2,000 (market, user)
  pairs whose second position slot is zero, chosen with a fixed seed, the first slot and the gap slot are zero
  (decision 3). If one is not, stop: the enumeration is wrong and the plan needs a ruling.
- [ ] **Step 6: Commit** `feat(audit): import the whole state at one block and write it as a snapshot`.

### Task 3: Compare two states

**Files:**
- Create: `bin/risex-audit/src/statediff.rs`; modify `replay.rs` (reuse `diff_books`, `diff_gaps`,
  `diff_oracle`), `main.rs`
- Test: `bin/risex-audit/tests/statediff.rs`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, Serialize, PartialEq, Eq)]
  pub struct StateDiff { pub area: &'static str, // "position", "balance", "market", "book", "gaps", "oracle", "fee", "registry"
      pub key: String, pub field: String, pub left: String, pub right: String }
  pub struct DiffSummary { pub compared: BTreeMap<&'static str, u64>, pub different: BTreeMap<&'static str, u64>,
      pub excluded_inexact: u64 }
  /// `inexact` are the (market, user) pairs the left state's run reported; their positions and the balances of
  /// those users are excluded and counted.
  pub fn diff_states(left: &State, right: &State, inexact: &[(u16, u32)]) -> (Vec<StateDiff>, DiffSummary);
  ```
- A key present on one side only is a difference, except a position that is all-zero on the side that has it.
- CLI: `risex-audit diff-snapshots <left> <right> [--inexact <jsonl>] --out <jsonl>`; prints the summary; exit
  code 1 when anything differs.

- [ ] **Step 1: Write the failing tests.** `equal_states_have_no_difference`,
  `position_field_difference_is_named` (`area == "position"`, `field == "quote"`),
  `missing_zero_position_is_not_a_difference`, `missing_nonzero_position_is_a_difference`,
  `inexact_pair_is_excluded_and_counted`, `inexact_exclusion_does_not_hide_another_user`,
  `book_present_on_one_side_only_is_a_difference`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-audit --test statediff`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(audit): compare two snapshots field by field`.

### Task 4: Shadow the recorded window

**Files:**
- Modify: `crates/risex-state/src/reduce.rs` (`State::apply_tx`), `bin/risex-audit/src/` (`shadow.rs`, `main.rs`)
- Create: `docs/audit/2026-11-bootstrap-shadow.md`
- Test: `crates/risex-state/tests/apply_tx.rs`, `bin/risex-audit/tests/shadow.rs`

**Interfaces:**
- Produces:
  ```rust
  impl State {
      /// Decodes and applies every log of one transaction, then `end_tx`. Logs that do not decode are skipped.
      /// Returns the errors; an error does not stop the remaining logs.
      pub fn apply_tx(&mut self, logs: &[Log]) -> Vec<ReduceError>;
      pub fn take_inexact(&mut self) -> Vec<(u16, u32, Inexact)>;
  }
  ```
- CLI: `risex-audit shadow --snapshot <in> --dir recordings --from <a> --to <b> --out-snapshot <out> --out <dir>`.
  It requires `in`'s block to be `a - 1`, calls `begin_block` per block and `apply_tx` per transaction with
  `FileSource`, writes `errors.jsonl` (block, tx, error) and `inexact.jsonl` (block, tx, market, user, reason),
  and writes the final state as a snapshot at block `b`. No network.

- [ ] **Step 1: Write the failing tests.** `apply_tx_applies_logs_in_order_and_ends_the_transaction` (a taker
  fill followed by its `PlaceOrder`: the position moved and the transaction-scoped lists are empty),
  `apply_tx_returns_the_error_and_continues` (an event of an unknown market, then a deposit: one error, the
  balance changed), `shadow_refuses_a_snapshot_at_the_wrong_block`, `shadow_writes_the_snapshot_at_the_end_block`.
- [ ] **Step 2: Run** `rtk cargo test --workspace`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and clippy. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `feat(audit): shadow recorded blocks from a snapshot`.
- [ ] **Step 6: Mainnet run**, long steps in the background, files in the session scratchpad:

  ```bash
  cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block 26708333 --relayers <scratchpad>/relayers.txt --out <scratchpad>/a.snap
  ```
  ```bash
  cargo run --release -p risex-audit -- shadow --snapshot <scratchpad>/a.snap --dir recordings --from 26708334 --to 26708573 --out-snapshot <scratchpad>/b.snap --out <scratchpad>/shadow
  ```
  ```bash
  cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block 26708573 --relayers <scratchpad>/relayers.txt --out <scratchpad>/c.snap
  ```
  ```bash
  cargo run --release -p risex-audit -- diff-snapshots <scratchpad>/b.snap <scratchpad>/c.snap --inexact <scratchpad>/shadow/inexact.jsonl --out <scratchpad>/diff.jsonl
  ```

  Expected if the reducer is right: 0 reducer errors, 0 differences outside the excluded inexact pairs. Each
  import is expected to take 60 to 90 minutes: about 1.4 million position slots at the measured rate of about 7
  batches of 100 per second (35 minutes), plus 54 books at about 40 seconds each (36 minutes), plus balances and
  fee tiers. Record the real time and request count. Any difference is triaged with
  `superpowers:systematic-debugging` and fixed with a failing test first; a difference that cannot be resolved
  is reported with its evidence, and the comparison is not weakened.
- [ ] **Step 7: Write `docs/audit/2026-11-bootstrap-shadow.md`**, sections 1 to 3: the import reports (sizes,
  time, books that failed and why, relayers found), the shadow result (transactions applied, errors, inexact by
  reason, differences by area), and the snapshot size on disk. Commit `docs(audit): bootstrap and shadow of the
  recorded window`.

### Task 5: Run the reducer live

Needs `tudo/live-order-6277b5` merged into this branch. Ask the user before merging; if they decline, stop after
Task 4 and report.

**Files:**
- Create: `bin/risex-indexer/src/run.rs`; modify `main.rs`, `lib.rs`, `Cargo.toml` (`risex-state`, `risex-store`)
- Modify: `docs/audit/2026-11-bootstrap-shadow.md`, spec sections 10, 11a, 15
- Test: `bin/risex-indexer/tests/run.rs`

**Interfaces:**
- Consumes: `Orderer`, `Follower`, `Apply` (plan 6), `risex_store::{read, write}`, `State::apply_tx`.
- Produces:
  ```rust
  /// The reducer state as a followed state. Errors and inexact reports accumulate with their block.
  #[derive(Debug, Clone)]
  pub struct Reducer { pub state: State, pub errors: u64, pub last_block: u64 }
  impl Apply for Reducer { .. } // begin_block when the block changes, then apply_tx
  ```
- CLI: `risex-indexer run --config --snapshot <in> --ws <url> --rpc <url> --seconds <n> --out-snapshot <out>`.
  Start block is the snapshot's block + 1. After `stop`, the sealed side drains as in `follow`, and the **sealed**
  state is written as a snapshot at its last block, with that block's hash and timestamp. Logs: `info` when
  catch-up reaches the live tip (blocks applied, seconds), `warn` per rollback and per reducer error (block,
  transaction, error), `info` once per 60 s with counters.
- `errors` counted on the sealed copy are the run's reducer errors; the pending copy's are not reported twice.

- [ ] **Step 1: Write the failing tests** with the block-vector `BlockSource` and synthesized shreds from plan 6's
  tests: `reducer_applies_a_deposit_through_the_follower` (sealed and pending balances both changed),
  `rollback_restores_the_reducer_state`, `run_writes_the_sealed_state_at_its_last_block`,
  `catch_up_from_an_old_snapshot_does_not_roll_back`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-indexer --test run`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and clippy. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `feat(indexer): run the reducer live from a snapshot`.
- [ ] **Step 6: Live run.** Bootstrap at the latest sealed block `S` (archive RPC, `--block S`). Then
  `risex-indexer run --snapshot s.snap --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --seconds
  1800 --out-snapshot e.snap`; it catches up the blocks that passed during the import, then follows shreds. Read
  the end block `E` from `e.snap`'s header, bootstrap again at `E`, and `diff-snapshots e.snap <import at E>`
  with the run's inexact list. Expected: 0 reducer errors, 0 differences outside the excluded pairs. Triage as
  in Task 4.
- [ ] **Step 7: Finish the results document** (live section: blocks caught up and how long, blocks followed,
  seals from shreds, rollbacks, reducer errors, inexact by reason, differences by area, what the window did not
  exercise) and update the spec: section 10 (bincode, no compression yet, measured size), 11a (the bootstrap is
  `risex-audit bootstrap`, measured time, the enumeration of decision 3), 15 (close what closed, keep what did
  not). Commit `docs(audit): live shadow run from a snapshot`.

## Out of this plan

- Periodic snapshots while running, snapshot retention, a state hash across machines.
- Views for the risk bot (margin per account, liquidation candidates), the delta ring, metrics export.
- Stop-and-re-seed on a divergence in production; this plan only reports divergences.
- Speeding up the import (parallel markets, a larger batch) beyond what the hour-long runs need.
