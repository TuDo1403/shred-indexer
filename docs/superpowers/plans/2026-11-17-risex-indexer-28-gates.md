# The Gates (Convergence Phase 0) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make a slowdown, a growth in source lines, or a "move" that changed code impossible to merge unnoticed, before any refactoring starts.

**Architecture:** One bench-only crate holds ten benchmark bodies over committed inputs; they are run twice in one CI job, on the merge base and on the head, counting instructions (Valgrind, Linux) and allocations (a counting allocator, any system), and a script compares the two. Two more scripts check the source line count against the merge base and check that a declared move is only a move. A third script runs the live comparison by a fixed protocol on a quiet machine.

**Tech Stack:** Rust 1.96; `gungraun` 0.19 (the successor of `iai-callgrind`; Linux only, needs Valgrind) as a Linux-only dev-dependency; bash; GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-11-17-convergence-design.md` (§3 rules 2, 4, 5, 7, 11 and §6).

## Global Constraints

- No crate under `crates/` or `bin/` changes behaviour in this plan. The only source added to existing crates is what a benchmark needs to reach an existing function, and none is expected.
- The benchmarks read committed inputs only: `fixtures/replay/` and `crates/risex-source/benches/frames/frames.jsonl`. Nothing reads `data/`, `recordings/` or an environment variable.
- `cargo bench --workspace --no-run` and `cargo nextest run --workspace` still pass on macOS: the Valgrind benches are `#[cfg(target_os = "linux")]`.
- Thresholds come from a measured spread, not from this document: Task 4 measures it before Task 5 sets them.
- Install nothing locally, no `sudo` locally (CI may `apt-get install valgrind`, as it does `libclang-dev`). Serena for code, `rtk` for shell. Commits unsigned, Conventional Commits, first line at most 100 characters, no AI or Claude attribution; never `.serena/` files; no push, no merge. CI runs `typos`: no hyphenated coinages. Usage: pause at 90 % of the 5-hour or weekly window.

## Review Focus

1. A pull request from a branch whose merge base is older than the gate itself: the base has no gate crate. The job must say "no baseline" and pass, not fail.
2. A benchmark whose instruction count differs between two runs of one binary (hash seeds are random): the comparison must use the measured spread, and the benchmark must fix its seeds where the code allows.
3. A deliberate slowdown or a deliberate added line: the trailer lifts exactly the named row or the stated number, not the whole gate.
4. A move check on a file that was moved and also reformatted by `cargo fmt` (line wrapping changes with path depth in `mod` lists): the check compares normalised lines and names what differs.
5. The allocation counter under a multi-threaded benchmark: counts are per process, so every gated benchmark is single-threaded.

---

### Task 1: The source line ratchet

**Files:**
- Create: `scripts/check-loc.sh`
- Modify: `.github/workflows/ci.yml`, `README.md` (the Checks section)

**Interfaces:**
- `scripts/check-loc.sh <base-ref>`: prints, per package under `crates/*/src` and `bin/*/src`, the lines at `<base-ref>` and at `HEAD` and the difference; exits 1 when the total rose, unless the range's commit messages carry `Lines-Added: <n> <reason>` trailers summing to at least the rise. `scripts/check-loc.sh --self-test` runs on two throwaway commits in a temporary repository.

- [ ] **Step 1:** Write `--self-test` first: equal totals pass; +10 lines fail; +10 with `Lines-Added: 10 a check` pass; +11 with that trailer fail; a file moved between packages changes the per-package rows and not the total. Run: fails (no script).
- [ ] **Step 2:** Implement (count lines of `*.rs` with `git ls-tree -r` and `git show`, no checkout).
- [ ] **Step 3:** CI step after "File length": `scripts/check-loc.sh --self-test && scripts/check-loc.sh "origin/${BASE_REF}"` on pull requests only.
- [ ] **Step 4:** Commit `ci: source lines may not rise without a stated reason`.

### Task 2: The move check

**Files:**
- Create: `scripts/check-move.sh`

**Interfaces:**
- `scripts/check-move.sh <base-ref> [<head-ref>]`: over `*.rs` under `crates/` and `bin/`, compares the multiset of lines (leading and trailing whitespace stripped; `use`, `mod` and `pub mod` lines and blank lines excluded) at base and head; prints the lines only in one side with their files; exits 1 if any. `--self-test` as in Task 1.
- CI runs it when a commit in the range carries the trailer `Move: yes`.

- [ ] **Step 1:** `--self-test`: a function moved to another file passes; the same move with one token changed fails and prints that line; a move that only rewraps a `use` list passes. Run: fails.
- [ ] **Step 2:** Implement; add the CI step.
- [ ] **Step 3:** Commit `ci: a declared move is checked to be only a move`.

### Task 3: The gate crate and its ten benchmarks

**Files:**
- Create: `crates/risex-gate/Cargo.toml` (`publish = false`; dev-dependencies on the workspace crates it measures; `gungraun` under `[target.'cfg(target_os = "linux")'.dev-dependencies]`), `crates/risex-gate/src/lib.rs` (the benchmark bodies and the counting allocator), `crates/risex-gate/benches/instructions.rs`, `crates/risex-gate/src/bin/alloc-count.rs`, `crates/risex-gate/DESIGN.md`

**Interfaces:**
- `pub struct Case { pub name: &'static str, pub setup: fn() -> Box<dyn Any>, pub run: fn(&mut dyn Any) }` and `pub const CASES: &[Case]`, single-threaded, each `run` a whole pass over its input:

| # | Name | What `run` does |
|---|---|---|
| 1 | `reduce_all` | `State::apply_tx` over the 13,023 transactions of `fixtures/replay`, reporting off |
| 2 | `reduce_reporting` | the same with `report_touched(true)` and `take_touched_into` per transaction |
| 3 | `reduce_oracle` | only the transactions whose logs are all oracle or Stork price events |
| 4 | `parse_frames` | `one_pass` without state changes over `frames.jsonl` |
| 5 | `orderer` | the fixture's blocks as shreds then seals through `Orderer` |
| 6 | `decode_block` | `risex_abi` decode of the largest fixture block's logs |
| 7 | `monitor_replay` | the fixture through `Publisher::note_tx`, `flush` and one direct `Shard` with the wake filter, batch 1 |
| 8 | `flush_widest` | one `record`, `Update::Record`, `Update::Commit` for the account with the most legs at the fixture's start |
| 9 | `sweep` | `unhealthy(&sweep(&state))` at the fixture's start |
| 10 | `state_clone` | `State::clone` of the fixture's start state |

- `alloc-count`: installs the counting allocator, runs each case's `run` once after `setup`, prints one JSON line per case: `{"name", "allocs", "bytes"}`.
- `benches/instructions.rs`: one `gungraun` library benchmark per case, Linux only; on other systems the file is an empty `fn main() {}`.
- Random hash seeds: where a case's code path uses the state crate's `HashMap` alias (`foldhash::fast::RandomState`), `setup` does the hashing-dependent construction so that `run` counts are stable; Task 4 measures what remains.

- [ ] **Step 1:** Tests in `crates/risex-gate/tests/cases.rs`: every case runs to completion; `monitor_replay`'s shard ends with the units of `unhealthy(&sweep(&end_state))`; `reduce_all` ends in a state equal to `fixtures/replay/end.snap.zst`; `alloc-count`'s output for `state_clone` has `allocs > 0` and for two runs of the binary the `allocs` of every case are equal. Run: fail to compile.
- [ ] **Step 2:** Implement the bodies by calling the same functions the existing criterion benches call (`crates/risex-state/benches/reduce.rs`, `risex-views/benches/monitor.rs`, `risex-source/benches/shred_parse.rs`, `risex-order/benches/orderer.rs`, `risex-abi/benches/`); do not copy their fixture loaders more than the one this crate needs (the shared test kit is phase 3).
- [ ] **Step 3:** `cargo nextest run -p risex-gate`, `cargo run -p risex-gate --release --bin alloc-count`, `cargo bench --workspace --no-run`. Commit `bench: the ten cases of the speed gate`.

### Task 4: Measure the spread

**Files:**
- Create: `.github/workflows/gate-calibrate.yml` (manual `workflow_dispatch`), `docs/audit/2026-11-gates.md`

- [ ] **Step 1:** The workflow, on `ubuntu-latest`: install Valgrind and the matching `gungraun-runner`, run `cargo bench -p risex-gate --bench instructions` ten times and `alloc-count` ten times on one commit, upload the outputs.
- [ ] **Step 2:** This needs a push to run. Stop and report that the branch must be pushed for the calibration run; do not push. When the user has pushed and the run has finished, read its artefacts (`gh run download`) and record per case: the minimum, maximum and relative spread of instructions, and whether `allocs` and `bytes` were identical in all ten.
- [ ] **Step 3:** Locally (macOS), ten runs of `alloc-count`: record the same for allocations.
- [ ] **Step 4:** Commit `docs(audit): the spread of the gate's counts on a shared runner`.

### Task 5: The comparison and the CI job

**Files:**
- Create: `scripts/check-gate.sh`
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- `scripts/check-gate.sh <base.json> <head.json> <commit-range>`: one row per case with base, head and the change in instructions, allocations and bytes; **fails** when a case's instructions rise by more than `max(2 %, 4 × the spread Task 4 measured for it)`, when `allocs` rises at all on a case Task 4 found stable, or `bytes` by more than 5 %; **warns** above a quarter of the failing bound. A trailer `Perf-Accepted: <case> <reason>` in the range lifts that case. Writes the table to `$GITHUB_STEP_SUMMARY` when set. `--self-test` covers each branch.
- CI job `gate` (pull requests): check out with full history; if the merge base has no `crates/risex-gate`, print "no baseline" and succeed (Review Focus 1); otherwise build and run the cases at the merge base in a `git worktree`, then at the head, in the same job, and compare.

- [ ] **Step 1:** `--self-test`: equal passes; +3 % on one case fails naming it; +3 % with its trailer passes; one more allocation fails; a missing case in the head fails; a case only in the head is reported and passes. Run: fails.
- [ ] **Step 2:** Implement the script and the job.
- [ ] **Step 3:** Prove the gate bites, on a throwaway branch that is not pushed by you: describe in the audit document a local run where a deliberate extra `Vec` allocation per transaction in a scratch copy of `reduce_all` makes `check-gate.sh` fail on allocations (run `alloc-count` before and after, feed both to the script).
- [ ] **Step 4:** Commit `ci: instructions and allocations are compared with the merge base`.

### Task 6: The live comparison, as a script and a protocol

**Files:**
- Create: `scripts/live-compare.sh`, `docs/benchmarking.md`

**Interfaces:**
- `scripts/live-compare.sh --base <binary> --head <binary> --config <toml> --roots <toml> --layout <json> --ws <url> --rpc <url> --archive <url> --seconds 1200 --rounds 3 --out <dir> [-- <extra run flags>]`: refuses to start above a one-minute load of 3 or when one `eth_blockNumber` takes over 0.3 s (both overridable with `--force`, which is recorded); per round one fresh `risex-audit bootstrap`, then four processes at once from that snapshot (base, base, head, head) with the launch order rotated, each in its own directory, exit codes captured; then a table per round of `shred_to_applied`, `shred_to_detected`, `shred_to_verdict`, `publish`, `check` at p50 / p90 / p99, flushes and sample counts; marks a round invalid when a run exited non-zero, `states_equal` is false, any overflow or error counter is non-zero, or sample counts differ by more than 5 %; and the verdict per metric: the head differs from the base by more than twice the larger control-pair difference and by at least one histogram bucket, or "no difference shown".
- `docs/benchmarking.md`: the criterion benches and what each measures, the gate and its trailers, this protocol and why each rule exists (cite `docs/audit/2026-11-shard-handover.md` §2 for the stamp and `2026-11-hot-loop-split.md` §6 for the clock).

- [ ] **Step 1:** A test of the script's summary and validity logic on four canned `report.json` directories (`scripts/live-compare.sh --summarise <dir>`): equal pairs give "no difference shown"; a head 20 µs lower than a control pair that agrees gives a difference; a run with `states_equal: false` invalidates the round. Run: fails.
- [ ] **Step 2:** Implement.
- [ ] **Step 3:** One real round at `--seconds 600 --rounds 1` with base and head the same binary (`main`), to see the script run end to end and to record what four copies of one binary differ by. State the load. Record in the audit document.
- [ ] **Step 4:** Commit `bench: the live comparison as a script with its protocol`.

### Task 7: Smaller CI gaps, and the write-up

**Files:**
- Modify: `.github/workflows/ci.yml`, `docs/audit/2026-11-gates.md`, `docs/architecture.md` (§8, one paragraph on the gates), `README.md` (Checks)

- [ ] **Step 1:** Add `--locked` to the cargo steps; a step `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked` (fix any warning it finds, as its own commit, documentation only).
- [ ] **Step 2:** The audit document: what each gate checks, the measured spreads, the thresholds chosen and why, the proof that the gate bites, the one-binary live round, and what is not gated (live latency, anything multi-threaded, the Valgrind benches on macOS).
- [ ] **Step 3:** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, `cargo test --workspace --doc`, `cargo bench --workspace --no-run`, every script's `--self-test`, `scripts/check-file-length.sh`, `scripts/check-commits.sh origin/main..HEAD`.
- [ ] **Step 4:** Commit `docs(audit): the gates, their thresholds and what they do not cover`. No push, no merge.
