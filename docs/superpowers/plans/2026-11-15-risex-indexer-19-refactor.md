# Cleanup, CI and Benchmarks Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Before the API is built on it, make the codebase checked on every push, measurable offline, smaller, and split along its real seams, without changing what it computes.

**Architecture:** No new behaviour. Seven tasks in an order that makes each later one safe: CI first (every later commit is checked), then a fixture and benchmarks in git (every later change is measured), then moves, then cuts, then the hot-path fixes one commit each with its number, then the one missing seam (the contracts version), then the size limits turned on. The reducer's results, the snapshot encoding, the log format and the index contents are the same before and after, and the plan proves it.

**Tech Stack:** Rust 1.96 (edition 2024), GitHub Actions, `cargo-nextest`, `cargo-deny`, `cargo-machete`, `typos`, `criterion` (already a dev-dependency). No new runtime dependency.

**Spec:** this plan is its own spec. It comes from the review of 2026-11-15 (three read-only reviewers: structure, duplication, hot path); every item below names the file and line the review found. The owner's request, verbatim: "I want it to be cleanest, fastest, most quality, dedup, decouple, modularize, review tree structure, code convention … add CI commitlint, code lint, etc. … Reuse audited framework, utilize simplify and ponytail to find a cut".

## Global Constraints

- **Same results.** After every task: `cargo test --workspace` passes, and the end snapshot of `risex-audit shadow` over the 1,000 recorded blocks is identical to `main`'s (`risex-audit diff-snapshots`: 0 different). At the end also: `history state-at` and `index check` on a copy of `data/mainnet` give 0 differences. `STATE_REVISION`, `SCHEMA_VERSION`, the log's `FORMAT` and the index's `BUILDER_VERSION` do not change; a change that would need one of them to change is out of scope, stop and report it.
- **Not slower.** Structural tasks (3, 4, 6, 7): 15 interleaved replays against `main`, median `apply_micros_total` not above beyond noise. Hot-path task (5): each fix is kept only if its benchmark or the replay improves or is unchanged and nothing else regresses; a fix that does not pay is reverted and listed as tried.
- **Moves are moves.** A commit that moves code changes no logic; a commit that changes logic moves nothing. Reviewable by `git diff --color-moved`.
- **Smallest change.** No new abstraction, trait, option or crate beyond the ones named here. Deletion beats addition. A file is split only where the review named separate responsibilities; the files it listed as "one job" stay whole.
- Install nothing on this machine (no `cargo install`, no brew, no `sudo`). Tools that are not installed here (`cargo-deny`, `cargo-machete`, `typos`) run in CI only; say which checks were not run locally.
- `/Users/tudo/repo/rise/risex-contracts` is read only. `data/mainnet` is never written; work on a copy.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged, so the workflows cannot run on GitHub in this plan: validate them by running each step's command locally where the tool exists, and say plainly that the first real CI run happens after the owner pushes.

## Size rules this plan turns on (Task 7)

- **Functions:** at most 100 lines, by clippy's `too_many_lines` (`too-many-lines-threshold = 100` in `clippy.toml`). A function that must stay longer carries `#[expect(clippy::too_many_lines, reason = "…")]`; the only planned one is the reducer's exhaustive event match after its large arms have become methods.
- **Files:** non-test source files at most 800 lines, checked by `scripts/check-file-length.sh` in CI; over 500 prints a warning. A file that must stay longer is in an allow list in that script with its reason.

## Review Focus

1. A moved function that silently changed: a default argument, an error message a test does not pin, a `pub` that became wider. The proof is the identical end snapshot and the unchanged test suite, plus `--color-moved`.
2. A removed command that something still needs: a test, a document's "Reproduce" section, the plan-17 or plan-18 audit tools. Every removal greps the whole repository, and every document that named the command gets one line saying it was removed and at which tag it still exists.
3. The feature gate on `risex-source`: a crate that builds only because another member of the workspace turns the feature on. Each library must build alone (`cargo check -p <crate>` and with `--no-default-features` where it has features).
4. Hot-path changes that alter ordering or ownership (the orderer taking a `Shred` by value, `Arc<TxLogs>`, polling the stream on the loop's task): pending must still equal sealed at every seal, and a rollback must still restore the same state.
5. `overflow-checks` in release turns a silent wrap into a panic. Every arithmetic site it can reach must already be an error path or provably in range; a mainnet replay must not panic.

---

### Task 1: CI and the commit check

**Files:** create `.github/workflows/ci.yml`, `deny.toml`, `typos.toml`, `rustfmt.toml`, `scripts/check-commits.sh`, `scripts/check-file-length.sh` (warn-only until Task 7), `.githooks/commit-msg`; modify `README.md` or create it (how to build, test, and enable the hook: `git config core.hooksPath .githooks`).

Template: `/Users/tudo/repo/rise/risex-backbone/.github/workflows/ci.yml` (same toolchain action, nextest, `Swatinem/rust-cache`). Differences: GitHub-hosted `ubuntu-latest`; no database; RocksDB needs `libclang` (present on the hosted image; if not, `apt-get install -y libclang-dev`).

Jobs, each one a step that fails the run:

| Check | Command |
|---|---|
| Format | `cargo fmt --all --check` |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` |
| Each library alone | `cargo check -p <crate>` for every crate under `crates/` |
| Tests | `cargo nextest run --workspace` and `cargo test --workspace --doc` |
| Benchmarks compile | `cargo bench --workspace --no-run` |
| Dependencies and licences | `cargo deny check` (advisories, licences, bans, sources) |
| Unused dependencies | `cargo machete` |
| Spelling | `typos` |
| Commit messages | `scripts/check-commits.sh origin/main..HEAD` on a pull request, the pushed range on a push |
| File length | `scripts/check-file-length.sh` |

The commit check is a shell script, not Node's commitlint: one regular expression, no toolchain to install. It accepts `type(scope)!: subject` with `type` in `feat fix docs chore refactor test perf style build ci revert bench`, a scope of lowercase names separated by commas, a subject that does not end in a full stop, a first line of at most 100 characters, and merge commits. It rejects a message that contains `Co-Authored-By` or `Generated with`. The same script is the `commit-msg` hook.

- [ ] **Step 1:** Write `scripts/check-commits.sh` with a self-test (`--self-test` runs it over a list of good and bad messages inside the script and exits non-zero on a wrong verdict). Run it over the whole history: record how many of the 197 commits fail and why; older commits are not rewritten, the check applies from this plan on.
- [ ] **Step 2:** `rustfmt.toml` with only what matches the code as formatted today (`cargo fmt --check` must still pass); `typos.toml` with the project's words; `deny.toml` allowing the licences the tree actually has (list them in the results).
- [ ] **Step 3:** The workflow. Run every command locally that can run here; for the three tools not installed, read their documentation through Context7 and keep the configuration minimal.
- [ ] **Step 4: Commit** (`ci: format, lint, test, dependency, spelling and commit checks`).

### Task 2: A fixture in git and benchmarks of the logic

**Files:** create `fixtures/replay/{start.snap.zst,blocks.rxl,README.md}`, `crates/risex-state/benches/reduce.rs`, `crates/risex-order/benches/orderer.rs`, `crates/risex-log/benches/codec.rs`; modify the three `Cargo.toml`s (`[[bench]]`, `harness = false`, `criterion` dev-dependency as the existing benches have it).

The fixture is cut from `recordings/replay-26946853` (git-ignored): the start snapshot compressed, and the first 100 blocks packed as one event-log segment by `risex-audit log pack`. Expected about 3 to 5 MB; if it is over 10 MB use 50 blocks. Its README says the blocks, the commands that made it, and the end state's hash.

- [ ] **Step 1:** Make the fixture; a test (`crates/risex-history/tests/fixture.rs`) replays it and asserts the end state equals the recorded hash, so a reducer change that alters results fails in CI, not only on a laptop.
- [ ] **Step 2: `reduce` bench:** apply all 100 blocks (throughput in transactions), and one group per event kind that occurs at least 100 times in the fixture: for each, the transactions holding that kind applied to a state positioned just before them (clone the positioned state outside the timed section).
- [ ] **Step 3: `orderer` bench** (shreds of the fixture's blocks through `on_shred` to `Ordered`), **`codec` bench** (`encode`, `decode`, seal and read of one segment).
- [ ] **Step 4:** Record the baseline of every benchmark in `docs/audit/2026-11-refactor.md` section 1, with criterion's own confidence interval. These are the numbers Task 5 moves.
- [ ] **Step 5: Commit** (`bench: a replay fixture in git; benchmarks of the reducer, the orderer and the log codec`).

### Task 3: Structure

One commit per item; each is a move.

- [ ] **3.1 `crates/risex-config`.** Move `bin/risex-indexer/src/{config.rs,versions.rs}` (`Emitters`, `load_tokens`, `Versions`, `Version`) into it with a `thiserror` `ConfigError`; the binaries convert at the edge. Add `Emitters::contracts() -> risex_state::state::Contracts` and use it at the six places that look contracts up by string (`main.rs:332,394`, `verify.rs:189`, `views.rs:580,673`, `import.rs:714`), and `Versions::newest()` for the two `at(u64::MAX).expect(..)`.
- [ ] **3.2 The network out of the readers.** `risex-source`: features `rpc` and `shred` (default on) gate those modules and their dependencies (`reqwest`, websocket, alloy providers); `risex-log`, `risex-history`, `risex-order` and `risex-index` depend on it with `default-features = false`. `risex-log` drops `tokio` if a `std::sync::mpsc::sync_channel` gives the same bounded non-blocking push (`try_send`); if a test shows it does not, leave it and say why. Check: `cargo tree -p risex-index -e normal` has no HTTP or websocket client (Review Focus 3).
- [ ] **3.3 `verify.rs` (1,565)** into `ctx.rs` (`VerifyCtx`, the `Contracts` builder, `signed`, the storage namespace constants, which today are repeated in `verify.rs:48`, `replay.rs:61`, `bootstrap.rs:38`, `import.rs:39`), `verify/seed.rs` (`Seeder`, `Entities`, `seed`) and `verify.rs` (`verify_tx` and the command).
- [ ] **3.4 `replay.rs` (1,442)** loses `diff.rs` (the diff types `statediff.rs` uses) and `chain.rs` (`view_or_revert` only, the duplicate in `views.rs:402-418` and `view` removed; `retry` from `import.rs:56`; `key`/`key_of` once; `write_jsonl` once, the copy in `run.rs:422` removed).
- [ ] **3.5 `follow.rs` (789)** into `drive.rs` (`drive`, `fetch`, `block_in_time`, the latency stages: what `run` shares) and `follow.rs` (the `follow` subcommand: `Digest`, `SealCheck`, `FollowReport`). **`run.rs` (855)** loses `ahead.rs` (`Ahead`) and `reducer.rs` (`Reducer`, `ErrorRow`, `InexactRow`).
- [ ] **3.6 `bin/risex-indexer/src/main.rs` (713):** the scan loop and its `Source` enum to `scan.rs`; one `emit_report` for the four "print JSON, write `--out`" blocks; the duplicated address closure once.
- [ ] **3.7 Small ones:** `bin/risex-audit/tests/common.rs` becomes `tests/common/mod.rs`; `risex-audit` installs the same tracing subscriber as the indexer (its libraries' warnings are dropped today); `Index::visit` and `disk_bytes` take `Table`, not `&str`; `IndexError::History` leaves the reader's error type if only the builder can produce it.
- [ ] **3.8** Tests, clippy, each crate alone, identical end snapshot, 15 interleaved replays. Record in the results document.

### Task 4: Cuts

Before the first removal, tag the commit `pre-cleanup` (local, not pushed). One commit per row; each greps the repository for the thing removed (Review Focus 2).

| Cut | Where | About |
|---|---|---|
| `risex-indexer tail` and the stream's `dup_hold` that only it uses | `tail.rs`, `tests/tail.rs`, `main.rs:488-512`, `shred/stream.rs:39,293-297,368-387` | 560 lines |
| `risex-audit report` | `report.rs`, `tests/report.rs` | 380 |
| `risex-audit stats` | `stats.rs`, `tests/stats.rs` | 190 |
| `risex-audit import-book` | `import.rs` `ImportArgs` and `run` | 60 |
| Test fixtures written many times | `State::new(Contracts{..})` at 12 sites; the inexact fixture in `risex-history/tests/inexact.rs` and `risex-index/tests/inexact.rs`; the log builders in `risex-audit/tests/index.rs` and `risex-index/tests/build.rs`; 7 `Meta` literals: into the existing `fixture` feature of `risex-state` and one shared log builder | 250 |
| The sampled ignored test the full one supersedes | `bin/risex-audit/tests/bootstrap.rs:541-689` | 149 |
| Eight `run_*` wrappers | `bin/risex-indexer/tests/run.rs`: one builder with defaults | 110 |
| Repeated `--config/--roots/--layout/--rpc` arguments and their loading | `collect.rs`, `verify.rs`, `replay.rs`, `bootstrap.rs`, `import.rs`: one `#[command(flatten)]` struct with `load()` | 60 |
| `RunReport` copying 13 `FollowReport` fields | `run.rs:326-384,812-825`: a shared struct, `#[serde(flatten)]`, the JSON unchanged (a test pins the keys) | 45 |
| Twin snapshot writers; three "keep the N slowest" inserts | `run.rs:433-488`; `follow.rs:220-255,295-305`, `shadow.rs:149-163` | 50 |
| Atomic write twice; a history snapshot written, read back and deleted | `risex-history/src/coverage.rs:62-66`, `files.rs:29-37,82-86`: `write_whole`, and `risex_store::encode` beside `decode` | 15 and one fsync per snapshot |
| Dead items and flags | `run_stream` (`stream.rs:110`), `ids.rs:69` `widen`, `book.rs:334-347`, `Index::dump` into its test, `FollowArgs --replay/--history-every`, `StreamConfig` knobs nobody sets become constants | 60 |
| `tokio` dev-dependency used to read a file | `risex-abi/tests/decode.rs`, `risex-state/tests/ids.rs` | 2 dependencies |
| Comments naming plan and review numbers | the sites the review listed | reworded |

Kept on purpose, and said so in the results: `collect`, `verify`, `replay`, `bootstrap`, `views`, `mirror`, `diff-snapshots`, `shadow`, `follow`, `scan`; the second histogram `LeadTimes` (replacing it would change reported lead times by up to 12.5 %); the five retry loops (different meanings).

- [ ] For each row: grep, remove, tests pass, commit. For a removed command, add one line to each document whose "Reproduce" section names it: removed in plan 19, present at tag `pre-cleanup`.
- [ ] At the end: lines of source and test before and after, per crate; identical end snapshot; 15 interleaved replays.

### Task 5: The hot path, one fix per commit, each with its number

For each: the benchmark of Task 2 or the replay before and after, kept only if it pays (Global Constraints).

- [ ] **5.1 Level scans.** `reduce.rs:832-849` calls `has_resting` up to four times per side per resting order: bind once. `reduce.rs:356` computes `open_steps` and `Book::cancel` (`book.rs:464`) computes it again: `cancel` returns it. Benchmark: `reduce`, the `PlaceOrder` and `CancelOrder` groups.
- [ ] **5.2 Copies in the orderer.** `on_shred` takes the `Shred` by value (`follow.rs:613` owns it); `Buf.txs` and `Ordered::Tx` hold `Arc<TxLogs>` instead of cloning (`orderer.rs:162-179,312,364`). Benchmark: `orderer`. Tests: pending equals sealed, rollback restores (Review Focus 4).
- [ ] **5.3 Decoding.** `risex-abi`'s `NAMES` uses the workspace's foldhash map, not the standard hasher (`lib.rs:77,116`). Then stop decoding every sealed log a third time only to learn whether it decodes (`run.rs:640-657`): `apply_tx` reports the logs it could not decode alongside its errors. Benchmark: `decode`, `on_seal` in the replay.
- [ ] **5.4 Parsing.** `shred/wire.rs:20-30` goes through `serde_json::Value` for quantities: a visitor for `u64 | &str`. The first shred of each block is deep-cloned before it is sent only to count differing copies (`stream.rs:412`): keep a digest. Benchmark: `shred_parse`.
- [ ] **5.5 Errors and shutdown** (correctness, not speed). `apply_tx` returns each error with its log index and event name; `MathError::Overflow` no longer stands for an invalid margin mode (`reduce.rs:527`) or a fractional leverage (`:515`): two variants. The pending error at `run.rs:624` logs the error. On the error path `run.rs:786` returns before `log.finish()`: finish the log, then propagate. `confirm_grid` awaited in the loop (`run.rs:674`) can hold it for 53 s: a total time limit of 10 s for the call and a warning past 1 s. Each with a test that failed first.
- [ ] **5.6 `overflow-checks = true` in `[profile.release]`** (`book.rs:125,469,498`, `book/settle.rs:76,88` use plain arithmetic on invariants a deserialized book does not re-check). Measure the replay; replay all of `data/mainnet`'s state ranges with it on: no panic (Review Focus 5). Keep it unless the cost is above 3 %; if above, make those sites checked arithmetic that returns `BookError` instead, and say which.
- [ ] **5.7 The reducer's large arms become methods** (`PlaceOrder`, `CancelOrder`, `OnSettleMakerChunk`, `OpenMarket_0`, as `take_level` already is). A move; the `reduce` bench must not change.
- [ ] **5.8 The thread hand-over, last, on its own.** `main.rs:298` spawns the stream and `follow.rs:591` receives over a channel: `shred_handover` is 9 to 25 µs at p50 against 3.4 µs to parse. Poll the stream future on the loop's own task. This cannot be measured offline: a 20-minute live run against a control in the same hour, on a link measured first. Kept only if `shred_to_applied` p50 and p99 are both no worse and `shred_handover` is clearly lower; otherwise reverted and reported with both tables. If the hour is degraded, do not decide: leave the change on a separate branch and say so.

### Task 6: The contracts version is checked

Today `Version.reducer` is parsed and never read, a segment's `Meta.contracts` is never looked at on replay, and `risex_store::CONTRACTS_TAG` is tied to nothing.

- [ ] **Step 1: Failing tests** in `crates/risex-history/tests/`: `a_state_range_ends_at_a_segment_of_another_contracts_label` (the range's `last` is the block before; `state_at` past it is an error naming the block and both labels); `an_anchor_inside_another_label_starts_no_range`; `a_log_of_one_label_is_unchanged` (the plan 16 fixture gives the same ranges). In `risex-config`: `the_reducer_entry_is_the_store_tag` moves here; delete `Version.reducer` if after this nothing reads it, otherwise say what does.
- [ ] **Step 2:** Implement in `Coverage::state_ranges` / the engine: a range covers only segments whose label equals `CONTRACTS_TAG`. `Reader` exposes each segment's label.
- [ ] **Step 3:** On a copy of `data/mainnet`: `history status` gives the same ranges as before (one label there). **Commit** (`feat(history): state exists only where the log's contracts label is the reducer's`).

### Task 7: Limits on, and the proof

- [ ] **Step 1:** `too-many-lines-threshold = 100` and `clippy::too_many_lines = "warn"` in the workspace lints (CI denies warnings). Fix what still exceeds it by extracting named steps; `#[expect(…, reason)]` only where a split would hurt (list each in the results). `scripts/check-file-length.sh` fails above 800 lines of non-test source, with its allow list and reasons.
- [ ] **Step 2: The proof,** written to `docs/audit/2026-11-refactor.md`:
  - `cargo test --workspace`, clippy, every CI command that runs here;
  - end snapshot of the 1,000-block replay identical to `main`'s; on a copy of `data/mainnet`, `history state-at` at three blocks equal to the same on `main`'s binary, and `index check` 0 differences;
  - every benchmark of Task 2 before and after, and the 15 interleaved replays against `main`;
  - one 20-minute live run against a `main` control in the same hour (the latency table), exit 0, pending equal to sealed;
  - lines of source and test before and after per crate, files over 500 and over 800, functions over 100;
  - the crate graph after, and `cargo tree` of the reader crates without the network.
- [ ] **Step 3:** Update `docs/superpowers/plans/2026-11-15-risex-indexer-20-api.md` where this plan moved what it names (`risex-config`, error rows). **Commit.**

## Not in this plan

- The API (now plan 21).
- Instruction-count benchmarks in CI (needs valgrind) and a profile-guided build: both need tools this plan may not install here. Criterion and the fixture come first; these are the next step if a 1 % change must be visible.
- The state import as its own crate (`risex-import`): only when the backfill makes anchors itself.
- Per-level cached weights in the order book, `clone_from` for the state, dense vectors for small id maps: each changes the snapshot encoding or pays only at ten times today's scale.
- Renaming crates (`risex-store` versus the index's `store.rs`), merging the three inexact row types, making `risex-state`'s modules private: churn without a caller that needs it.
- Deployment (Dockerfile, telemetry export): after the API, when there is a host.
