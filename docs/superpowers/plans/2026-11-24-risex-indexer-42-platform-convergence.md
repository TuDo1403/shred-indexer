# Platform and convergence (plan 42) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The indexer becomes an engine generic over a `Dapp` with a plugin host, RISEx its one dapp, the risk
monitor and five more plugins on it; then every crate converges until two review rounds find nothing.

**Architecture:** Phase 1 is serial (one writer): moves first, then the seam (`rise-plugin`), the generic
storage, the engine out of the binary, the host and the plugins. Phase 2 runs one session per crate group in
its own worktree. Phase 3 is whole-repo rounds until the stop rule holds.

**Tech Stack:** Rust 2024 (toolchain in `rust-toolchain.toml`), tokio, alloy 2, RocksDB, memmap2, criterion,
gungraun + Valgrind (gate, in a Linux container), proptest, nextest.

**Spec:** `docs/superpowers/specs/2026-11-24-platform-convergence-design.md`

## Global Constraints

- The rules of `docs/superpowers/specs/2026-11-17-convergence-design.md` §3 hold: one concern per commit; a
  behaviour-preserving change proves identity; a change under `risex-state` or `risex-views` (or their new homes)
  reruns the monitor's equality; a move is checked as a move; source lines are a ratchet (`Lines-Added: <n>
  <reason>` trailer); no test weakened; the speed gate passes; a claimed gain that does not show is reverted;
  nothing new on the shred path; one writer per set of files.
- Commits: `git -c commit.gpgsign=false commit`; first line `type(scope): subject`, ≤ 100 characters, no full
  stop; no `Co-Authored-By` or `Generated with` line. Nothing is pushed.
- Binary names `shred-indexer`, `risex-audit`, `feed-watch`, their CLI flags, `deploy/`, snapshot bytes and
  `REVISION` stay, except where a task says otherwise (task 14 bumps `REVISION`).
- `crates/rise/*` never depends on `crates/risex/*` or `crates/plugins/*`; a plugin never depends on
  `rise-engine`. `rise-order`, `rise-plugin`, `risex-state`, `risex-views` and every plugin's extract half
  open no file, thread, socket or clock.
- Speed gate: `scripts/gate-local.sh <ref> <out.json>` for the merge base and the head, then
  `scripts/check-gate.sh <base.json> <head.json> <range>`. Baseline: `docs/audit/2026-11-converge-baseline.md`.
- Proof data lives in the main checkout: link `data` and `recordings` read-only into a worktree
  (`ln -s /Users/tudo/repo/rise/risex-indexer/data data`, same for `recordings`); never write into them.
- Serena: in a worktree, call `activate_project` with the worktree's absolute path before any Serena edit.
- Docs: `docs/architecture.md` ≤ 150 lines; each `DESIGN.md` ≤ 60; comments say why; no plan numbers or dates
  in code.

## Review Focus

1. A rollback while non-risk plugins hold state: after it, each plugin's alerts and intents equal a fresh start
   from the restored state (task 10 test `a_rollback_leaves_every_plugin_as_a_fresh_start`).
2. A restart with alerts active: each active alert is raised once again, none is cleared, no duplicate raise
   follows (task 10 test `a_restart_raises_each_active_alert_once`).
3. A feed reader meeting a ring of another plugin, or an older `feed-watch` meeting the new risk ring: the risk
   ring's bytes are unchanged, and an unknown plugin id is refused as `Unsupported`, never misparsed (task 9 test
   `a_frame_of_an_unknown_plugin_is_refused`).
4. A snapshot written before `STATE_REVISION` 6: `run` refuses it naming the revision, `serve` re-imports (task 14
   test `a_revision_5_snapshot_is_refused_and_serve_reimports`).
5. Replicas whose count changed between restarts: the union of `--partition 0/2` and `1/2` units equals `1/1`
   (task 16 test `two_partitions_together_equal_one`); a replay range outside what history covers is refused as
   not covered, never answered short (task 11 test `a_range_before_the_first_anchor_is_refused`).

---

## Phase 1 tasks

Read before starting any task: the spec, `docs/architecture.md`, and the `DESIGN.md` of every crate the task
names. Every task ends with: `cargo clippy --locked --workspace --all-targets -- -D warnings`,
`cargo nextest run --locked --workspace` (the test count may only rise, and only by the task's new tests),
`scripts/check-loc.sh <task base>`, the gate (`scripts/gate-local.sh` on the task base and the head, then
`scripts/check-gate.sh`), and a commit per concern. "Proofs" lists what else must give 0 differences; the
commands are in the table at the end of this phase.

### Task 0: Base on main (plan 38's service, contracts v0.1.31)

**Files:** a merge commit; `docs/audit/2026-11-converge-baseline.md`.

- [ ] **Step 1:** `git merge --no-ff origin/main` (bef13da: #28 the service, #29 contracts v0.1.31 with delist)
  into `tudo/converge-39`. Main's edits land in tasks 1–6's paths and names; no old path or crate name returns.
  `crates/rise/*` stays free of RISEx: `REDUCED_TAGS` joins `CONTRACTS_TAG` in `risex-state`;
  `rise_log::Reader::coverage_of` and `coverage_except` take `&[&str]` as on main; `rise_history::History::open`
  takes the label set from its caller in place of one label. Main's pinned values (reducer version, error texts,
  snapshot bytes, `audit/mirror.lock` hashes) are kept byte for byte.
- [ ] **Step 2:** clippy and nextest pass; the test count is the pre-merge head's plus the tests main added;
  `scripts/check-layers.sh` passes.
- [ ] **Step 3:** Proofs 1a, 1b, 2, 3a, 6a, 6b and 6e with base = bef13da (its paths and package names) and
  head = the merge: 0 differences. The gate on bef13da and the merge.
- [ ] **Step 4:** Add the post-merge rows to `docs/audit/2026-11-converge-baseline.md` (bef13da and the merge:
  source lines per package, test count, gate); later tasks measure against them. Commit.

### Task 1: Directories (a pure move)

**Files:** every `crates/<name>` to `crates/<group>/<name>`; `Cargo.toml`; the path list below.

| Group | Crates |
|---|---|
| `crates/rise/` | `risex-source`, `risex-order`, `risex-log`, `risex-store`, `risex-history`, `risex-feed` |
| `crates/risex/` | `risex-abi`, `risex-config`, `risex-state`, `risex-layout`, `risex-import`, `risex-reducer`, `risex-views`, `risex-monitor`, `risex-index`, `risex-api` |
| `crates/dev/` | `risex-testkit`, `risex-gate` |

- [ ] **Step 1: The silent breakages first, each with a failing self-test.** `scripts/check-loc.sh`: the regex
  becomes `^(crates/[^/]+/[^/]+|bin/[^/]+)/src/.*\.rs$`; add a self-test case with `crates/g/a/src/x.rs` that
  must be counted. `ci.yml` gate guard: test for `scripts/gate-run.sh` at the base, not the gate's
  `Cargo.toml`. `bin/risex-audit/src/mirror.rs` `SCANNED` and the 93 paths in `audit/mirror.lock`: new paths;
  its `tests/mirror.rs` literals follow.
- [ ] **Step 2: The loud ones.** `members = ["crates/*/*", "bin/*"]` and the 17 `path =` entries;
  `scripts/check-file-length.sh` ALLOW path; `scripts/sync-abi.sh`; `typos.toml`; `ci.yml` per-library loop
  (`for crate in crates/*/*`); one more `../` in every `CARGO_MANIFEST_DIR`/`include_str!` path of a moved
  crate (`risex-config/tests/versions.rs`, `risex-layout/tests/fields.rs`, `risex-testkit/src/lib.rs`,
  `risex-gate/src/lib.rs` and `tests/cases.rs`, `risex-source/tests/{rpc_source,file_source}.rs`,
  `risex-abi/{benches,tests}/decode.rs`, `risex-state/tests/ids.rs`, `risex-log/benches/codec.rs`,
  `risex-history/tests/fixture.rs`, `risex-reducer/src/exact.rs`); `benches/state-update/Cargo.toml`;
  relative links in `DESIGN.md`, `README.md`, `fixtures/replay/README.md`.
- [ ] **Step 3:** `git mv` the directories; commit with the trailer `Move: yes`; `scripts/check-move.sh` passes.
- [ ] **Step 4:** `cargo build --locked --workspace --all-targets` and the suite: same test count as task 0.
  `scripts/check-loc.sh` total unchanged. Commit the path fixes separately from the move.

### Task 2: Rename the crates that are already generic; the layer check

**Files:** `crates/rise/{risex-source,risex-order,risex-log}` to `rise-source`, `rise-order`, `rise-log`
(package names, directories, `risex_x::` paths in code, docs and `Cargo.toml`s); create
`scripts/check-layers.sh`, `scripts/layers-allow.txt`; `ci.yml`.

**Interfaces:**
- Produces: `scripts/check-layers.sh` exits 1 when a package under `crates/rise/` has a normal dependency on a
  package under `crates/risex/` or `crates/plugins/`, or a package under `crates/plugins/` depends on
  `rise-engine`, unless the edge is listed in `scripts/layers-allow.txt` (`<from> <to>` per line). Dev-dependencies
  are not checked (testkit cycles are allowed).

- [ ] **Step 1:** `scripts/check-layers.sh --self-test` on a canned `cargo metadata` JSON: an allowed edge
  passes, an unlisted one fails, a dev edge passes. Run it: fails (script absent).
- [ ] **Step 2:** Write the script with `cargo metadata --format-version 1 --no-deps` and `jq`; seed the allow
  file with today's edges (`risex-store risex-state`, `risex-history risex-state`, `risex-history risex-store`,
  `risex-feed risex-state`, `risex-feed risex-views`); add it to `ci.yml` after "Source lines".
- [ ] **Step 3:** Rename the three crates. The binary names do not change. The on-disk names (`RXLO`, `RXLS`,
  `open.rxl`) do not change.
- [ ] **Step 4:** Suite and gate: instructions equal the base within the measured spread (a rename changes no
  code). Commit: one commit per crate.

### Task 3: `rise-plugin`, the seam

**Files:** create `crates/rise/rise-plugin/{Cargo.toml,DESIGN.md,src/lib.rs,src/dapp.rs,src/plugin.rs,src/effects.rs,tests/toy.rs}`;
modify `crates/risex/risex-views/src/publish.rs` (`At` re-exported from `rise_plugin`).

**Interfaces (Produces, exact):**

```rust
// dapp.rs
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct At { pub block: u64, pub tx: u32 }          // moved from risex_views::publish, same derives
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied { pub errors: u32, pub undecodable: u32 }
pub trait Dapp: Clone + Send + 'static {
    type State: Clone + PartialEq + Send + Sync + Serialize + DeserializeOwned + 'static;
    type Touched: Default + Send + 'static;
    fn reducer_version() -> String;
    fn new(state: Self::State) -> Self;
    fn state(&self) -> &Self::State;
    fn into_state(self) -> Self::State;
    fn apply(&mut self, block: u64, ts: u64, tx: &TxLogs, words: Option<&str>) -> Applied;
    fn begin_block(&mut self, block: u64, ts: u64);
    fn stand_in(&self) -> Self;
    fn copy_for(&self, old: &Self) -> Self;
    fn report_touched(&mut self, on: bool);
    fn take_touched_into(&mut self, into: &mut Self::Touched);
}
// plugin.rs
pub enum Route { To(u64), All }
pub enum Frame<R> { Record(R), Suspect(At), Settled, Reset, Commit(At), Time { block: u64, ts: u64 } }
pub struct TxView<'a, D: Dapp> { pub at: At, pub logs: &'a TxLogs, pub touched: &'a D::Touched, pub failed: bool }
pub trait Plugin<D: Dapp>: Send + 'static {
    type Record: Send + 'static;
    type Worker: Worker<Record = Self::Record>;
    const NAME: &'static str;
    const CRITICAL: bool = false;
    const WANTS_TIME: bool = false;
    fn note(&mut self, tx: &TxView<'_, D>);
    fn time(&mut self, _block: u64, _ts: u64) {}
    fn extract(&mut self, s: &D::State, out: &mut Vec<Self::Record>);
    fn full(&mut self, s: &D::State, out: &mut Vec<Self::Record>);
    fn rolled_back(&mut self, s: &D::State, out: &mut Vec<Self::Record>) { self.full(s, out) }
    fn sealed(&mut self, _block: u64) {}
    fn route(r: &Self::Record) -> Route;
    fn worker(&self) -> Self::Worker;
}
pub trait Worker: Send + 'static {
    type Record: Send + 'static;
    type Output: Send + Serialize + 'static;
    fn on(&mut self, f: Frame<Self::Record>, fx: &mut Effects<Self::Output>);
    fn full_output(&self, _fx: &mut Effects<Self::Output>) {}
    fn finish(&mut self, _out: &Path) -> io::Result<()> { Ok(()) }
}
pub trait Codec: Sized {                               // a record that goes to the feed
    const MAX_BYTES: usize;
    fn kind(&self) -> u8;
    fn encode(&self, out: &mut [u8]) -> Result<usize, TooLarge>;
    fn decode(kind: u8, bytes: &[u8]) -> Result<Self, Malformed>;
}
// effects.rs
pub struct Effects<O> { pub out: Vec<O>, pub intents: Vec<Intent>, pub alerts: Vec<Alert> }
pub struct Intent { pub key: B256, pub to: Address, pub data: Bytes, pub deadline_block: u64, pub priority: u8 }
pub enum Severity { Warn, Page }
pub struct Alert { pub name: &'static str, pub subject: u64, pub active: bool, pub severity: Severity, pub value: i128 }
```

- [ ] **Step 1: Failing test** `tests/toy.rs::a_toy_dapp_and_plugin_run_by_hand`: a `Counter` dapp (state: a
  `u64` count of logs; touched: `bool`), a plugin whose `extract` pushes the count when touched, a worker that
  raises an `Alert { name: "even", subject: 0, active: count % 2 == 0, .. }`; drive 3 transactions by hand and
  assert the worker saw records `[1, 2, 3]` and the alerts `[false, true, false]`.
- [ ] **Step 2:** Write the crate (deps: `rise-source`, `alloy-primitives`, `serde`; no I/O). `risex-views`
  re-exports `At` from it so nothing else changes yet.
- [ ] **Step 3:** Suite passes; `scripts/check-layers.sh` passes. Commit.

### Task 4: `rise-store`, generic

**Files:** `crates/rise/risex-store` → `crates/rise/rise-store`; `CONTRACTS_TAG` and `reducer_version()` to
`crates/risex/risex-state/src/lib.rs`; `tests/snapshot.rs` and `tests/damaged.rs` (they use
`risex_state::fixture`) to `crates/risex/risex-state/tests/`; every caller.

**Interfaces (Produces):** `write<S: Serialize>(path, reducer: &str, chain_id, block, hash, ts, state: &S)`,
`encode<S: Serialize>(..)`, `read<S: DeserializeOwned>(path, reducer: &str) -> Result<(Header, S), StoreError>`,
`decode<S>(bytes, reducer: &str)`, `read_compatible<S>(path, reducer: &str)` (compares after the first `+`, as
today), `write_atomic`, `FileLock`, `Header`, `SCHEMA_VERSION`. `StoreError::Reducer` names both strings.

- [ ] **Step 1:** The moved pin tests still pass unchanged against `risex_state::reducer_version()`
  (`0.1.0+contracts-v0.1.30+state-4`): run them first, they fail to compile (no generic `read`).
- [ ] **Step 2:** Make the functions generic; callers pass `risex_state::reducer_version()`. Remove the
  `risex-store risex-state` line from `layers-allow.txt`.
- [ ] **Step 3:** Proofs 1a, 1b; `fixtures/replay/end.snap.zst` and `anchors/26946852.snap` read unchanged.
  Gate `state_clone` flat. Commit.

### Task 5: `risex-dapp`, RISEx behind the seam

**Files:** `crates/risex/risex-reducer` → `crates/risex/risex-dapp`; `src/reducer.rs` becomes `src/risex.rs`
(`pub struct Risex` = today's `Reducer`, with its rows); `src/exact.rs` moves unchanged; `impl Dapp for Risex`;
every user of `risex_reducer` (`bin/risex-indexer`, `bin/risex-audit`).

**Interfaces:**
- Consumes: `rise_plugin::{Dapp, Applied}` (task 3).
- Produces: `risex_dapp::{Risex, Exact, Words, shred_words, ErrorRow, UndecodableRow, InexactRow, write_jsonl}`.
  `Risex::apply` (the `Dapp` method) = today's `Reducer::apply` then `Exact::at_shred_end` when `words` is
  `Some` and an `Exact` is loaded (`Risex::with_exact(exact)`); `Applied::errors` = the increase of the error counter (today's `failed`; rows are capped, the counter is not).
  `stand_in` = `Risex::new(State::new(self.state.contracts()))`; `copy_for` = today's `copy_for_pending`.
  `rise_order::Apply` stays implemented for `Risex` (the `Follower` reference model uses it).

- [ ] **Step 1: Failing test** `crates/risex/risex-dapp/tests/dapp.rs::the_dapp_apply_equals_the_reducer_then_exact`:
  over the fixture's 100 blocks, `Dapp::apply` with the recorded words gives the state and rows the old two-call
  sequence gave (computed in the test from `apply` + `Exact::patch`).
- [ ] **Step 2:** Move and implement; the binary calls `Dapp` methods where it called `Reducer` and
  `Exact::at_shred_end`.
- [ ] **Step 3:** Proofs 1a, 1b, 2, 3a, 5. Gate `reduce_*` flat. Commit the rename and the trait separately.

### Task 6: `rise-history`, generic

**Files:** `crates/rise/risex-history` → `crates/rise/rise-history`; `apply.rs`'s RISEx report
(`apply_block_reporting`, `InexactAt`, `BlockReport`) moves to `crates/risex/risex-dapp/src/history.rs`;
RISEx-fixture tests (engine, checked, apply, common, inexact, labels, fixture, files, mainnet_log) move to
`crates/risex/risex-dapp/tests/history_*.rs`; callers in `risex-index`, `risex-api`, both binaries.

**Interfaces (Produces):** `History<D: Dapp>::open(dir, label: &str)`; `StateAt<S>`; `End<S>`;
`write_snapshot<S: Serialize>(dir, reducer: &str, chain_id, point, &S)`; `apply_block_with<D: Dapp>(d: &mut D, block, f)`
calling `D::begin_block` and `D::apply(.., None)`; `add_anchor` reads the header and decodes `D::State` (keeps
the "bytes after the state" check). `record_stop`, coverage, stops: unchanged.

- [ ] **Step 1:** Run the moved tests: they fail to compile against the generic API.
- [ ] **Step 2:** Make it generic; drop `risex-history *` lines from `layers-allow.txt`.
- [ ] **Step 3:** Proofs 1a, 6a, 6b, 6e. Commit.

### Task 7: `rise-engine`, out of the binary

**Files:** create `crates/rise/rise-engine`; move from `bin/risex-indexer/src`: `drive.rs`, `drive/*`,
`ahead.rs`, `follow.rs`, `run.rs`, `options.rs`, `pending.rs`, `sealed.rs`, `sealed/snapshots.rs`, `start.rs`,
`recovery.rs`, `service.rs`, `serve.rs`, `metrics.rs`, `status.rs`; from `crates/risex/risex-monitor/src`:
`latency.rs` (`Histogram`), `trust.rs` (`Trust`). The binary keeps `main.rs`, `serve_cmd.rs`, `import.rs`,
`books.rs`, `grid.rs`, `storage.rs`, `sealed/causes.rs` (as glue), `scan.rs`, `backfill.rs`, `api.rs`,
`companions.rs`, and a new `glue.rs`.

**Interfaces:**
- Produces, in `rise-engine`: everything moved, generic over `D: Dapp` and `G: Glue<D>`, where `Glue` holds
  exactly the RISEx calls of the moved files:

```rust
pub trait Glue<D: Dapp>: Send + Sync + 'static {
    fn causes(&self, d: &D, block: &Block, since: Since) -> impl Future<Output = Vec<Cause>> + Send; // errors, undecodable tracked logs, unconfirmed grids
    fn settle(&self, d: &mut D, block: &Block) -> impl Future<Output = SettleReport> + Send;         // marks from the node at the block
    fn import(&self, tip: &BlockRef) -> impl Future<Output = eyre::Result<D::State>> + Send;
    fn figures(&self, s: &D::State) -> Figures;          // status: marks counted, accounts below zero, unknown
    fn rows(&self, d: &D, out: &Path) -> io::Result<()>; // errors.jsonl, inexact.jsonl
    fn report(&self, d: &D) -> serde_json::Value;         // the dapp's fields of RunReport
    fn log_meta(&self, block: u64) -> rise_log::Meta;
    fn contracts_label(&self) -> &str;
}
pub trait Observer<D: Dapp>: Send { /* the Monitor call surface the pending side uses today:
    before_tx, note_tx, flush, time_moved, sealed_through, condemned, stopped, rolled_back, rollback_lost,
    may_publish, dead, live, feed_run, finish */ }
```
  `Observer` exists only until task 8 replaces it with the host; it is deleted there. `Cause` is today's
  `sealed.rs` type; `Since { errors: u64, undecodable: u64 }` are the counts before the block; `SettleReport`
  holds today's `exact_*` counts; `Figures` holds today's `Ticked` dapp fields; `BlockRef` is (number, hash).
- Metric names (`shred_indexer_*`), the exit-code table, flags and serve variables do not change.
- The run is one `enum Phase { Starting, CatchingUp, Live, Draining, Ended(Exit) }` with one transition function;
  the exit codes 0/1/2/3 come from one table on `Exit`; `--on-error` is matched in one place.

- [ ] **Step 1:** The moved tests (`bin/risex-indexer/tests/{follow,run,split,split_thread,start,trust_model,…}.rs`)
  are run from their new home against `Risex` + `RisexGlue`: they fail to compile.
- [ ] **Step 2:** Move file by file, one commit each (`Move: yes` where the file moves unchanged, then the
  commit that makes it generic). The binary's `glue.rs` implements `Glue<Risex>` with `books.rs`, `grid.rs`,
  `storage.rs`, `causes.rs`, `import.rs`, `status.rs`'s `marks`/`check_accounts`.
- [ ] **Step 3:** Proofs 3a, 5 (with and without `RISEX_PENDING_THREAD=1`, with `RISEX_ALTER_EVERY=50`), 3b at
  1 and 2 shards. `scripts/check-layers.sh` passes with no `rise-engine` line in the allow file. Gate flat.

### Task 8: The host; `risex-risk`

**Files:** create `crates/rise/rise-engine/src/host/{mod.rs,runner.rs,outbox.rs,batch.rs}` (from
`risex-monitor`'s `monitor.rs`, `runner.rs`, generic over `P: Plugin<D>`, with a per-plugin frame sink the host
calls on the pending thread), `crates/plugins/risex-risk` (`Risk` over `risex-views`'s `Publisher`, `RiskWorker`
over its `Shard`; from `risex-monitor`: `consumer.rs` → the risk worker's `Output` and its JSON line, `feed.rs` →
the sink that writes the ring); delete `crates/risex/risex-monitor` and `Observer`. `publish.rs`, `shard.rs`,
`wake.rs` and `risk.rs` stay in `risex-views` until task 9, because `risex-feed` still names their types.

**Interfaces:**
- Produces: `Host<D>::start(plugins: Vec<Box<dyn Hosted<D>>>, opts: &HostOptions, d: &mut D)` and the same
  call surface as `Observer`; `Hosted<D>` is the object-safe wrapper the host builds around any `P: Plugin<D>`.
  `risex_risk::{Risk, RiskWorker, RiskRecord, MarketRow, Verdict, Change}`; `Risk: Plugin<Risex>` with
  `CRITICAL = true`; `--monitor`, `--shards`, `--monitor-batch`, `--monitor-queue`, `--monitor-out`,
  `--monitor-no-wake` configure it.
- The host owns: batching (32; burst end; before a seal, a rollback and a time move; no flush before a
  rollback), `Trust` and the `Suspect`/`Settled` frames, `Reset` + `full` on overflow (recovery republishes the
  one worker's keys: `full` filtered by `route`), the seal order (flush, `begin_block`, condemned, time move,
  sealed through), per-plugin extract histograms. A worker's state is one `enum { Live, Behind, Resetting, Dead }`
  with one transition function, held to today's `monitor_shards` tests.

- [ ] **Step 1:** The monitor tests move to the host and the plugin: `risex-views/tests/monitor*.rs` to
  `crates/plugins/risex-risk/tests/`; `bin/risex-indexer/tests/monitor*.rs` keep their names. Fail to compile.
- [ ] **Step 2:** Write the host and the plugin. Remove the duplicates the inventory found: one `shard_of`
  (drop `% runners.len()`), one `Message::Full` builder, one `Reset` arm, one pending-notes counter (the host's).
- [ ] **Step 3:** Proofs 3a, 3b (1, 2, 4 shards, `RISEX_MONITOR_ROLLBACKS=50`, with and without wake), 3c,
  `monitor_property` (20,000). Gate `monitor_replay`, `flush_widest`, `reduce_reporting` flat; case names kept.

### Task 9: `rise-feed`, generic frames

**Files:** `crates/rise/risex-feed` → `crates/rise/rise-feed`; `frame.rs` keeps the header and control frames,
the record and market codec moves to `crates/plugins/risex-risk/src/codec.rs` (`impl Codec for RiskItem`);
`mirror.rs` becomes `Mirror<W: Worker>`; `full.rs` takes the frames from a fresh plugin's `full` on the sealed
clone; `bin/risex-watch` uses `Mirror<RiskWorker>`; `risex-gate` cases 11 and 12 follow (names kept). Once
`rise-feed` names none of them, `risex-views`'s `publish.rs` → `risex-risk`'s `plugin.rs`, `shard.rs` → `worker.rs`,
`wake.rs` and `risk.rs` move as pure moves with their tests (`wake.rs`, `shard_read.rs`, `risk.rs`), and
`risex-views` makes `LegInput`, `gather`, `stored` public for `risex-risk`; the risk sink becomes `rise-feed`'s
writer driven by the plugin's `Codec`.

**Interfaces:** frame header byte 5 is the plugin id (risk = 0, so its bytes and ring `VERSION` 2 are
unchanged); `decode` refuses an id the reader was not opened for with `ReadError::Unsupported`. One ring per
plugin (`--feed F` is risk's; `F.<plugin>` for others, later). `MAX_FRAME` stays 59,008; each codec's
`MAX_BYTES` is const-asserted below it. `Time` frames are written only to rings of plugins with `WANTS_TIME`.
The reader is one `enum { Attached, Following, Lapped, Rejoining }` with one transition function, held to the
existing `ring_model` and `index_model` tests.

- [ ] **Step 1:** Failing test `a_frame_of_an_unknown_plugin_is_refused` (Review Focus 3). The golden byte tests
  move to `risex-risk/tests/frame.rs` with their bytes unchanged.
- [ ] **Step 2:** Implement; drop `risex-feed *` lines from `layers-allow.txt` (the file is now empty).
- [ ] **Step 3:** Proofs 4a, 4b (`feed_log`, `feed_join_log`, `feed_two_process`). Gate `feed_write`,
  `feed_read` flat.

### Task 10: Registration, `Time`, effects

**Files:** `crates/rise/rise-engine/src/{effects.rs,executor.rs,alerts.rs}`; `bin/risex-indexer/src/main.rs`
(`--plugin`), `serve_cmd.rs` (`PLUGINS__ENABLED`, documented); `metrics.rs` (`shred_indexer_alert{name,subject}`).

**Interfaces:** `--plugin <name>[:<key>=<value>,...]`, repeatable; the binary's table maps names to
constructors. The dry-run executor writes `intents.jsonl` (`{at, key, to, data, deadline_block, priority}`)
and drops an intent whose key is in flight until `deadline_block`. The alert sink writes `alerts.jsonl` on a
transition only and sets the gauge. A dead worker of a `CRITICAL` plugin ends the run (today's message for a
dead shard); any other is counted in `RunReport` and makes `ok()` false. An intent is one
`enum { New, InFlight { until }, Expired }` with one transition function.

- [ ] **Step 1: Failing tests:** `an_intent_in_flight_is_dropped_until_its_deadline`,
  `an_alert_is_written_on_a_transition_only`, `a_dead_worker_of_a_plugin_that_is_not_critical_does_not_end_the_run`,
  `a_rollback_leaves_every_plugin_as_a_fresh_start` (Review Focus 1, with the toy plugin of task 3),
  `a_restart_raises_each_active_alert_once` (Review Focus 2),
  `every_setting_maps_onto_the_flag_run_would_get` extended with `PLUGINS__ENABLED`.
- [ ] **Step 2:** Implement. Nothing changes for a run without `--plugin` (gate flat).

### Task 11: Replay mode

**Files:** `crates/rise/rise-engine/src/replay.rs`; `bin/risex-indexer/src/main.rs` (`replay` command).

**Interfaces:** `shred-indexer replay --log D --from A --to B --plugin ... --out DIR`: `History::<Risex>` state at
`A − 1`, each logged block through the host (`Time` from block timestamps, no rollbacks), `finish(DIR)` on
every worker at `B`. A range not wholly covered is an error naming the covered ranges.

- [ ] **Step 1: Failing tests:** `replaying_risk_over_the_fixture_ends_with_the_full_pass_units` (100 blocks;
  the units at the end equal `reference_units`), `a_range_before_the_first_anchor_is_refused` (Review Focus 5).
- [ ] **Step 2:** Implement.

### Task 12: `risex-funding`

**Files:** create `crates/plugins/risex-funding`.

**Interfaces:** `note`: `SettleFundingRate` logs of the funding contract mark the market; `time` notes the
block time; `extract`: per noted market `(market, Funding::last_updated_at)`; `WANTS_TIME = true`; the worker emits
`Intent { key: keccak(market, interval_end), to: funding, data: settleFundingRate(market), deadline_block:
block + 600 }` at the first `Time` where `ts ≥ last_updated_at + 3600` (read the interval from the contract
source if it is not a constant). Dry-run.

- [ ] **Step 1: Failing test** (replay, ignored, `RISEX_LOG_DIR`): over 27,052,810–27,065,178 every
  `SettleFundingRate` has an earlier intent for its market and interval, and no intent names an interval already
  settled. A unit test on hand-built frames for the boundary (`ts == last + 3600`).
- [ ] **Step 2:** Implement; register as `funding`.

### Task 13: `risex-stale` and `risex-drift`

**Files:** create `crates/plugins/risex-stale`, `crates/plugins/risex-drift`.

**Interfaces:** `stale:max_age_s=<n>` (default 60): alert `stork_stale` per feed index while block time −
`stork_timestamp_ns / 1e9` > n, evaluated at each `Time`. `drift:raise_bps=<n>,clear_bps=<m>,blocks=<k>`
(defaults 100, 50, 5): alert `book_drift` per market while the impact mid `(bid + ask) / 2` from
`State::prices` differs from `index` by more than `n` bps for `k` blocks; cleared below `m`.

- [ ] **Step 1: Failing tests** (replay, ignored): every raise and clear equals a brute-force pass that reads
  the state at every block of the range; unit tests for the hysteresis edges (`== raise`, `== clear`).
- [ ] **Step 2:** Implement; register as `stale` and `drift`.

### Task 13b: `risex-delist`

**Files:** create `crates/plugins/risex-delist`.

**Interfaces:** `note`: the perps manager's `SetMarketLock` and `DelistedPositionSettled` logs mark the market;
`extract`: per noted market that the mirror holds delisted (`MarketOracle::delisted`), the user ids with a
non-zero position in it, sorted; the worker emits, per batch of at most `n` of them (`delist:batch=<n>`, default
50), `Intent { key: keccak(market, users), to: perps_manager, data: settleDelisted(uint16 marketId, uint32[]
userIds), deadline_block: block + 600 }`, and nothing for a market with no open position. Dry-run.

- [ ] **Step 1: Failing tests:** replay (ignored, `recordings/delist-27529170`; the ledger says where it lives):
  over 27,529,171–27,529,352 the users of market 21's intents equal the 35 users of the `DelistedPositionSettled`
  logs at 27,529,353, and from 27,529,353 it emits none. Unit tests on a hand-built state for the batch edge
  (`n` users, `n + 1` users) and a relisted market (`SetMarketLock(m, true)`: no intent).
- [ ] **Step 2:** Implement; register as `delist`.

### Task 14: The limit keeper in the RISEx mirror; `risex-limits`

**Files:** `config/mainnet.toml` (`collateral_limit_keeper = "0x736fa7302976b42ebc67d301779c31e828070fad"`),
`crates/risex/risex-config/src/emitters.rs`, `crates/risex/risex-state/src/{state.rs,reduce.rs}` (the keeper's
policy from `PolicyUpdated`; the collateral manager's global and per-token bucket configs from `ConfigUpdated`;
the collateral manager's balance of each supported token, from that token's `Transfer` logs to and from the
manager, the tokens tracked as emitters), `crates/risex/risex-layout` and `crates/risex/risex-import` (the same
fields from storage); `STATE_REVISION` 5 → 6; create `crates/plugins/risex-limits`.

**Interfaces:** `risex-limits:move_bps=<n>` (default 500): an intent `CollateralLimitKeeper.sync()` when the TVL
(sum of the token balances at par, WAD) differs from the TVL the global bucket's capacity was derived from
(`capacity * 10_000 / global_cap_bps`) by more than `n` bps.

- [ ] **Step 1: Failing tests:** the new fields equal storage at a block (`risex-audit verify`, the existing
  storage comparison extended to them); replay over the range: the plugin's TVL equals the `tvl` of every
  `LimitsSynced`; `a_revision_5_snapshot_is_refused_and_serve_reimports` (Review Focus 4).
- [ ] **Step 2:** Implement. Anchors of revision 5 in `data/mainnet` are refused: re-import an anchor with
  `risex-audit bootstrap` into a copy, never into `data/`. `fixtures/replay` gets a revision-6 anchor and end
  state, regenerated by `risex-audit bootstrap` and `shadow` and checked with proof 2.

### Task 14m: Merge main at 81f3780 (main's state at a transaction, and the replay without lag)

**Files:** main's edits at this branch's paths (`crates/risex/{risex-index,risex-api,risex-views,risex-dapp}`,
`crates/rise/rise-log`, `bin/risex-indexer`, `bin/risex-audit`). `MarketRow` and `market_row` move from `risex-risk`
to `risex-views` first (main's `view_of` needs them; `risex-risk` already depends on `risex-views`).

**Interfaces:** one `--no-ff` merge commit. The index's recorder takes the accounts and markets that may have
changed from `risex-state`'s touched sets, never from the risk plugin: no crate under `crates/risex` depends on
a plugin. `BUILDER_VERSION` stays 3 unless a stored type's encoding differs from main's.

- [ ] **Step 1:** Move `MarketRow` (`Move: yes`); merge; main's tests pass unchanged but for paths and names.
- [ ] **Step 2:** Proofs: the suite, 2, 3a, 6a/6b, the gate flat, and main's own `risex-audit index history
  --samples 10000 --seed 1` on a clone of the revision-6 copy: 0 different.

### Task 15: `risex-airdrop`

**Files:** create `crates/plugins/risex-airdrop/{src/lib.rs,src/merkle.rs,tests/merkle.rs,tests/vector.json}`.

**Interfaces:** replay only. `airdrop:token=<address>`: per user the time-weighted average of the user's balance
of that token in RISEx over `[A, B]` (Σ balance × blocks held / (B − A + 1), integer division, rounding down);
`finish` writes `root.json` (`{root, total, count}`) and `proofs.jsonl` (`{address, amount, proof}`), users with a
zero amount left out. `merkle.rs`: OpenZeppelin `StandardMerkleTree` for `(address, uint256)`: leaf
`keccak256(keccak256(abi.encode(address, amount)))`, pairs hashed sorted, leaves sorted as the library sorts them.

- [ ] **Step 1: Failing tests:** `the_tree_equals_openzeppelin_for_the_committed_input` (`tests/vector.json` made
  once with `@openzeppelin/merkle-tree` for 7 leaves: root and every proof); a replay over the fixture whose
  amounts equal a brute-force pass reading every user's balance at every block.
- [ ] **Step 2:** Implement (alloy's `keccak256`; no new dependency).

### Task 16: `--partition K/N`

**Files:** `crates/rise/rise-engine/src/host/mod.rs`, `main.rs`, `serve_cmd.rs` (`PARTITION`).

**Interfaces:** a process owns route keys with `key % N == K`; `note` results for keys it does not own are
dropped before `extract`; `Route::All` records go to every worker. Within a partition a key goes to worker `(key / N) % S`.

- [ ] **Step 1: Failing test** `two_partitions_together_equal_one` (Review Focus 5) over the fixture.
- [ ] **Step 2:** Implement.

### Task 17: Docs, and phase 1's proof

- [ ] **Step 1:** `docs/architecture.md` ≤ 150 lines for the new structure; every `DESIGN.md` ≤ 60 lines;
  delete `crates/risex/risex-monitor` docs; audit documents no current claim cites are deleted.
- [ ] **Step 2:** All proofs below; the gate against task 0's baseline; the live protocol of
  `docs/benchmarking.md` (base = task 0's head, candidate = this head, 1,200 s, three rounds). Write
  `docs/audit/2026-11-platform.md` (≤ 60 lines): the table of results.

### Proofs

| # | Command | Data |
|---|---|---|
| 1a | `cargo nextest run -p risex-dapp --test history_fixture` (from task 6; before: `-p risex-history --test fixture`) | committed |
| 1b | `cargo nextest run -p risex-gate --test cases` | committed |
| 2 | release `risex-audit shadow --log fixtures/replay --snapshot fixtures/replay/anchors/26946852.snap --from 26946853 --to 26946952 --out-snapshot X.snap --out out/` on base and head, then `risex-audit diff-snapshots base.snap head.snap` → 0; also `--dir recordings/replay-26946853/blocks --snapshot fixtures/replay/anchors/26946852.snap --from 26946853 --to 26947852` (the recording's `start.snap` is the older reducer's) | committed; `recordings/` |
| 3a | `cargo nextest run -p risex-indexer --test monitor --test monitor_shards --test monitor_batch --test monitor_split` | none |
| 3b | `RISEX_MONITOR_LOG=<copy of scratchpad/mainnet-copy-r6> RISEX_MONITOR_FROM=27052810 RISEX_MONITOR_TO=27065178 RISEX_MONITOR_SHARDS=1\|2\|4 RISEX_MONITOR_ROLLBACKS=50 [RISEX_MONITOR_WAKE] cargo test --release -p risex-indexer --test monitor_log -- --ignored --nocapture the_monitor_equals_the_full_pass_over_the_log` | `scratchpad/mainnet-copy-r6` copy (`cp -c`) |
| 3c | `cargo test --release -p risex-risk --test monitor_replay --test monitor_batch --test monitor_property --test wake -- --ignored` | committed |
| 4a | `cargo nextest run -p rise-feed -p risex-risk -p risex-watch` and `-p risex-indexer --test feed --test feed_full` | committed |
| 4b | as 3b with `--test feed_log`, `--test feed_join_log`, and `--test feed_two_process` (`RISEX_MONITOR_BLOCKS=<how many>` in place of `_TO`, and `FEED_WATCH=$PWD/target/release/feed-watch`, absolute: the test runs from another directory) | `scratchpad/mainnet-copy-r6` copy, ~25 GB free disk |
| 5 | `RISEX_LOG_DIR=<copy> RISEX_BLOCKS=12368 RISEX_OUT=ref.snap` the base's `seal_cost` test binary, then the head's with `RISEX_EXPECT=ref.snap`, plain, `RISEX_PENDING_THREAD=1`, `RISEX_ALTER_EVERY=50` | `scratchpad/mainnet-copy-r6` copy |
| 6a | `RISEX_HISTORY_DIR=$PWD/fixtures/replay RISEX_HISTORY_BLOCKS=26946901,26946951 cargo test --release -p risex-dapp --test history_mainnet_log -- --ignored` | committed |
| 6b | `risex-audit history state-at --log fixtures/replay --block 26946952 --out-snapshot at.snap`, `shadow` as 2, `diff-snapshots` → 0 | committed |
| 6e | `cargo nextest run -p rise-history -p risex-index -p risex-api` and `-p risex-audit --test history --test log --test index` | none |

`seal_cost` passes vacuously without `RISEX_LOG_DIR`: proof 5 counts only when it prints a block count.

The data for 3b, 4b and 5 is a copy of the revision-6 copy (`scratchpad/mainnet-copy-r6`), not of `data/mainnet`: its anchors are
revision 5, which the current reducer refuses.

---

## Phase 2: one session per crate group

Started after phase 1's last task, each in its own worktree cut from `tudo/converge-39`, on a review agent for review and
a fix agent for fixes.

| Session | Crates (owns) |
|---|---|
| `c-ingest` | `rise-source`, `rise-order` |
| `c-storage` | `rise-log`, `rise-store`, `rise-history` |
| `c-reducer` | `risex-state`, `risex-abi`, `risex-dapp` |
| `c-risk` | `risex-views`, `risex-risk`, `rise-feed`, `bin/risex-watch` |
| `c-engine` | `rise-engine`, `rise-plugin`, `bin/risex-indexer`, the six plugins (funding, limits, stale, drift, delist, airdrop); its first item is a gate case that drives the `Host`, since the shred path through the host is not measured today |
| `c-bootstrap` | `risex-import`, `risex-layout`, `risex-config` |
| `c-read` | `risex-index`, `risex-api` |
| `c-verify` | `bin/risex-audit`, `risex-gate`, `risex-testkit`, `scripts/` |

`c-reducer` also splits `risex-state` into shared parts (book, oracle, accounts, collateral) and a perps part,
so that spot is one more part; a move first (`Move: yes`), then the seams, each with proofs 1a, 1b, 2, 3b.

Each session runs this loop until a round finds nothing above a nit:

1. **Review** (a review agent, a fresh subagent that is given the code, not earlier findings): correctness and invariants;
   speed (measure with the gate and `samply` before claiming; allocations, hashing, bounds checks in hot loops,
   `#[inline]` on small hot functions across crates); duplicated logic; dead code (`cargo machete`, unused `pub`);
   API surface (every `pub` item has an outside user); comments and `DESIGN.md` against the code. Findings ranked
   most severe first, each with file:line and a failure scenario.
2. **Fix** (fix agent subagents): one concern per commit, each with its proof and gate run. A rewrite is allowed
   when it is smaller or faster and proves identity.
3. **Re-review** (a review agent, fresh): the diff of the round and the crates as they now are.

A change needed outside the session's crates is not made: the session writes it to
`docs/superpowers/plans/39-requests/<session>.md` and the coordinator applies it serially. The coordinator
merges a session's branch into `tudo/converge-39` after the session reports a clean round, reruns all proofs and
the gate on the merge, and starts nothing that touches the same files meanwhile.

## Phase 3: cross-cutting rounds

Serial, by the coordinator: a fresh review of the whole repository by a review agent (layering, duplication across crates,
names, docs), a `samply` profile of `shred-indexer run --monitor` replaying the recorded range, fixes by a fix agent
subagents, then the gate, all proofs and the live protocol of `docs/benchmarking.md` against the baseline.

**Stop rule:** two consecutive rounds find nothing above a nit; the gate is flat or better; source lines did not
rise in the last round; every proof gives 0 differences; the live protocol is no worse than the baseline.

At the stop: delete `docs/superpowers/plans/` (git keeps it) and `39-requests/`; write the final table to
`docs/audit/2026-11-platform.md`; tell the owner the branch, the commit count and every unsigned commit.
