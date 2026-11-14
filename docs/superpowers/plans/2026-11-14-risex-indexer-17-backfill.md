# Backfill Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fill the event log backwards from where the live indexer started to the contracts' first deployment, keep it free of gaps while the indexer runs or is stopped, and give state for the whole v0.1.30 range by one anchor at the upgrade and a replay.

**Architecture:** A standing process, `risex-indexer backfill`, lists the ranges the log lacks, newest first, fetches each block from the archive node with the routine the live catch-up already uses (`RpcSource::block_and_receipts`), and writes whole sealed segments. It never touches `open.rxl`, which belongs to the live writer. A small versions file says from which block which contracts version and tracked addresses apply; a segment never crosses a boundary. For the v0.1.30 range, an anchor imported at the upgrade block plus the existing replay (`fill_snapshots`, extended with the grid check the live indexer makes) gives state. This is step 3 of `docs/superpowers/specs/2026-11-13-history-design.md`.

**Tech Stack:** Rust 1.96 (edition 2024), `risex-log`, `risex-history`, `risex-source`, `tokio` (already dependencies). No new dependency.

**Spec:** `docs/superpowers/specs/2026-11-13-history-design.md` (sections 6.1, 6.2, 6.5, 7 "Backfill", 8, 12). Built on plan 15 (`docs/audit/2026-11-event-log.md`) and plan 16 (`docs/audit/2026-11-state-engine.md`).

## Global Constraints

- The live path is not slower. The reducer (`crates/risex-state`) and the follow loop are not changed. Proof: 15 interleaved replays against `main` (median `apply_micros_total` not above beyond noise), and one 20-minute mainnet run of the live indexer **with the backfill running beside it on the same machine**, its latency table beside a control without it in the same hour. A slowdown that repeats stops the plan until its cause is found (`/usr/bin/sample`).
- A backfilled block is byte-for-byte what the live writer would have stored: the same fetch routine, `LoggedBlock::from_block` and `encode`. No second fetch or encode path.
- The backfill writes only complete sealed segments, atomically (temporary file, sync, rename). It never opens, appends to or seals `open.rxl`. Killing it at any moment leaves no partial segment and loses at most the segment in progress.
- A range is fetched only with the tracked list of the version that covers it. A range with no entry in the versions file is not fetched.
- Historical chain data comes from the archive node `https://archive.rpc.risechain.com`; lookups (deployment blocks, upgrade events) try the subgraph `https://subgraph.risechain.com/graphql` first. Logs are never scanned in chunks over the public RPC.
- Anchors are never deleted or rewritten. `/Users/tudo/repo/rise/risex-contracts` is read only.
- `cargo test --workspace` passes; `cargo clippy --workspace --all-targets -- -D warnings` is clean.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged.

## The standing data directory

Until now every run used a scratch log. This plan needs one that lasts: `/Users/tudo/repo/rise/risex-indexer/data/mainnet` (the main checkout, so it outlives the worktree). Add `data/` to `.gitignore`. Expect 5 to 8 GB for the v0.1.30 range (about 430,000 blocks at 10 to 18 KB) and more for the older range; check free disk before a long fetch and stop below 20 GB free.

## Versions file

`config/versions.toml`, read by the backfill and by the live writer's `Meta`:

```toml
# Oldest first. An entry applies from `from` to the block before the next entry's `from`.
[[version]]
from = 26616862          # the block of the v0.1.30 upgrade
contracts = "v0.1.30"    # the label stored in every segment's Meta; equals risex_store::CONTRACTS_TAG
reducer = true           # state exists in this range
# tracked = [...]        # omitted: the addresses of config/mainnet.toml [emitters]
```

Task 1 adds the earlier entries. The label of an earlier entry is the contracts tag if the deployment records name it, otherwise `pre-v0.1.30`; a new entry is needed only where the tracked address list changes or a reducer could exist. (My call: the log stores raw logs, so two old versions with the same addresses need no boundary.)

## Review Focus

1. Two writers, one directory. The live writer seals `N..N+999` while the backfill fills a gap just below it, and after a restart from an older snapshot the live writer may write blocks the backfill wrote meanwhile. Segments that overlap hold the same blocks; `Reader` gives each block once, `coverage` shows one range, and `log stat` counts a block once.
2. A fetch that fails for one block of a segment (timeout, a node answering with null receipts for a block it has not got) is retried; after the retries the segment is not written at all, the gap stays listed, and the process goes on to the next range and comes back later. It never writes a segment with a hole or a block built from a partial answer.
3. A block whose header and receipts disagree (receipts' block hash is not the header's hash) is refused, not stored.
4. A gap that straddles a version boundary is split at the boundary: no segment has blocks of two versions, and each part carries its own version's label and tracked list.
5. The replay of a backfilled range meets a market opened on a grid the order book does not confirm, or a reducer error: state stops at the block before, the stop is recorded in `coverage.json`, no history snapshot is written past it, and the fetch pass is unaffected.

---

### Task 1: Measure the archive node and find the versions

No product code. Results go to `docs/audit/2026-11-backfill.md` sections 1 and 2, and to `config/versions.toml`.

- [ ] **Step 1: Fetch rate.** With a throwaway script or `cast`, time `eth_getBlockReceipts` + `eth_getBlockByNumber` for 2,000 consecutive blocks at three places (just after 26,616,862; around 17,000,000; around 9,000,000) at concurrency 1, 8, 16, 32 and 64, and once as JSON-RPC batches of 50 if the node accepts them. Record blocks per second, error and rate-limit answers, and bytes received. Pick the default concurrency: the highest with no errors whose rate is at least 90 % of the best.
- [ ] **Step 2: Does `eth_getLogs` carry enough.** One `eth_getLogs` over 1,000 blocks filtered by the tracked addresses: record the range limit, the time, and whether each log has `blockTimestamp`. Record only; this plan does not use it (see "Not in this plan").
- [ ] **Step 3: First deployment and versions.** For each address in `config/mainnet.toml [emitters]`: its first block with code (binary search on `eth_getCode` at the archive node), and every `Upgraded(address)` event of its proxy with block and implementation (subgraph first, archive `eth_getLogs` on that one address and topic otherwise). Match implementations to tags from the deployment records in `risex-contracts` where they exist. Confirm that every tracked proxy was on its v0.1.30 implementation at the end of block 26,616,862; if the upgrades span several blocks, the v0.1.30 entry's `from` is the last of them, and say so.
- [ ] **Step 4:** Write `config/versions.toml` with the entries found, and the table of addresses, first blocks and upgrades into the results document. State the projected time and disk for the two ranges (v0.1.30 to the live start; first deployment to v0.1.30) from step 1's rate.
- [ ] **Step 5: Commit** (`docs(audit): the archive node's fetch rate and the contract versions`).

### Task 2: Versions and writing a whole segment

**Files:**
- Create: `bin/risex-indexer/src/versions.rs`, `config/versions.toml` (from Task 1)
- Modify: `crates/risex-log/src/{lib.rs,segment.rs}`, `bin/risex-indexer/src/{lib.rs,main.rs}` (the live writer's `Meta` comes from the versions file)
- Test: `crates/risex-log/tests/segment.rs`, `crates/risex-log/tests/reader.rs`, `bin/risex-indexer/tests/versions.rs`

**Interfaces:**

```rust
// risex-log
/// Writes `blocks` (consecutive, in order, not empty) as one sealed segment, the way `OpenSegment::seal`
/// does, without an open file. Errors if they are not consecutive.
pub fn write_segment(dir: &Path, meta: &Meta, blocks: &[LoggedBlock], level: i32) -> Result<PathBuf, LogError>;

// risex-indexer::versions
pub struct Version { pub from: u64, pub contracts: String, pub reducer: bool, pub tracked: Vec<Address> }
pub struct Versions(/* oldest first */);
impl Versions {
    pub fn load(path: &Path, emitters: &Emitters) -> eyre::Result<Self>;   // `tracked` omitted = emitters.addresses()
    pub fn at(&self, block: u64) -> Option<&Version>;                      // None before the first entry
    /// Splits `from..=to` at boundaries; a part before the first entry is left out.
    pub fn split(&self, from: u64, to: u64) -> Vec<(u64, u64, &Version)>;
    pub fn meta(&self, v: &Version, chain_id: u64) -> risex_log::Meta;
}
```

- [ ] **Step 1: Failing tests.** `write_segment_reads_back_equal` (blocks written, `Reader::blocks` returns them equal); `write_segment_equals_a_sealed_open_segment` (the same blocks through `OpenSegment::append` + `seal` in one directory and `write_segment` in another give files with identical bytes); `write_segment_refuses_a_hole`; `overlapping_segments_give_each_block_once` (segments `10-19` and `15-24` holding the same blocks 15 to 19: `coverage` is `[(10, 24)]`, `blocks(10, 24)` yields 15 blocks in order) (Review Focus 1); `split_cuts_at_a_boundary` (entries at 100 and 200: `split(150, 250)` is `(150,199,v1), (200,250,v2)`; `split(50, 120)` is `(100,120,v1)`); `load_refuses_unsorted_entries`; `the_reducer_entry_label_is_the_store_tag` (the entry with `reducer = true` in the shipped `config/versions.toml` has `contracts == risex_store::CONTRACTS_TAG`).
- [ ] **Step 2:** Run them; they fail (missing functions).
- [ ] **Step 3:** Implement. `OpenSegment::seal` and `write_segment` share one body-building function. `log stat` counts a block held by two segments once.
- [ ] **Step 4:** The live writer and `risex-audit log pack` build their `Meta` through `Versions` (flag `--versions`, default `config/versions.toml`); with the shipped file the `Meta` is the same as before, so an existing log directory still opens (test: `the_live_meta_is_unchanged`).
- [ ] **Step 5:** Tests pass, workspace tests and clippy clean. **Commit** (`feat(log): write a whole segment; contract versions by block`).

### Task 3: The fetch pass

**Files:**
- Create: `bin/risex-indexer/src/backfill.rs`
- Modify: `bin/risex-indexer/src/main.rs` (subcommand), `crates/risex-source/src/rpc.rs` (the hash check)
- Test: `bin/risex-indexer/tests/backfill.rs`, `crates/risex-source/tests/rpc_source.rs`

**Interfaces:**

```rust
/// What the log lacks inside `floor..=ceiling`, newest first, split at version boundaries and into
/// pieces of at most `segment_blocks`. A piece's ends are the gap's ends, not multiples of anything.
pub fn missing(coverage: &[(u64, u64)], floor: u64, ceiling: u64, versions: &Versions, segment_blocks: u64)
    -> Vec<(u64, u64, &Version)>;

pub struct BackfillConfig {
    pub log: PathBuf, pub rpc: Url, pub chain_id: u64, pub versions: Versions,
    pub floor: Option<u64>,        // default: the first entry's `from`
    pub concurrency: usize,        // default from Task 1
    pub segment_blocks: u64,       // 1,000
    pub level: i32,                // risex_log::DEFAULT_LEVEL
    pub once: bool,                // false: list again every `idle` after a pass with nothing to do
    pub idle: Duration,            // 60 s
    pub attempts: u32,             // 5 per block, backing off from 200 ms
}
#[derive(Default, Serialize)]
pub struct BackfillReport { pub segments: u64, pub blocks: u64, pub txs: u64, pub logs: u64, pub bytes: u64,
    pub retries: u64, pub failed_segments: u64, pub seconds: u64, pub remaining_blocks: u64 }

/// Generic over the fetch so tests run without a node.
pub async fn run<F, Fut>(config: &BackfillConfig, fetch: F, stop: CancellationSignal) -> eyre::Result<BackfillReport>
where F: Fn(u64) -> Fut + Clone, Fut: Future<Output = Result<Block, SourceError>>;
```

`CancellationSignal` is whatever `run.rs` already uses to stop on SIGTERM. The ceiling is the last block of the log's coverage; with an empty log the command needs `--ceiling`. The command: `risex-indexer backfill --config config/mainnet.toml --versions config/versions.toml --log <dir> --rpc <archive> [--floor N] [--ceiling N] [--concurrency N] [--once] [--out <file>]`; it logs one line per segment (range, blocks per second, remaining) and writes the report as JSON at exit.

- [ ] **Step 1: Failing tests.** `missing_lists_newest_first_and_splits` (coverage `[(500,599),(800,899)]`, floor 100, ceiling 899, one version, `segment_blocks` 150: `(650,799), (600,649), (350,499), (200,349), (100,199)`); `missing_splits_at_a_version_boundary` (Review Focus 4); `a_pass_fills_every_gap` (fake fetch; afterwards `Reader::coverage` is one range and every block equals `LoggedBlock::from_block` of the fake's block); `a_failing_block_leaves_its_segment_unwritten_and_the_rest_filled` (the fake fails one block every time: that piece is absent, `failed_segments` is 1, the others are written, the process returns) (Review Focus 2); `a_block_that_fails_twice_then_answers_is_stored`; `a_second_run_fetches_nothing` (counts fetch calls); `open_rxl_is_not_touched` (an `open.rxl` with blocks above the gap has the same bytes and modification time afterwards); `stop_mid_segment_leaves_no_file` (no `*.tmp` and no partial segment); in `risex-source`: `receipts_of_another_block_hash_are_refused` (Review Focus 3).
- [ ] **Step 2:** Run them; they fail.
- [ ] **Step 3:** Implement. Within a piece, fetch up to `concurrency` blocks at a time, keep them in order, build `LoggedBlock::from_block(&block, &version.tracked)`, then one `write_segment`. Check the endpoint's chain id once at start. `block_from_rpc` refuses receipts whose `blockHash` differs from the header's `hash`.
- [ ] **Step 4:** Tests pass, workspace tests and clippy clean. **Commit** (`feat(indexer): backfill the event log from the archive node`).

### Task 4: The replay pass, with the grid check

**Files:**
- Modify: `crates/risex-history/src/engine.rs` (a check hook on the fill), `bin/risex-indexer/src/backfill.rs`, `bin/risex-indexer/src/run.rs` (share `confirm_grid`), `bin/risex-indexer/src/main.rs`
- Test: `crates/risex-history/tests/`, `bin/risex-indexer/tests/backfill.rs`

**Interfaces:**

```rust
// risex-history
impl History {
    /// `fill_snapshots`, calling `check` after each block applied from the log (never for a block skipped
    /// because a valid snapshot covers it). `Err(cause)` from `check`, or a reducer error, records a stop
    /// at that block (`record_stop`), writes nothing past it in that range, and goes on to the next range.
    /// `fill_snapshots(every)` is this with a check that always passes.
    pub fn fill_snapshots_with(&self, every: u64, check: &mut dyn FnMut(&State, &Block) -> Result<(), String>)
        -> Result<FillReport, HistoryError>;
}
pub struct FillReport { pub written: u64, pub blocks_replayed: u64, pub stops: Vec<Stop> }
```

One replay loop only: the existing fill is extended, not copied. The command `risex-indexer backfill --replay --history-every 3600` runs after a fetch pass that left no gap between an anchor and the range's end: its check finds markets opened by the block (the way `run.rs` does) and confirms each grid with `confirm_grid` at the block's hash on the archive endpoint. To make every block checked on the first fill of a range, the fill replays from the anchor when the range has no history snapshot written by a checked fill; record which fills were checked by a marker beside the snapshots (`snapshots/checked.json`: per range, the block the check has reached). (My call: without the marker, a snapshot written by the unchecked `risex-audit history snapshots` would let the replay skip the blocks before it.)

- [ ] **Step 1: Failing tests.** `the_check_sees_every_replayed_block_in_order`; `a_failed_check_records_a_stop_and_writes_nothing_past_it` (Review Focus 5: `coverage.json` has the stop, the range's `last` is the block before, no snapshot at or after the stop block, a second range is still filled); `a_reducer_error_does_the_same`; `fill_snapshots_is_unchanged` (same files as before for the plan 16 fixture); `an_unchecked_snapshot_does_not_shorten_a_checked_fill`; `a_checked_fill_resumes_where_it_stopped` (second call replays only past the marker).
- [ ] **Step 2:** Run them; they fail.
- [ ] **Step 3:** Implement. `confirm_grid` moves to a place both `run.rs` and the backfill use; its behaviour does not change.
- [ ] **Step 4:** Tests pass, workspace tests and clippy clean. **Commit** (`feat(history): a checked replay for backfilled ranges`).

### Task 5: Mainnet

All in `data/mainnet`. Long commands run in the background. Measure the link first (plan 15, section 6); do not take latency figures from a degraded hour.

- [ ] **Step 1: Seed the live end.** `risex-audit bootstrap` at the current block, then `risex-indexer run --log data/mainnet --snapshot <it>` for 10 minutes, so the log has a live range and the bootstrap is its anchor.
- [ ] **Step 2: The backfilled bytes are the live bytes.** `backfill --once` into a scratch directory over 1,000 blocks the live log already holds; decode both and compare block by block: equal, and the sealed segments of an identical range have identical bytes.
- [ ] **Step 3: The anchor at the upgrade.** `risex-audit bootstrap --block <v0.1.30 from>` on the archive node, `risex-audit history anchor`. If the import fails because the layout does not hold at that block, find the first block where it does (report why) and anchor there; state before it is then not covered.
- [ ] **Step 4: Fetch the v0.1.30 range.** `backfill --once --floor <v0.1.30 from>` until `remaining_blocks` is 0. Record blocks per second over time, retries, failed segments, bytes per block, total size. Kill it once with SIGKILL mid-run and restart: `log stat` shows no partial segment, and the run resumes without refetching finished segments.
- [ ] **Step 5: Replay and prove.** `backfill --replay`: record blocks and transactions replayed, seconds, snapshots written, stops (expected none; any stop is reported with its block and cause, not worked around). Then at three blocks spread over the backfilled range and not multiples of the snapshot spacing, `risex-audit history state-at --block B` against a fresh `risex-audit bootstrap --block B` on the archive node, `diff-snapshots`: **0 different** is the proof. And the design's own proof: `state-at` of the block of step 1's bootstrap, reached by replay from the upgrade anchor, against step 1's bootstrap: 0 different. A difference is a finding: locate the first differing block by bisection with `state-at` and bootstraps, report the transaction, and stop; do not change the reducer in this plan.
- [ ] **Step 6: Beside the live indexer.** A 20-minute `risex-indexer run --log data/mainnet` with `backfill` (standing mode, no `--once`, floor at the first deployment) running beside it, then a control run without the backfill in the same hour. Latency table of both next to plan 16's. Then stop the indexer for 5 minutes and start it from its own snapshot: the blocks it missed are a gap that the standing backfill fills within its idle interval; `log stat` shows one range from the upgrade to the head. If the backfill at the default concurrency moves the live p50 or p99 beyond what the two controls of plan 16 differ by, lower the default until it does not, and record both.
- [ ] **Step 7: The older range.** Leave the standing backfill running down from the upgrade for at least one hour (longer if usage and disk allow; it is resumable). Record the rate, bytes per block there, how far it got, and the projected time and disk to the first deployment. Check that `risex-audit log stat` and a decode of 1,000 old blocks work, and what share of old logs `risex-abi` decodes (count by event name and undecodable), as the answer to the design's open item.
- [ ] **Step 8: The replay is not slower.** The 15 interleaved replays against `main`.
- [ ] **Step 9:** Write `docs/audit/2026-11-backfill.md` (sections: rate and versions; identical bytes; the v0.1.30 fetch; replay and proof; beside the live indexer; the older range; not slower; not covered; reproduce). Update `docs/superpowers/specs/2026-11-13-history-design.md` section 12 with what is now known. **Commit.**

## Not in this plan

- A faster fetch for the older range by `eth_getLogs` (fetch receipts only for blocks that have a tracked log). Task 1 records whether the node allows it and Task 5 the projected time of the plain fetch; if that is more than a few days, it is the next change.
- The table of inexact marks (design 6.2): it lives in the index store of plan 18. The replay counts them in its report and does not store them.
- Reducers for versions before v0.1.30, and decoding their events with older ABIs.
- Recompressing old segments harder, or moving them to colder storage.
- Running the backfill as a managed service (restart policy, metrics export).
