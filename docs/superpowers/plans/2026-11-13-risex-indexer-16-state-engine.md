# State Engine and Start-up from the Log Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the state as of any sealed block or any transaction inside it, from the event log, and let the indexer start from the log in seconds instead of importing the chain's state for 16 minutes.

**Architecture:** A new crate, `risex-history`, sits on `risex-log` (plan 15) and `risex-store`. It keeps three things beside the log: anchors (full states imported from the chain, kept for good, the starting values the log cannot give), history snapshots (derived states written once an hour by whoever is replaying, live or offline), and a small coverage file saying where state exists and where it stops. `state_at(block, tx)` loads the newest valid state at or before the point and replays the log up to it. The live indexer writes history snapshots off its loop and, at start, takes the newest state it can reach and replays the log to its end before it follows the chain. This is step 2 of `docs/superpowers/specs/2026-11-13-history-design.md`.

**Tech Stack:** Rust 1.96 (edition 2024), `risex-log`, `risex-store`, `risex-state`, `zstd` (already a dependency after plan 15).

**Spec:** `docs/superpowers/specs/2026-11-13-history-design.md` (sections 5, 6.2, 7, 8). Built on plan 15 (`2026-11-13-risex-indexer-15-event-log.md`): its `Reader`, `LoggedBlock::to_block`, the writer and `risex-audit shadow --log`.

## Global Constraints

- The live path is not slower: 15 interleaved replays against `main` (median `apply_micros_total` not above), and a 20-minute mainnet run beside the last run's latency table. The one new cost on the loop is one copy of the sealed state per history snapshot (about 3 ms, once an hour by default); it must show nowhere else. A slowdown that repeats stops the plan until its cause is found (`/usr/bin/sample`) and removed.
- A state the engine returns is exact or it is not returned: a gap in the log, a state range that has ended, or a snapshot it cannot trust gives an error that names the block, never a partial replay.
- An anchor is never deleted or rewritten by any command of this plan. History snapshots and the coverage file may be deleted and are rebuilt.
- The reducer (`crates/risex-state`) is not changed. One apply routine is shared by `shadow`, the engine and start-up, so they cannot drift.
- `cargo test --workspace` passes; `cargo clippy --workspace --all-targets -- -D warnings` is clean. No new dependency.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged.

## Layout on disk

Under the log directory of plan 15 (`<dir>`):

| Path | What | Lifetime |
|---|---|---|
| `segments/`, `open.rxl` | the event log | plan 15 |
| `anchors/<block>.snap` | a state imported from the chain, as of the end of `<block>`, in the `risex-store` format | kept for good |
| `snapshots/<block>.snap.zst` | a derived state as of the end of `<block>`, the `risex-store` file compressed | derived |
| `coverage.json` | the anchors' blocks, and every stop: `{ "block": n, "cause": "…" }` meaning state ends at `n - 1` | derived from anchors and runs |

A **state range** is: from an anchor's block, through the last block the log holds without a gap after it, cut at the first stop after the anchor, or at the block before the next anchor.

## Review Focus

1. `state_at(block, Some(i))` in the middle of a block: the block's time is set once, the stored transactions with index at most `i` are applied in order, the later ones are not. An `i` past the block's last transaction is the whole block; an `i` that names a transaction the log does not store (it had no tracked log) gives the state after the last stored one before it.
2. A history snapshot written by another reducer build is not used: the engine falls back to an older valid one or to the anchor, and says in its answer how far it replayed. An anchor of another crate version with the same contracts tag and state revision is used; an anchor of another state revision is an error that names the file and both revisions.
3. A gap in the log between the state it starts from and the point asked for: an error naming the first missing block, even if the point itself is in a later segment.
4. Start-up chooses among the indexer's own last snapshot and what history can reach. Its own snapshot may be newer than the log's end (the log dropped blocks) or older (it was not written for a while); the log may have a gap after it. In every case the state taken is one that is exact, and when it cannot be reproduced from an existing anchor through the log it is registered as a new anchor.
5. After a stop (a reducer error, or a new market whose grid was not confirmed), nothing replays through the stop block: `state_at` past it is an error, and start-up does not carry a state across it.

---

### Task 1: One apply routine, anchors, coverage

**Files:**
- Create: `crates/risex-history/{Cargo.toml,src/lib.rs,src/apply.rs,src/coverage.rs,src/files.rs}`; add `risex-history` to the workspace
- Modify: `crates/risex-store/src/lib.rs` (a second reader), `bin/risex-audit/src/shadow.rs` (use the shared routine)
- Test: `crates/risex-history/tests/{apply.rs,coverage.rs}`, `crates/risex-store/tests/`

**Interfaces:**

```rust
// risex-store
/// Reads a snapshot written by any reducer build of the same contracts tag and state revision.
/// `read` stays as it is: the exact build only.
pub fn read_compatible(path: &Path) -> Result<(Header, State), StoreError>;

// risex-history::apply
/// Applies `block` to `state` as the live reducer does: the block's time first, then each transaction in order,
/// stopping after the last one whose index is at most `upto` (all of them when `None`).
/// Returns the reducer errors, each with its transaction index.
pub fn apply_block(state: &mut State, block: &Block, upto: Option<u32>) -> Vec<(u32, String)>;

// risex-history::files
pub fn add_anchor(dir: &Path, snapshot: &Path) -> Result<u64, HistoryError>;        // copies it to anchors/<block>.snap; refuses a second anchor at the same block with other content
pub fn write_snapshot(dir: &Path, chain_id: u64, block: (u64, B256, u64), state: &State) -> Result<PathBuf, HistoryError>; // temp file, sync, rename
pub fn record_stop(dir: &Path, block: u64, cause: &str) -> Result<(), HistoryError>;

// risex-history::coverage
pub struct Coverage { /* anchors, stops */ }
impl Coverage {
    pub fn load(dir: &Path) -> Result<Self, HistoryError>;       // a missing file is rebuilt from anchors/ with no stops
    /// Inclusive state ranges, ascending, given what the log holds.
    pub fn state_ranges(&self, log: &[(u64, u64)]) -> Vec<StateRange>;
}
pub struct StateRange { pub anchor: u64, pub last: u64 }

pub enum HistoryError {
    NoState { block: u64, why: String },
    Log(LogError), Store(StoreError), Io(std::io::Error),
    Reducer { block: u64, tx_index: u32, error: String },
    Anchor { path: PathBuf, why: String },
}
```

`risex-audit shadow` keeps its report and its timing of each transaction, and applies through `apply_block`'s logic (the timing loop may call the per-transaction part directly; what must be shared is the order: block time, then transactions).

- [ ] **Step 1: Write the failing tests:**

```rust
// apply.rs
#[test] fn the_whole_block_equals_what_shadow_applies()         // fixture snapshot + fixture block: state == the reducer driven as today
#[test] fn upto_stops_after_that_transaction()                  // Review Focus 1: apply upto Some(i), then the rest by hand == the whole block
#[test] fn upto_past_the_last_transaction_is_the_whole_block()
#[test] fn upto_between_two_stored_transactions_applies_the_earlier_ones()
#[test] fn an_empty_block_still_moves_the_block_time()

// coverage.rs
#[test] fn a_range_runs_from_its_anchor_to_the_end_of_contiguous_log()   // anchor 99, log (100, 250): range 99..=250
#[test] fn a_gap_in_the_log_ends_the_range()                             // log (100, 150), (200, 250): range 99..=150
#[test] fn a_stop_ends_the_range_at_the_block_before()                   // stop at 180: range 99..=179
#[test] fn a_second_anchor_starts_a_second_range()                       // anchors 99 and 199, stop 180: 99..=179 and 199..=250
#[test] fn an_anchor_the_log_does_not_follow_is_a_range_of_one_block()

// risex-store
#[test] fn read_compatible_accepts_another_crate_version_of_the_same_revision() // Review Focus 2
#[test] fn read_compatible_refuses_another_state_revision_naming_both()
```

- [ ] **Step 2: Run them.** Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite and clippy.** The replay through `shadow` still ends in the same state as before the change (`diff-snapshots`: 0 different).
- [ ] **Step 5: Commit.** `feat(history): anchors, coverage and one apply routine`

---

### Task 2: `state_at`

**Files:**
- Create: `crates/risex-history/src/engine.rs`
- Test: `crates/risex-history/tests/engine.rs`

**Interfaces:**

```rust
pub struct History { /* dir, risex_log::Reader, Coverage, a cache of the last 8 end-of-block states */ }
pub struct StateAt {
    pub state: State,
    pub block: u64, pub hash: B256, pub timestamp: u64,
    /// The last transaction applied; `None` when the block was applied whole.
    pub tx_index: Option<u32>,
    /// Where the replay started (an anchor's or a snapshot's block) and how many blocks it applied.
    pub from: u64, pub replayed: u64,
}
impl History {
    pub fn open(dir: &Path) -> Result<Self, HistoryError>;
    pub fn state_ranges(&self) -> Vec<StateRange>;
    /// The state after transaction `tx_index` of `block`, or after the whole block.
    pub fn state_at(&self, block: u64, tx_index: Option<u32>) -> Result<StateAt, HistoryError>;
    /// The newest state history can reach: the last block of the last state range.
    pub fn latest(&self) -> Result<StateAt, HistoryError>;
    /// Writes the history snapshots a state range lacks, one at every multiple of `every` blocks, by one replay
    /// from the range's anchor. Returns how many it wrote. A reducer error ends it there and records a stop.
    pub fn fill_snapshots(&self, every: u64) -> Result<u64, HistoryError>;
}
```

Rules: the start of a replay is the newest of (a) the range's anchor, (b) a history snapshot inside the range that `risex_store::read` accepts (the exact build), (c) a cached state, at or before the block before the one asked for. A snapshot that fails to read for any reason is skipped with one `warn!`, not fatal. A reducer error during a replay inside a state range is `HistoryError::Reducer`: the range claimed state it does not have.

- [ ] **Step 1: Write the failing tests** (a log packed from the fixture blocks with `risex-log`, the fixture snapshot as anchor):

```rust
#[test] fn the_state_at_a_block_equals_a_replay_to_it()
#[test] fn the_state_at_a_transaction_then_the_rest_equals_the_block()   // Review Focus 1
#[test] fn a_snapshot_shortens_the_replay_and_changes_nothing()          // with and without snapshots: same state, `from` differs
#[test] fn a_snapshot_of_another_build_is_skipped()                      // Review Focus 2: a file with another reducer string
#[test] fn a_damaged_snapshot_is_skipped()
#[test] fn a_block_before_the_first_anchor_has_no_state()
#[test] fn a_gap_before_the_block_is_an_error_naming_the_first_missing_block() // Review Focus 3
#[test] fn a_block_past_a_stop_has_no_state()                            // Review Focus 5
#[test] fn fill_snapshots_writes_one_per_interval_and_is_idempotent()
#[test] fn latest_is_the_end_of_the_last_range()
```

- [ ] **Step 2: Run them.** Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite and clippy.**
- [ ] **Step 5: Commit.** `feat(history): the state at any block or transaction`

---

### Task 3: The live indexer writes history and starts from it

**Files:**
- Modify: `bin/risex-indexer/src/run.rs` (`RunPaths`, `RunOptions`, `RunReport`, `run`), `bin/risex-indexer/src/main.rs` (`--history-every`, `--snapshot` becomes optional when `--log` is given), `bin/risex-indexer/Cargo.toml`
- Create: `bin/risex-indexer/src/start.rs`
- Test: `bin/risex-indexer/tests/{run.rs,start.rs}`

**Interfaces:**
- `RunOptions::history_every: u64` (default 3,600; 0 writes none). At a seal of a block whose number is a multiple of it, and only when a log is set, `run` copies the sealed state and writes `snapshots/<block>.snap.zst` on a blocking task, as the periodic snapshot is written. `RunReport` gains `history_snapshots_written`, `history_snapshot_failures`.
- When a run ends itself (`stopped_on`), it calls `record_stop` with the block and the cause.
- `pub fn choose_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Start>` in `start.rs`, with `pub struct Start { pub header: Header, pub state: State, pub from: StartFrom, pub replayed: u64 }` and `enum StartFrom { Own, History }`:
  1. Candidates: the indexer's own snapshot (`--snapshot`, if the file exists and reads), and `History::latest()` (if a log is given and it has a state range).
  2. If both exist and the own snapshot's block is inside a state range, the newer of the two is taken; history's is at least as new, since it replays to the log's end.
  3. If the own snapshot is newer than every state range's end, or outside every range, it is taken and registered as an anchor (`add_anchor`) before the run starts: the log cannot reproduce it.
  4. If only one exists, it is taken; an own snapshot with a log given is registered as an anchor when no range holds its block.
  5. If neither exists: an error that says to import with `risex-audit bootstrap`.
- `run` takes the chosen `Start` instead of reading `RunPaths::snapshot` itself; the check of the start block's hash against the endpoint stays.
- The log line at start says which was taken, its block, and how many blocks were replayed in how long.

- [ ] **Step 1: Write the failing tests:**

```rust
// start.rs (Review Focus 4)
#[test] fn with_only_an_own_snapshot_it_is_taken_and_becomes_an_anchor()
#[test] fn history_ahead_of_the_own_snapshot_is_taken()                 // own at 105, log through 120: start at 120, replayed 15
#[test] fn an_own_snapshot_past_the_logs_end_is_taken_and_becomes_an_anchor() // own at 130, log through 120
#[test] fn an_own_snapshot_after_a_gap_is_taken_and_becomes_an_anchor() // log (100,110) and (115,120), own at 118
#[test] fn nothing_to_start_from_says_to_import()
#[test] fn a_stop_is_not_replayed_through()                             // Review Focus 5: stop at 112, own at 105: start at 111

// run.rs
#[tokio::test] async fn a_run_writes_a_history_snapshot_at_each_multiple()   // history_every 2 over 6 blocks: three files, each equal to state_at of its block
#[tokio::test] async fn a_run_that_stops_itself_records_the_stop()
#[tokio::test] async fn a_run_started_from_history_ends_equal_to_one_started_from_its_own_snapshot()
```

- [ ] **Step 2: Run them.** Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite and clippy.**
- [ ] **Step 5: Commit.** `feat(indexer): write history snapshots and start from the log`

---

### Task 4: Commands

**Files:**
- Create: `bin/risex-audit/src/history.rs`; modify `bin/risex-audit/src/{lib.rs,main.rs}`, `bin/risex-audit/Cargo.toml`
- Test: `bin/risex-audit/tests/history.rs`

**Interfaces:**
- `risex-audit history anchor --log <dir> --snapshot <file>`
- `risex-audit history snapshots --log <dir> [--every <n>]` — `fill_snapshots`
- `risex-audit history state-at --log <dir> --block <n> [--tx <i>] --out-snapshot <file>` — writes the state in the `risex-store` format, so `diff-snapshots` compares it; prints `from`, `replayed` and the time taken
- `risex-audit history status --log <dir>` — JSON: anchors, stops, state ranges, the log's coverage and gaps, the number and bytes of history snapshots

- [ ] **Step 1: Write the failing test:** pack the fixture blocks, add the fixture snapshot as anchor, `snapshots --every 2`, `state-at` the last block, and compare with `shadow --log` over the same range (`diff_states`: equal); `status` reports one range.
- [ ] **Step 2 to 4:** run, implement, suite and clippy.
- [ ] **Step 5: Commit.** `feat(audit): history commands`

---

### Task 5: Proof

**Files:**
- Create: `docs/audit/2026-11-state-engine.md`
- Modify: `docs/superpowers/specs/2026-11-13-history-design.md` (section 12: replay speed from disk is now measured), the older spec's sections on snapshots and bootstrap (start-up from the log)

- [ ] **Step 1: Offline, on `recordings/replay-26946853`.** Pack the 1,000 blocks; anchor `start.snap`; `history snapshots --every 100`. Then:
  - `state-at` the last block against `shadow --dir` over the range: 0 different.
  - For five blocks spread over the range and, in each, a transaction index in the middle: `state-at --tx`, then apply the rest of the block (a `shadow` from that state over that one block is not possible mid-block: use the test helper from Task 2 in an ignored test that takes the log directory from an environment variable) and compare with `state-at` of the whole block: 0 different.
  - **Replay speed from disk** (the design's open item): `state-at` the last block with no snapshots (a 1,000-block replay) and with them (at most 100): wall time, blocks and transactions per second, split into reading and decoding segments and the reducer. Ten runs each.
- [ ] **Step 2: The replay is not slower.** Fifteen interleaved replays (`shadow --dir`), `main` against the branch.
- [ ] **Step 3: Mainnet.** A fresh `risex-audit bootstrap`; `risex-indexer run --log <dir> --history-every 300 --snapshot-every 600` for 25 minutes after `caught up`, SIGTERM. Expected: exit 0, 0 reducer errors, `states_equal` true, about five history snapshots, the start snapshot registered as the anchor. The latency table beside the last run's.
- [ ] **Step 4: Time travel equals the chain.** Pick a block about the middle of the run that is not a multiple of 300. `risex-audit history state-at` it. Import the chain's state at that same block with `risex-audit bootstrap --block <it>` on the archive node. `diff-snapshots`: 0 different. This is the proof that a state from the past is the state the chain had.
- [ ] **Step 5: Start-up from the log.** Move the indexer's own end snapshot away. Start `risex-indexer run --log <dir>` with no `--snapshot`. Record: which start was chosen, blocks replayed, seconds from process start to the `running from` line and to `caught up`. Run 5 minutes, SIGTERM: exit 0, `states_equal` true. Then a fresh import at its end block and `diff-snapshots`: 0 different. Beside it, for comparison, the 16 minutes an import takes.
- [ ] **Step 6: Write the document:** the offline proof and the replay speed; the mainnet run and its latency; the time-travel proof; the start-up times; the size of an hour's history (log plus one snapshot); what is not covered (states before the anchor, which is plan 17; a reducer release with snapshots to rewrite, proven by test only; reading while another process writes).
- [ ] **Step 7: Commit.** `docs(audit): the state engine on mainnet`

## Not in this plan

- Backfill: fetching old blocks, anchoring at the v0.1.30 upgrade, filling gaps (plan 17).
- Indexes (plan 18) and the API (plan 19).
- Deleting or thinning old history snapshots.
- A conversion of anchors across a change of the state encoding.
