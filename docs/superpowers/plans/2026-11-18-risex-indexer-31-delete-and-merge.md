# Delete and Merge (convergence phase 3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A smaller repository that does exactly what it does today: copies become one, dead code goes, old names go.

**Architecture:** No behaviour changes and no structure changes in shipped code. Test and bench helpers that are copied between crates move to one dev-only crate, `crates/risex-testkit`. The gate and the bench use the real shred parser instead of their copies. The binary is built as `shred-indexer` by a `[[bin]]` name; packages and crates keep their names.

**Tech Stack:** Rust 1.96, cargo dev-dependencies, the gates of phase 0.

**Spec:** `docs/superpowers/specs/2026-11-17-convergence-design.md` (section 3 rules, phase 3).

## Global Constraints

- Behaviour-preserving. `cargo nextest run --workspace` passes with the same test names as `origin/main` (1,006), except tests an owner decision removes (Task 9). A test body may change only to call the shared helper; no assertion is changed, weakened or removed.
- `alloc-count` is equal to `origin/main` on every case within the gate's slack (`cargo run --locked -q --release -p risex-gate --bin alloc-count`). Any commit touching `crates/*/src` or `bin/*/src` states the before and after.
- One commit per task step that says "Commit". Conventional Commits, first line at most 100 characters (count it), unsigned, no attribution lines. Never commit `.serena/`. New commits only, no history rewriting.
- `scripts/check-loc.sh` counts only `crates/*/src` and `bin/*/src`. The new crate adds counted lines while the lines it removes are in `tests/` and `benches/`, which are not counted: that commit carries `Lines-Added: <n> shared test kit, removes <m> lines of tests and benches` with true numbers. Every other commit lowers or keeps the counted total.
- The write-up reports two totals, before and after: counted source lines, and all `*.rs` lines in the workspace plus `benches/state-update` (`git ls-files '*.rs' | xargs wc -l`).
- No new external dependency. CI runs `typos`, `cargo machete` and `cargo deny`: a dev-dependency that nothing uses fails the build, so each crate gets `risex-testkit` only when one of its tests or benches uses it.
- `docs/audit/` and `docs/superpowers/` are history: not edited, old names stay there.
- `crates/risex-source/src/shred/wire.rs` is a file kept diffable against its origin (`shred/mod.rs:3-6`): add to it, do not reorder or delete in it.
- No push, merge or pull request without the owner. Install nothing. `data/mainnet` is never written.
- Out of scope, decided: removing the test-only wrappers `record` / `projected_chunks` (about six lines against forty call sites); the audit binary's dependency on the indexer binary, tracing and provider set-up shared between binaries (phase 4); the two histograms (different bucket schemes); `sync_dir` in two crates with no edge between them.

## Review Focus

1. A shared helper that differs slightly from one of the copies it replaces (a `.take(n)`, `from: None` against `Some`, a renumbered `tx_index`): the test still passes but now tests something else. Each merge lists the differences and keeps them as parameters; the commit body names them.
2. A dev-dependency cycle that makes two copies of a crate's types: shows as a type mismatch in unit tests (`#[cfg(test)]` modules). The kit is used from `tests/` and `benches/` only, never from `src`.
3. Benchmark ids renamed in Task 8 that a script or document reads by name (`scripts/charts.py`, `benches/state-update/README.md`): renamed together or not at all.
4. The gate's `parse_frames` case changing its counts when it starts using the real parser: expected equal; if not, the old copy was measuring something else, which is a finding to record, not to hide with `Perf-Accepted`.
5. A renamed binary that a script still launches by the old path: `scripts/live-compare.sh` takes paths as arguments; `docs/benchmarking.md:76` names the path.

---

### Task 1: The gate's own tolerances

**Files:** Modify `crates/risex-gate/tests/cases.rs:104-123`, `scripts/gate-thresholds.json`, `docs/audit/2026-11-gates.md` is history (do not edit); record in this plan's write-up.

- [ ] Run `alloc-count` ten times on `origin/main`; record the min and max allocations of the four non-stable cases (`reduce_all`, `reduce_reporting`, `monitor_replay`, `sweep`).
- [ ] `scripts/gate-thresholds.json`: `monitor_replay.allocs_slack_pct` becomes four times its measured spread in percent, rounded up to two digits (it was 0.02 at 200,000 allocations; the case now makes about 20,300). Leave the others unless their measured spread times four exceeds their slack.
- [ ] `cases.rs`: the flat 1 % allowance for non-stable cases (`a.abs_diff(b) * 100 <= a`) becomes 6 %, the widest slack in the thresholds file, with a one-line comment naming the file. Run the test 40 times (`cargo nextest run -p risex-gate the_allocation_counter --stress-count 40` or a shell loop): 40 passes.
- [ ] `scripts/check-gate.sh --self-test` passes. Commit `test(gate): slacks that match the counts as they are now`.

### Task 2: Dead code

**Files:** Modify `crates/risex-order/src/follower.rs:63`, `crates/risex-history/Cargo.toml:27`, `crates/risex-store/src/lib.rs:151`.

- [ ] For each, confirm zero references with Serena `find_referencing_symbols` and then `rtk rg` over the workspace and `benches/state-update` before deleting.
- [ ] Delete `Follower::pending_mut`. Remove the unused `fixture` feature from history's dev-dependency on `risex-state`. `risex_store::sync_dir` loses `pub`.
- [ ] Not deleted: `ShredTx::tag` (the diffable file). Test-only `pub` functions listed in the survey stay (they are the tests' way in).
- [ ] Workspace tests, clippy. Commit `refactor: remove a method, a feature and a pub that nothing uses`.

### Task 3: One shred frame parser

**Files:** Modify `crates/risex-source/src/shred/wire.rs`, `crates/risex-source/src/shred/stream.rs:222-274`, `crates/risex-source/src/shred/mod.rs` (or `lib.rs`) for the export, `crates/risex-gate/src/lib.rs:152-207`, `crates/risex-source/benches/shred_parse.rs:13-70`, `crates/risex-gate/Cargo.toml` if a feature is needed.

- [ ] Read how the gate depends on `risex-source` (default features off) and which feature gates `stream.rs`. The frame types (`Frame`, `Params`, the no-state shred) and `quantity` must be reachable without the network feature: append them to `wire.rs` if they are only in `stream.rs`, and export them `#[doc(hidden)] pub` under one path, `risex_source::shred::wire`.
- [ ] The gate and the bench delete their copies and use that path. `stream.rs` uses the same items.
- [ ] `alloc-count`: `parse_frames` and `orderer` equal to before (Review Focus 4). `cargo bench -p risex-source --bench shred_parse --no-run` compiles. Workspace tests.
- [ ] Commit `refactor(source): the gate and the bench parse frames with the stream's own types`.

### Task 4: The audit binary loads its configuration once

**Files:** Modify `bin/risex-audit/src/replay.rs:737-742`, `bin/risex-audit/src/bootstrap.rs:501-505`, `bin/risex-audit/src/shreds/checking.rs:530-539`.

- [ ] Each of the three calls `ChainArgs::load` (or loads roots and layout) and then loads the same files again. Use the first result; where `Exact::load` reloads, add `Exact::from_parts(roots, layout, ..)` in `bin/risex-indexer/src/exact.rs` only if it is shorter than the reload it removes, otherwise leave that one and record it.
- [ ] Audit tests pass. Commit `refactor(audit): the chain files are loaded once per command`.

### Task 5: The log's file names in one place

**Files:** Modify `crates/risex-log/src/lib.rs` (export), `open.rs:24`, `reader.rs:57,84`, `writer.rs:219`, `segment.rs:148`; `bin/risex-indexer/src/backfill.rs:229`, `start.rs:43`; `crates/risex-index/src/build.rs:65,165`; `bin/risex-audit/src/log.rs:163,166`, `index.rs:92`.

- [ ] `pub const SEGMENTS_DIR: &str = "segments"` and `pub const OPEN_FILE: &str = "open.rxl"` in `risex-log`; `pub const INDEX_DIR: &str = "index"` in `risex-index`. Every literal listed uses the constant. No path changes: a test asserts `SEGMENTS_DIR == "segments"`, `OPEN_FILE == "open.rxl"`, `INDEX_DIR == "index"` so a rename is a deliberate act.
- [ ] Workspace tests. Commit `refactor(log,index): directory and file names are constants, not repeated literals`.

### Task 6: Test helpers inside one crate

No new crate here: each crate's `tests/common/mod.rs` already exists. Read each group's copies and their differences before merging (the survey's groups G8, G9, G15, G16, G17).

**Files (indexer):** `bin/risex-indexer/tests/common/mod.rs` and `tests/{start,replay,monitor,monitor_split,split,split_thread,seal_cost,monitor_log,monitor_touched,monitor_batch,monitor_shards,run,follow}.rs`.

- [ ] The deposit world and deposit builders (`start.rs:22-63`, `replay.rs:25-71`, `monitor.rs:40-76`) use common's (`common/mod.rs:44-79`); `monitor.rs` keeps BOB as a parameter or a second call. `monitor.rs`'s `options` and `run_over` (`:114-198`) become calls to common's `options`, `run_from_logged`, `run_started` with the extra arguments they need.
- [ ] One each in common: `lines(dir)`, `written(dir)`, `SlowBook` (delay as a field), `env()`, a `monitor_options(shards, wake)` builder replacing the three functions and the inline literals, `snapshot_names`.
- [ ] Files that do not use `mod common` yet may start to; `benches/width.rs` is Task 7.
- [ ] `cargo nextest run -p risex-indexer`: same test names, all pass. Commit `test(indexer): the test files share one set of helpers`.

**Files (state):** `crates/risex-state/tests/common/mod.rs` and `tests/{book_settle,order_totals,pending_view,apply_tx,touched,reduce_other,reduce_book,reduce_gaps,oracle,reduce_oracle}.rs`.

- [ ] `encoded`, `deposit`/`withdraw` (extra arguments as parameters), `booked`, `e18`, `tenths` move to common. The three `chunk` helpers collide by name with common's different `chunk`: name the merged one `resting_chunk` and leave common's alone.
- [ ] `cargo nextest run -p risex-state`. Commit `test(state): the test files share one set of helpers`.

### Task 7: Test and bench helpers across crates: `risex-testkit`

**Files:** Create `crates/risex-testkit/{Cargo.toml,src/lib.rs,DESIGN.md}`; add to the workspace members; modify the tests and benches named below and their crates' `[dev-dependencies]`. `publish = false`.

Dependencies of the kit: `risex-abi`, `risex-state`, `risex-store`, `risex-log`, `risex-source`, `risex-order`, `risex-views`. Crates below it (`state`, `store`, `log`, `source`, `order`, `views`) reach it through a dev-dependency cycle, which cargo allows for `tests/` and `benches/` targets.

- [ ] **First, prove the cycle.** Kit with one function, `replay_fixture(blocks: usize) -> (State, Vec<Block>)` (group G1: anchor `anchors/26946852.snap` plus blocks from 26,946,853; paths from the kit's `CARGO_MANIFEST_DIR`). Use it from `crates/risex-views/tests/common/mod.rs:264-276` and `crates/risex-state/tests/order_totals.rs:218-231`. If either fails to compile with a type mismatch, stop this task: delete the kit, keep Task 6, record the error in the write-up.
- [ ] G1: every loader listed in the survey uses `replay_fixture` (or `replay_state()` / `replay_blocks(n)` for the state-only and blocks-only copies); the gate keeps its event-name warm-up at its call site. `benches/state-update` is a separate workspace: leave it.
- [ ] G2, G3: `scale_mark` and `multiplied` (five and two identical copies).
- [ ] G5: `shreds_of(blocks, from: bool, renumber: bool)` for the four copies; each caller passes what its copy did.
- [ ] G4: `reference_units(state, bookless: bool)` for the three indexer copies; views' `sweep_unhealthy` is built differently and stays.
- [ ] G7: `monitor_start(state, shards, wake)` for the gate and the views bench; the `Rig` structs differ and stay.
- [ ] G10, G11, G14: `meta(contracts)`, `log_range_with_anchor(..)`, `snapshot(path, n, state)`, `rewritten_by(..)`.
- [ ] G12, G13: the bookless-oracle market with `place(owner)` (history and index, identical), and the index log builders (index and audit; audit's `withdrawn(u8)` becomes a caller-side conversion).
- [ ] After each group: the crates touched pass their tests, benches compile (`cargo bench --workspace --no-run`), `cargo machete` would be clean (every added dev-dependency is used; every dev-dependency a test no longer needs is removed).
- [ ] `alloc-count` equal (the gate's cases now build through the kit; the measured `run` must not change).
- [ ] Commit once per group or once for all, each with the `Lines-Added` trailer it needs: `test: the fixture loaders and builders live in one test kit`.

### Task 8: Old names

**Files:** every `*.rs` and `DESIGN.md` / `README.md` occurrence outside `docs/audit` and `docs/superpowers` of "step B", "step C", "Steps B and C"; `bin/risex-indexer/Cargo.toml`; `README.md:87`, `docs/architecture.md:44,56,197`, `docs/benchmarking.md:71,76,84`, `scripts/live-compare.sh:6`, the two binaries' `DESIGN.md`, `crates/risex-state/DESIGN.md:19`, `crates/risex-config/DESIGN.md:14`.

- [ ] "step B" becomes "the exact recheck", "step C" becomes "the wake filter", in comments, messages, test names (`a_small_move_wakes_fewer_accounts_than_the_recheck_rechecks` is clumsy: use `a_small_move_wakes_fewer_accounts_than_are_rechecked`; `the_wake_filter_equals_the_recheck_and_the_verdicts_on_random_populations`, and its 20,000 variant). Fields `b` / `c` in `tests/wake.rs` become `recheck` / `wake`. Renaming a test is allowed here; its body is not touched otherwise. List old and new test names in the write-up.
- [ ] Bench ids `total/c`, `ticks/b`, `ticks/c` become `total/wake`, `ticks/recheck`, `ticks/wake`; labels in `benches/state-update/src/main.rs` (`this-indexer-B`, `this-indexer-C`, "step B", "step C") become `this-indexer-recheck`, `this-indexer-wake`. First `rtk rg` for every reader of those ids and labels (`scripts/charts.py`, `benches/state-update/README.md`, result files that are committed): rename them together; if a committed result file carries the old label and a chart is drawn from it, rename there too and regenerate nothing.
- [ ] `docs/health-detection.md:9-10` keeps its note that the old names appear in the plans and audit documents.
- [ ] The binary: add to `bin/risex-indexer/Cargo.toml` `[[bin]] name = "shred-indexer"`, `path = "src/main.rs"`. The package stays `risex-indexer` and the library `risex_indexer`, so `-p risex-indexer` and every `use risex_indexer::` hold. Documents that name the executable say `shred-indexer`; documents that name the package (`-p risex-indexer`) are left. Check `config/versions.toml:2` and `bin/risex-audit/src/shreds/checking.rs:51`: change only if they name the executable.
- [ ] `cargo build --release -p risex-indexer` produces `target/release/shred-indexer`; `shred-indexer --help` shows `shred-indexer` in its usage line. Workspace tests, bench compile.
- [ ] Commit `refactor: the recheck and the wake filter by name, and the binary is shred-indexer` (two commits if clearer).

### Task 9: Held for the owner

Do none of these. Report sizes and what each removal would take, so the owner can decide:

- The `follow` command: `src/follow.rs` (136 lines), its handler and arguments in `main.rs` (51), two report fields in `drive.rs`, `tests/follow.rs` (1,012 lines, 29 tests, of which some test `drive()` and `Follower` directly and would stay). It is the only non-test user of `risex_order::Follower`.
- Timing harnesses: `bin/risex-indexer/tests/seal_cost.rs` (221 lines, prints timings, asserts nothing without `RISEX_LOG_DIR`), and the ignored `monitor_log.rs` (two tests, 219 lines) and `monitor_touched.rs` (127).
- The six ABI events declared only in `script/legacy/` at `v0.1.30` (`EmergencyCleared`, `EmergencyTriggered`, `SetMaxPriceAge`, `SetOracle`, `SetStork`, `SetTokenOracle`): matched only in `crates/risex-index/src/names.rs`; a re-sync from `src/` drops them. They may have been emitted on mainnet by earlier deployments: check the subgraph (`https://subgraph.risechain.com`) for any such log before the owner decides, and report the count.

### Task 10: Proof and write-up

**Files:** Create `docs/audit/2026-11-delete-and-merge.md`.

- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, `cargo test --workspace --doc`, `cargo bench --workspace --no-run`, `scripts/check-loc.sh origin/main`, `scripts/check-commits.sh`, `scripts/check-file-length.sh`. In `benches/state-update`: `cargo check --all-targets`.
- [ ] Test names: `cargo nextest list --workspace` on `origin/main` and on head, diffed; the only differences are the renames of Task 8.
- [ ] `alloc-count` against `origin/main` through `scripts/check-gate.sh`: every case ok. `risex-audit shadow` head against `origin/main` over the recorded blocks: 0 different fields (Tasks 3 to 5 touch shipped code).
- [ ] Write-up: the two line totals before and after, per task what it removed, each merged helper with the differences it kept as parameters, Task 9's report, what was not verified (`typos`, `cargo machete`, `cargo deny` run only in CI; instruction counts).
- [ ] Commit `docs(audit): what was deleted and merged, and what waits for the owner`.

## Expected gain

A goal, not a promise: about 900 lines of tests and benches removed against about 250 added in the kit, and 100 to 150 counted source lines removed by Tasks 2 to 5. Task 9, if the owner says yes to all three, is about 1,700 more, most of it tests. No speed change is expected or accepted.
