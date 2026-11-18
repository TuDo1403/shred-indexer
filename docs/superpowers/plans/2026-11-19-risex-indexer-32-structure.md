# Structure (convergence phase 4) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Code sits where it belongs: the audit tool no longer links the service, the monitor is a library, the service's modules have no import cycles, and no source file is over the length limit.

**Architecture:** Everything here is a move. Two new library crates take modules out of `bin/risex-indexer` unchanged: `risex-reducer` (the apply-and-report step and the exact settling) and `risex-monitor` (the monitor, its runner and consumer, and the latency histogram). The binary re-exports them under the old paths, so no test file changes. Inside the binaries, large files are split by responsibility into sibling modules.

**Tech Stack:** Rust 1.96, cargo workspace, `scripts/check-move.sh --declared`.

**Spec:** `docs/superpowers/specs/2026-11-17-convergence-design.md` (section 3 rules; phase 4 row at line 155).

## Global Constraints

- Every code commit is a pure move and carries the trailer `Move: yes`. `scripts/check-move.sh --declared origin/main HEAD` passes: the multiset of lines of all `*.rs` (whitespace stripped, `use` and `mod` lines and blank lines left out) is the same before and after each such commit. A line that must change for the move to compile (a visibility word, a path) is a finding to keep minimal: put those lines in a separate following commit without the trailer, named in its body.
- No test file under `tests/` or `benches/` changes, except an import path where a re-export cannot serve. `cargo nextest list --workspace` gives the same test names as `origin/main`.
- `alloc-count` equal to `origin/main` within slack. `cargo bench -p risex-indexer --bench width` medians before and after are recorded (the monitor and the reducer now sit in other crates; thin LTO should make this free, the numbers say whether it did).
- Counted source lines (`scripts/check-loc.sh`) rise only by the new crates' `lib.rs` and the re-export lines: each such commit carries `Lines-Added: <n> <reason>` with the true number.
- New crates follow the house pattern: `publish = false`, workspace lints, a `DESIGN.md` (purpose, what it must not depend on, invariants carried over from `bin/risex-indexer/DESIGN.md`), and a row in `docs/architecture.md`.
- Layering (`docs/architecture.md:52-55`): `abi`, `order`, `state`, `views` stay free of files, clocks, threads and network. Nothing is moved into them. No crate may depend on a binary. `bin/risex-audit` must never be linked into the indexer.
- No new external dependency: the new crates use only crates already in the workspace. CI runs `cargo machete` and `typos`: no unused dependency in any manifest, no invented words.
- Commits: Conventional Commits, first line at most 100 characters (count it), unsigned, no attribution lines, new commits only, never `.serena/`. No push, merge or pull request without the owner. Install nothing. `data/mainnet` is never written.
- Out of scope, decided:
  - A borrowed `Shred<'a>`: a shred is sent over a channel to another thread right after it is parsed (`stream.rs:449`, `drive.rs:480`), so it must own its bytes.
  - Skipping the `input` hex decode (a speed change in a file kept diffable against its origin; the owner decides).
  - Replacing the gate's and the views tests' own monitor drivers by `risex-monitor` (changes what the gate measures).
  - A chain-id check in the audit tool's providers (a behaviour change).
  - The `follow` command and the timing harness tests stay (no owner decision).
  - "One apply-and-report step where five exist" (not surveyed; a later plan).

## Review Focus

1. A moved item whose visibility silently widens (`pub(crate)` to `pub`) and becomes API: list every such change in the write-up; prefer `#[doc(hidden)] pub` only where the binary needs it.
2. A re-export that hides a second copy: after each move, `rtk rg` shows the moved file exists once.
3. `cargo tree -p risex-audit` still showing `risex-indexer` through some other path after Task 1.
4. An inline `#[cfg(test)]` module that moved with its file and now needs a dev-dependency the new crate lacks (`exact.rs` tests use `reducer`; `pending.rs` tests use `monitor`).
5. Cross-crate calls on the per-transaction path (`Reducer::apply`, `Monitor::note_tx`) no longer inlined: judged by the `width` bench and, in CI, the gate.

---

### Task 0: Baseline

- [ ] On `origin/main`: `cargo nextest list --workspace` saved; `alloc-count` saved; `cargo bench -p risex-indexer --bench width` medians saved; `scripts/check-loc.sh origin/main` table saved; `cargo tree -p risex-audit -e normal | rtk proxy grep -c risex-indexer` (expected 1).

### Task 1: `risex-reducer`, and the audit tool stops linking the service

**Files:** Create `crates/risex-reducer/{Cargo.toml,src/lib.rs,DESIGN.md}`; move `bin/risex-indexer/src/reducer.rs` and `bin/risex-indexer/src/exact.rs` to `crates/risex-reducer/src/`; move `write_jsonl` (`bin/risex-indexer/src/lib.rs:19-35`) to `crates/risex-reducer/src/jsonl.rs`. Modify `bin/risex-indexer/{Cargo.toml,src/lib.rs}`, `bin/risex-audit/Cargo.toml`, `bin/risex-audit/src/{replay,shadow,statediff,views,shreds/checking}.rs` (import paths only), both binaries' `DESIGN.md`.

Dependencies of the new crate (all already in the workspace): `alloy`, `eyre`, `serde`, `serde_json`, `tracing`, `risex-layout`, `risex-order`, `risex-source` (no features: `RawStorage` is ungated), `risex-state`. No cycle: nothing below depends on it.

- [ ] Move the three pieces with `git mv` where a whole file moves. `exact.rs` keeps `use crate::reducer::Reducer`, which resolves in the new crate.
- [ ] `bin/risex-indexer/src/lib.rs`: `pub use risex_reducer::{exact, reducer, write_jsonl};` so `risex_indexer::reducer::Reducer` and every `crate::reducer` / `crate::exact` path inside the binary still resolve.
- [ ] `bin/risex-audit`: depend on `risex-reducer`, remove `risex-indexer`; the five files import from `risex_reducer`.
- [ ] `cargo tree -p risex-audit -e normal | rtk proxy grep -c risex-indexer` prints 0. Workspace tests, clippy.
- [ ] `bin/risex-audit/DESIGN.md:12-14` and `bin/risex-indexer/DESIGN.md:14-15`: state the dependencies as they now are.
- [ ] Commit `refactor: the reducer and the exact settling are a library both binaries use` with `Move: yes` and `Lines-Added`.

### Task 2: `risex-monitor`

**Files:** Create `crates/risex-monitor/{Cargo.toml,src/lib.rs,DESIGN.md}`; move `bin/risex-indexer/src/monitor.rs`, `monitor/runner.rs`, `monitor/consumer.rs` and `latency.rs`. Modify `bin/risex-indexer/{Cargo.toml,src/lib.rs}`.

Dependencies: `eyre`, `serde`, `serde_json`, `tracing`, `risex-state`, `risex-views`. The monitor uses threads, a clock and a file, which is why it is its own crate and not part of `risex-views`.

- [ ] In the new crate the files keep their shape: `src/monitor.rs` with `src/monitor/{runner,consumer}.rs`, and `src/latency.rs`; `lib.rs` declares `pub mod latency; pub mod monitor;`. `crate::latency` paths inside the monitor resolve unchanged.
- [ ] `bin/risex-indexer/src/lib.rs`: `pub use risex_monitor::{latency, monitor};` so `crate::latency::Histogram` in `drive.rs`, `sealed.rs`, `run.rs` and `risex_indexer::monitor::*` in tests and `benches/width.rs` still resolve.
- [ ] The inline tests of `pending.rs` use the monitor through the re-export; they stay in the binary.
- [ ] Workspace tests, clippy, `cargo bench -p risex-indexer --bench width --no-run`. `alloc-count` equal.
- [ ] Commit `refactor: the monitor, its runner and its consumer are a library` with `Move: yes` and `Lines-Added`.

### Task 3: The run's modules without cycles

Today `run` imports `sealed` and `pending`, and `sealed` and `storage` import `run` for its types and `confirm_grid`.

**Files:** Create `bin/risex-indexer/src/options.rs` and `bin/risex-indexer/src/grid.rs`; modify `run.rs`, `sealed.rs`, `storage.rs`, `books.rs`, `backfill.rs`, `lib.rs`.

- [ ] `options.rs` takes `run.rs:44-303`: `RunPaths` and `lock`, `OnError`, `RunOptions`, `ExactFiles`, `BookConfigs`, `Stopped`, `RunReport` and its impl. `grid.rs` takes `run.rs:306-375`: the `GRID_*` constants and `confirm_grid`.
- [ ] `run.rs` keeps `check_start`, `run`, `load_exact`, `guarded`, `finish_log`, `write_outputs`, and adds `pub use crate::options::{...};` for every moved public name, so `risex_indexer::run::RunOptions` in the tests and `main.rs` still resolves.
- [ ] `sealed.rs`, `storage.rs`, `books.rs`, `backfill.rs` import from `options` and `grid`, not from `run`.
- [ ] Check: `rtk rg -n 'use crate::run' bin/risex-indexer/src` shows no hit in `sealed.rs`, `storage.rs`, `pending.rs`, `books.rs`, `backfill.rs`.
- [ ] Tests, clippy. Commit `refactor(indexer): the run's options and the grid check are modules the two sides share` with `Move: yes`.

### Task 4: File splits in the service

Each split makes the old file a directory module (`drive.rs` stays, children under `drive/`), with `pub use` in the parent for every name used outside, so no caller changes. Line ranges are from a survey: verify before cutting.

- [ ] `drive.rs` (708): `drive/report.rs` takes the report types and latency bookkeeping (`:35-200`, `:348-384`, `:663-708`); `drive/fetch.rs` takes the sealed fetch (`:204-335`). `drive.rs` keeps the constants and the loop.
- [ ] `sealed.rs` (646): `sealed/snapshots.rs` takes `:493-537` and `:552-608`; `sealed/causes.rs` takes `:404-490`. These are methods of `SealedSide`: each child holds an `impl SealedSide` block; private fields the children read become `pub(super)` in a following commit without the trailer, if needed.
- [ ] `pending.rs` (580) and `monitor.rs` (621, now in its crate) are under the limit and their halves share state closely: leave them; say so in the write-up.
- [ ] After each: tests, clippy, `scripts/check-file-length.sh`. One commit per file, `Move: yes`: `refactor(indexer): the drive loop's reports and fetch are modules of their own`, `refactor(indexer): the sealed side's snapshots and stop causes are modules of their own`.

### Task 5: File splits in the audit tool

- [ ] `replay.rs` (1,120, on the length allow list): `replay/rows.rs` (`:111-206`), `replay/projection.rs` (`:233-293`, `:357-470`), `replay/margin.rs` (`:296-349`, `:473-727`). `replay.rs` keeps the ABI bindings, the arguments and `run`. Remove `bin/risex-audit/src/replay.rs` from the `ALLOW` list in `scripts/check-file-length.sh:11-12` if it is now under 800; if `run` alone keeps it over, leave the entry with the true number.
- [ ] `index.rs` (789): `index/stat.rs` (`:95-177`), `index/account.rs` (`:181-270`), `index/tx.rs` (`:274-328`), `index/check.rs` (`:332-789`). `index.rs` keeps the command enum, the argument types and `open`.
- [ ] `verify.rs`, `shreds/checking.rs`, `views.rs`, `mirror.rs`, `import.rs` are between 660 and 780 lines: split one only if it has a clean seam of pure functions against I/O (the survey shows one in `views.rs`: `:217-368` pure comparison against `:384-646` transport and fetch). Otherwise leave and record.
- [ ] Audit tests, clippy, file length. One commit per file, `Move: yes`.

### Task 6: Small leftovers

- [ ] The `SUBSCRIBE` constant exists in `crates/risex-source/src/shred/stream.rs:22-23` and `bin/risex-audit/src/shreds/recording.rs:15-16`: make the first `pub` and use it from the second. (Not a move: no trailer.)
- [ ] Document drift, documents only: `crates/risex-order/DESIGN.md:63` names `pending_mut()`, which is gone; `bin/risex-indexer/DESIGN.md` module table has no row for the runner and says write errors are ignored (`:181`) though they are counted; update the table for the modules this plan moved; `docs/architecture.md` crate list and dependency sketch get the two new crates.
- [ ] Commit `refactor(audit): the subscribe request is the stream's own` and `docs: the module tables and crate list as they are now`.

### Task 7: Proof and write-up

**Files:** Create `docs/audit/2026-11-structure.md`.

- [ ] `cargo fmt --all --check`, clippy with `-D warnings`, `cargo nextest run --workspace`, `cargo test --workspace --doc`, `RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps`, `cargo bench --workspace --no-run`, `scripts/check-loc.sh origin/main`, `scripts/check-move.sh --declared origin/main HEAD`, `scripts/check-file-length.sh`, the commit check.
- [ ] Test names equal to Task 0's list. `alloc-count` through `scripts/check-gate.sh`: every case ok. `width` bench medians against Task 0's. `risex-audit shadow` head against `origin/main`: 0 different fields.
- [ ] Write-up: the crate graph before and after (which crate depends on which), the internal import graph of `bin/risex-indexer` before and after (the cycles gone), files over 500 and over 800 lines before and after, each visibility change, each non-move line, what was left unsplit and why, and what was not verified (instruction counts and `typos` / `cargo machete` / `cargo deny` run only in CI).
- [ ] Commit `docs(audit): the structure moves and what each one changed`.

## Expected gain

A goal, not a promise: about 2,300 lines move out of the service binary into two libraries (reducer 770, monitor 1,400); the audit tool stops compiling the service; three import cycles in the service go; the two files over 800 lines in the binaries come under it or to one. Counted source lines rise by a few tens (the new `lib.rs` files and re-exports). No speed change is expected or accepted.
