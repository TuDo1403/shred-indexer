# Rebuild Without Lag Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A long replay pass of the index builder (the one-time rebuild after plan 40's deploy, or after a new anchor) no longer holds up the event index of newly sealed segments, and it stops within one batch.

**Architecture:** Today `build_index` runs the event pass over every sealed segment, then `index_inexact`, whose `replay_inexact` may replay a million blocks in one call without looking up. After each 1,000-block batch it writes, the replay pass now:
1. lists the sealed segments by name (cheap);
2. when the list changed since the event pass last saw it, runs the event pass over what is new (the same code `build_index` runs), with the replay's state kept in memory;
3. reports progress, so `serve` moves `shred_indexer_index_covered_block` during the rebuild;
4. returns if `stop` is set.

The replay's own range is unchanged: blocks of segments sealed meanwhile are replayed at the next pass, as today.

**Tech Stack:** Rust workspace (`risex-*` crates); no new dependency.

**Spec:** No separate design doc. The binding sources are:
- plan 40's ruling I2 and the write-up `docs/audit/2026-11-state-changes.md` section 2. The replay pass runs at 234–545 blocks a second, so a full rebuild takes about 1 hour per 1,000,000 blocks. During it, newly sealed segments get no event index.
- the conversation of 2026-11-25: fix this before plan 40 is deployed.

## Facts (from reading `main` at `cac6508`)

- **`build_index`** (`crates/risex-index/src/build.rs:80`):
  - It loops: `seed_from_anchor`; `sealed_segments(log)` and `index_range` for every range `uncovered` by `Table::Acct`, checking `stop` between ranges; then `index_inexact`; then it returns if `once` or `stop`, else it sleeps `idle`.
  - An `IndexError::Engine` from `index_inexact` is returned; any other error is warned and the other tables go on.
- **`index_inexact`** (`build.rs:518`) checks `stop` only between uncovered pieces. A piece is a whole state range's sealed part, which can be about 1.3M blocks on mainnet.
- **`replay_inexact`** (`build.rs:565`):
  - It writes `index.write(batch, &[(Table::Inex, chunk_from, block.number)])` every `INEX_BATCH = 1_000` blocks, then starts a new batch at `block.number + 1`.
  - Its end adds `recorder.changes`/`recorder.bytes`/`marks` to the report and logs `"indexed inexact positions"`.
  - It never checks `stop`.
- **Reader cost:** `risex_log::Reader::open` reads the head of every sealed segment and the whole open file (144 MB on mainnet). It is too heavy to call per batch.
  - `risex_log::segment::parse_sealed_name` (crate-private) parses a sealed segment's file name.
  - `Reader::sealed()` returns sealed ranges sorted by `(first, last)`, unmerged, possibly overlapping (a backfill writes a gap's segments newest first).
- **`serve`'s builder** (`bin/risex-indexer/src/companions.rs`):
  - `pass` calls `build_index(index, log, true, idle, stop)`, then `service.index_passed(covered)`, where `covered` is the last block of `Table::Txh` coverage. `index_passed` counts a pass and sets the gauge behind `shred_indexer_index_covered_block` (`service.rs:155`).
  - `serve` waits `BUILDER_STOP = 10 s` for the thread at shutdown (`serve_cmd.rs:281`).
- **CLI:** `shred-indexer index --log <dir>` without `--once` is a standing builder (`--idle`, default 60 s) that runs `risex_index::build::build`.

## Global Constraints

- **Speed:** the replay pass on the mainnet copy must stay within 5 % of plan 40's rate, 545 and 234 blocks a second on the two ranges of the write-up's section 2. Nothing changes on the shred/pending path.
- **Same answers:** a build that is stopped and resumed, or that took new segments mid-range, stores exactly what an uninterrupted build stores.
- **Commits:**
  - unsigned (`git commit --no-gpg-sign`), Conventional Commits, first line ≤100 characters (`scripts/check-commits.sh`);
  - no AI or Claude attribution anywhere;
  - never `git add -A` or `git commit -a`, and never commit `.serena/`.
- **Git:** no destructive git operations and no pushing. Stop after committing on the branch.
- **Data:** never write `data/mainnet`; work on copies. `/Users/tudo/repo/rise/argocd` and `/Users/tudo/repo/rise/risex-contracts` are read-only.
- **Proofs:** no test weakened.
- **Files:** every file stays ≤800 lines.
- **Dependencies:** install nothing and add no crate.
- **Gates:** `scripts/check-commits.sh origin/main..HEAD`, `scripts/check-loc.sh origin/main`, `scripts/check-move.sh --declared origin/main`, `scripts/check-file-length.sh` and `scripts/check-metrics.sh` pass.
- **Usage:** if the 5-hour usage runs out, stop and wait for the reset. Do not use extra usage.

## Review Focus

1. **A backfill writes an older gap's segment during a rebuild.** The comparison is over the whole sorted list, not its last entry, so the event pass takes that segment too. Test in Task 2: `an_older_segment_sealed_mid_replay_is_indexed_before_the_replay_ends`.
2. **`stop` is set while a new segment waits, or during the event catch-up inside a replay.** The order is fixed: catch-up, then progress, then the `stop` check. So a catch-up that returned early on `stop` is always followed by the replay's return, never by another batch. Test in Task 2: `a_stop_with_a_new_segment_waiting_ends_the_replay_at_its_batch`.
3. **A segment seals while the catch-up runs.** The catch-up's own `Reader` listing becomes the new "seen" list, so a segment it did not see is caught at the next batch, not lost. This is covered by using the catch-up's returned list as `seen`; the Task 2 tests exercise the path.
4. **A damaged new segment found by the catch-up.** The replay returns that error and the build returns it, as the event pass at the top of a pass does, so `serve` counts a failed pass. The `inex` batches already written stay. (Amended after the final review: the first version only warned, so that pass counted as passed.) Test: `a_damaged_segment_sealed_mid_replay_fails_the_build_and_keeps_its_batches`.
5. **A reducer error in a batch after a catch-up.** It keeps today's behaviour: coverage ends at the last good block. Existing test `a_reducer_error_leaves_no_changes_past_coverage`.

---

### Task 1: List sealed segments by name

**Files:**
- Modify: `crates/risex-log/src/reader.rs` (new free function next to `Reader`), `crates/risex-log/src/lib.rs` (export)
- Test: `crates/risex-log/tests/sealed_names.rs` (new)

**Interfaces:**
- Produces: `pub fn sealed_names(dir: &Path) -> Result<Vec<(u64, u64)>, LogError>`, exported as `risex_log::sealed_names`. It returns the `(first, last)` of every file in `<dir>/segments` whose name `parse_sealed_name` accepts, sorted by `(first, last)`, the same order as `Reader::sealed()`. It does not read any file. It returns an empty list when `<dir>/segments` does not exist.

- [ ] **Step 1: Write the failing tests** in `crates/risex-log/tests/sealed_names.rs`. Seal segments with `OpenSegment::open(dir, &meta)` → `append` → `seal(3)` (as `crates/risex-index/tests/inexact.rs::segment` does):
  - `sealed_names_lists_what_the_reader_lists`: seal 201..300, then 101..200, then 301..310 (the open segment holds nothing). Assert `sealed_names(dir) == Reader::open(dir).sealed() == vec![(101, 200), (201, 300), (301, 310)]`.
  - `sealed_names_of_a_log_without_segments_is_empty`: on an empty tempdir, `sealed_names(dir).unwrap()` is empty.
  - `sealed_names_ignores_other_files`: a file `segments/notes.txt` is not listed.
- [ ] **Step 2: Run them to see them fail**
  Run: `cargo nextest run -p risex-log --test sealed_names`
  Expected: compile error, `sealed_names` not found.
- [ ] **Step 3: Implement `sealed_names`** in `reader.rs` with `fs::read_dir` and `parse_sealed_name`. A missing `segments` directory gives `Ok(vec![])`. Export it from `lib.rs`.
- [ ] **Step 4: Run them to see them pass**
  Run: `cargo nextest run -p risex-log`
  Expected: all pass.
- [ ] **Step 5: Commit**
  ```bash
  git add crates/risex-log/src/reader.rs crates/risex-log/src/lib.rs crates/risex-log/tests/sealed_names.rs
  git commit --no-gpg-sign -m "feat(log): sealed segments listed by name, without reading them"
  ```

### Task 2: The replay pass makes way for new segments and stops at a batch

**Files:**
- Modify: `crates/risex-index/src/build.rs` (`build_index`, `index_inexact`, `replay_inexact`; a new `index_sealed`; a new `build_index_with`)
- Test: `crates/risex-index/tests/inexact.rs`

**Interfaces:**
- Consumes: `risex_log::sealed_names` (Task 1).
- Produces:
  - `pub fn build_index_with(index: &Index, log: &Path, once: bool, idle: Duration, stop: &AtomicBool, progress: &mut dyn FnMut(&Index)) -> Result<BuildReport, IndexError>`.
    - `progress` is called after each `inex` batch the replay pass writes, after that batch's catch-up and before its `stop` check.
    - `build_index(index, log, once, idle, stop)` becomes `build_index_with(…, &mut |_| {})`.
  - `fn index_sealed(index: &Index, log: &Path, stop: &AtomicBool, report: &mut BuildReport) -> Result<Vec<(u64, u64)>, IndexError>`. It is the event pass, moved out of `build_index`'s loop unchanged: it lists `sealed_segments(log)`, runs `index_range` over what `Table::Acct` lacks, checks `stop` between ranges, and returns the sealed list it listed.

- [ ] **Step 1: Write the failing tests** in `crates/risex-index/tests/inexact.rs`. Use the file's `segment`, `anchor` and `reader` helpers. Open the store with `Index::open(&dir.join("index"))` and call `build_index_with(&index, dir, true, Duration::ZERO, &stop, &mut progress)`. All four tests use one state range (`anchor(dir, 100)`) over one sealed segment 101..2600, with placements of 7 at 103 and of 9 at 2,550.
  - `a_stop_after_a_batch_ends_the_replay_there_and_a_resume_stores_the_same`:
    - `progress` sets `stop` on its first call.
    - Assert `Table::Inex` coverage is `[(101, 1100)]` and the report's `inexact_blocks == 1000`.
    - A second `build` resumes. Assert coverage `[(101, 2600)]`, and that the two reports' `inexact_blocks`, `inexact`, `changes` and `change_bytes` sum to those of a third, uninterrupted build in a fresh tempdir with the same log.
  - `a_segment_sealed_mid_replay_is_indexed_before_the_replay_ends`:
    - On its first call, `progress` seals segment 2601..2610 with a placement of 9 at 2,605.
    - On its second call it records `index.coverage(Table::Acct)` and `index.coverage(Table::Inex)`.
    - Assert the recorded Acct coverage includes 2,610 (one range `(101, 2610)`) while the recorded Inex coverage is `[(101, 2100)]`.
    - Then assert the build's final Inex coverage is `[(101, 2600)]`, and that one more `build` brings it to `[(101, 2610)]` with `index.inexact(9, 2601, 2610) == vec![mark(9, 2605)]`.
  - `an_older_segment_sealed_mid_replay_is_indexed_before_the_replay_ends`:
    - The log starts with sealed segments 101..2600 and 2700..2710; `anchor(dir, 100)`.
    - On its first call, `progress` seals 2601..2699.
    - Assert the second call sees Acct coverage `[(101, 2710)]`.
  - `a_stop_with_a_new_segment_waiting_ends_the_replay_at_its_batch`:
    - On its first call, `progress` seals 2601..2610 and sets `stop`.
    - Assert final Inex coverage `[(101, 1100)]`: no batch is replayed after a stop, whatever the catch-up did.
- [ ] **Step 2: Run them to see them fail**
  Run: `cargo nextest run -p risex-index --test inexact`
  Expected: compile error, `build_index_with` not found.
- [ ] **Step 3: Implement**
  - Move the event pass out of `build_index`'s loop into `index_sealed`, and add `build_index_with`.
  - Pass `stop`, `progress` and a `&mut Vec<(u64, u64)>` named `seen` from `build_index_with` through `index_inexact` to `replay_inexact`. `seen` starts as the list `index_sealed` returned for this loop.
  - In `replay_inexact`, right after each mid-range `index.write(batch, …)`:
    1. Call `risex_log::sealed_names(log)?`. If it differs from `seen`, run `index_sealed(index, log, stop, report)?`, store its returned list in `seen`, and log at info `"the replay pass gave way to newly sealed segments"` with the replay's `from`, the batch's last block and the blocks the catch-up indexed (`report.blocks` before and after).
    2. Call `progress(index)`.
    3. If `stop` is set, return `Ok(())` with the report totals and the `"indexed inexact positions"` line exactly as at the normal end (move that tail into a small helper used by both exits).
  - `finish` gets `seen`, the newest list, instead of the list from the top of the loop, so `remaining_blocks` counts what the catch-ups added.
  - Errors from the catch-up and the listing go through `?` as `InexactError::Index`. `build_index_with` keeps today's rule: only `IndexError::Engine` ends the build.
  - Add a one-line `//` comment at the check saying why: the replay's state stays in memory, so the event index of new segments does not wait for a rebuild that can take an hour.
- [ ] **Step 4: Run them to see them pass**
  Run: `cargo nextest run -p risex-index`
  Expected: all pass, the existing `inexact`, `build`, `coverage`, `damaged` and `history` tests included.
- [ ] **Step 5: Commit**
  ```bash
  git add crates/risex-index/src/build.rs crates/risex-index/tests/inexact.rs
  git commit --no-gpg-sign -m "feat(index): the replay pass lets new segments be indexed and stops at its batch"
  ```

### Task 3: `serve` shows the event index moving during a rebuild

**Files:**
- Modify: `bin/risex-indexer/src/service.rs` (new method), `bin/risex-indexer/src/companions.rs` (`pass`)
- Test: `bin/risex-indexer/src/service.rs` (new `#[cfg(test)] mod tests` at the end)

**Interfaces:**
- Consumes: `build_index_with` (Task 2).
- Produces: `pub fn index_progressed(&self, covered: u64)` on `Service`. It sets the gauge behind `shred_indexer_index_covered_block`, never lowers it, and counts no pass.

- [ ] **Step 1: Write the failing test** `index_progress_moves_the_covered_block_and_counts_no_pass`:
  ```rust
  let service = Service::default();
  service.index_progressed(42);
  service.index_progressed(41);
  let f = service.figures();
  assert_eq!((f.index_covered_block, f.index_passes), (42, 0));
  ```
- [ ] **Step 2: Run it to see it fail**
  Run: `cargo nextest run -p risex-indexer --lib index_progress`
  Expected: compile error, no method `index_progressed`.
- [ ] **Step 3: Implement**
  - `index_progressed` uses `fetch_max` on `index_covered`.
  - In `companions.rs` `pass`, call `build_index_with` with a `progress` closure. It reads `index.coverage(Table::Txh)`'s last block, as `pass` already does after the build, and calls `service.index_progressed(last)`. A coverage error in the closure is ignored, since the pass's own result reports failures.
- [ ] **Step 4: Run to see it pass, with the service tests**
  Run: `cargo nextest run -p risex-indexer --lib index_progress && cargo nextest run -p risex-indexer --test serve_start --test serve_process --test metrics`
  Expected: all pass.
- [ ] **Step 5: Commit**
  ```bash
  git add bin/risex-indexer/src/service.rs bin/risex-indexer/src/companions.rs
  git commit --no-gpg-sign -m "feat(serve): the index's covered block moves during a long replay pass"
  ```

### Task 4: Prove it on the mainnet copy and write it up

**Files:**
- Create: `docs/audit/2026-11-rebuild-without-lag.md`

- [ ] **Step 1: Make the copy.**
  - Build a working copy in this worktree at `data/lag-work`, entirely from plan 40's copy `/Users/tudo/repo/rise/risex-indexer/.claude/worktrees/plan-40-state-changes-2bc71b/data/state-work`, so the range and the anchors are the ones plan 40 measured (blocks 26,996,811 to 27,065,797; the anchors are revision 5, re-imported for plan 40):
    - hard-link its `segments/`;
    - copy `open.rxl`, `anchors/` and `snapshots/`;
    - do not copy `index/`.
  - Never write `data/mainnet`, nor plan 40's copy.
  - If plan 40's copy is gone, stop and say so; do not re-import from the archive RPC without asking.
- [ ] **Step 2: Same answers and speed.**
  - Run `cargo run --release -p risex-indexer -- index --log data/lag-work --once` on the copy with no `index` directory.
  - Record the report's `inexact_blocks`, `inexact`, `changes`, `change_bytes` and the two `"indexed inexact positions"` lines' rates.
  - Expected: `changes == 6,238,273`, the same as plan 40's write-up section 2, and rates within 5 % of 545 and 234 blocks a second.
  - Then run `risex-audit index history` with the flags plan 40's write-up records (10,000 samples), expecting 0 different.
- [ ] **Step 3: The lag, live.**
  - Delete `data/lag-work/index`, and move the copy's 5 newest sealed segments to `data/lag-held`.
  - Start the standing builder `RUST_LOG=info shred-indexer index --log data/lag-work --idle 5` in the background.
  - Once its log shows `"indexed inexact positions"` work under way (the replay of the first range), hard-link the held segments back into `data/lag-work/segments` one at a time, about 30 s apart.
  - From the log's timestamps, record for each segment the seconds from its link to the `"indexed"` line of its range. Expected: no more than one batch's time, a few seconds, while the replay goes on.
  - Then send SIGTERM and record the seconds to exit. Expected: under `BUILDER_STOP`, 10 s.
- [ ] **Step 4: Write `docs/audit/2026-11-rebuild-without-lag.md`** with:
  - the copy's range;
  - the table of Step 2 against plan 40;
  - the lag of each held segment and the exit time from Step 3;
  - what was not measured: the `sealed_names` cost on production's directory of about 20,000 segments (`read_dir` of the names only, every 1,000 replayed blocks).
- [ ] **Step 5: Run the gates and commit.**
  - Run: `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo nextest run --workspace && RUSTDOCFLAGS=-Dwarnings cargo doc --workspace --no-deps`, then the gates in Global Constraints.
  - Expected: all pass.
  ```bash
  git add docs/audit/2026-11-rebuild-without-lag.md
  git commit --no-gpg-sign -m "docs(audit): the replay pass no longer holds up the event index"
  ```
