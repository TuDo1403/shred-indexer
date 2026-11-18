# Free Speed (convergence phase 2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the monitor path and the reducer cheaper without changing one output, each change shown on the gate.

**Architecture:** No structure changes. Buffers that are allocated and dropped per transaction, per flush or per recheck become fields of the long-lived struct that already owns the work (`Shard`, `Wake`, `Publisher`, `State`). Two lookups done twice are done once. One hasher is swapped for the one `risex-state` already uses.

**Tech Stack:** Rust 1.96, `foldhash` 0.2 (already in the tree through `risex-state` and `risex-abi`), `crates/risex-gate` (`alloc-count`, the instruction bench in CI).

**Spec:** `docs/superpowers/specs/2026-11-17-convergence-design.md` (section 3 rules, phase 2).

## Global Constraints

- Behaviour-preserving: no test is changed, weakened or deleted. `cargo nextest run --workspace` stays at 1,002 passed.
- One commit per task. Each commit states its measured gain in the body: `alloc-count` before and after for the cases it touches (`cargo run --locked -q --release -p risex-gate --bin alloc-count`).
- A gain that does not show is reverted (a new commit that reverts, no history rewriting) and recorded in the write-up. "Shows" means: allocations of the named case fall, or, where the task is about instructions, CI's gate table shows the case lower.
- No case may rise beyond the gate (`scripts/gate-thresholds.json`: about +2 % instructions; any allocation rise on stable cases; `monitor_replay` +0.02 %).
- Source lines are a ratchet: a rise needs `Lines-Added: <n> <reason>` in that commit. Expect small rises for scratch fields.
- No new dependency except `foldhash = "0.2"` in `crates/risex-views/Cargo.toml` (Task 6; already compiled in the tree).
- Nothing new on the shred path. No `unsafe`.
- Commits unsigned, Conventional Commits, first line at most 100 characters, no attribution lines. Never commit `.serena/`.
- CI runs `typos`: no invented plurals or hyphenated coinages in names or prose.
- No push, merge or pull request without the owner. `data/mainnet` is never written.
- Out of scope, decided: spinning before park on the shard hand-over (needs the owner and a live round); dense vectors indexed by user id (the state-update benchmark uses ids from 2^26); the `input` hex decode and per-log `topics`/`data` allocations in `wire.rs` (they need a lifetime on `Shred`, which is phase 4).

## Review Focus

1. A reused buffer that is not cleared on an early return or error path: stale users or markets from the previous commit leak into the next. Each task's test covers a second call after a first that left the buffer non-empty.
2. A reused buffer that grows once and never shrinks after a burst (a mass liquidation): accepted, but the write-up states the largest capacity seen on the mainnet replay.
3. Order of iteration: replacing a `BTreeSet` by a `Vec` or changing a hasher must not change the order of emitted updates. The monitor equality proof at 1, 2 and 4 shards is the judge.
4. A borrowed slice from the pending view held across a call that forgets the view: must not compile; if it needs a clone to compile, the task is reverted.
5. The gate's own copy of the frame parser (`crates/risex-gate/src/lib.rs:164-174`) drifting from `wire.rs`: Task 8 changes both in one commit.

---

### Task 0: Baseline and attribution

**Files:** none committed.

- [ ] Run `alloc-count` three times on `origin/main`; keep the output in the workspace as `baseline.jsonl`. Expected near: `monitor_replay` 199,684 allocations / 331 MB, `reduce_reporting` 6,891, `parse_frames` 2,377.
- [ ] Attribute `monitor_replay`: in a scratch copy of `MonitorReplay::run` (not committed), read `risex_gate::counts()` around `apply`, `note_tx` and `flush` and sum per stage. Record allocations and bytes per stage in the ledger. This decides the order of Tasks 1 to 5 (largest first) and whether Task 5 runs at all.

### Task 1: `Shard` reuses its per-commit and per-record buffers

**Files:** Modify `crates/risex-views/src/shard.rs`. Test: same file's test module.

Sites: `dirty_users` and `dirty_markets` taken at `:208-209` and consumed; `woken` created at `:211`; `kept` at `:178` then inserted at `:190`; the `unhealthy` collect at `:307-312`.

- [ ] Test `a_second_commit_sees_none_of_the_first_commits_dirty_set`: two commits touching disjoint users; the changes of the second name only the second's users. Run; it passes today (it pins behaviour before the change).
- [ ] Take, iterate by `drain(..)`, put the emptied `Vec` back for `dirty_users`, `dirty_markets`; make `woken` a field cleared at entry; rewrite the existing `units` entry in place (`entry(user)`, `clear`, `resize(len, None)`); refill the old `tracked` `Vec` from `scratch` instead of collecting a new one.
- [ ] `cargo nextest run -p risex-views`; `alloc-count`: `monitor_replay` and `flush_widest` allocations lower. Commit `perf(views): a shard reuses its dirty sets and unit lists`.

### Task 2: `Wake` reuses its scratch

**Files:** Modify `crates/risex-views/src/wake.rs`. Test: same file.

Sites: `alerted.remove(..).unwrap_or_default()` at `:82` then re-created at `:136`; `legs: Vec<&Leg>` at `:88-95`; `sensitivities` at `:153` and the collect at `:179-191`.

- [ ] Test `registering_twice_leaves_one_alert_per_market`: register a user, move a market past its threshold, register again; `alerts` holds the user once per market and `alerted[user]` has no duplicates.
- [ ] Keep the `alerted` `Vec` in the map and clear it; replace `legs` by a `Vec<usize>` of leg indexes held on `Wake`; make `sensitivities` and the thresholds output fields of `Wake` (`thresholds` writes into `&mut Vec<(u16, U256)>`).
- [ ] Tests; `alloc-count`: `monitor_replay` lower. Commit `perf(views): the wake filter reuses its scratch lists`.

### Task 3: `record` without a list of markets or a copy of the chunks

**Files:** Modify `crates/risex-views/src/risk.rs`, `crates/risex-views/src/account.rs`, `crates/risex-views/src/publish.rs`, `crates/risex-state/src/book/query.rs`. Callers of `record` and `projected_chunks`: find all with Serena `find_referencing_symbols` first (`sweep.rs`, `bin/risex-audit`, benches).

- [ ] `Book::projected_chunks(&self, user: u32) -> Result<&[ProjectedChunk], _>`: return the slice borrowed from the cached view instead of `.cloned().unwrap_or_default()` (`query.rs:177`); an unknown maker is `&[]`.
- [ ] `record(state, user, markets: &mut Vec<u16>) -> RiskRecord`: the caller passes the scratch list (`risk.rs:172-179`); `Publisher` holds it. Other callers pass a local `Vec`.
- [ ] `holders_of` (`publish.rs:364-372`) extends the caller's list instead of returning a new `Vec`; `time_moved` (`:241`) uses `self.users`.
- [ ] Tests (workspace: callers changed); `alloc-count`: `monitor_replay`, `flush_widest`, `sweep` not higher, `monitor_replay` lower. Commit `perf(views): a record borrows the pending chunks and a shared market list`.

### Task 4: The publisher's since-seal sets

**Files:** Modify `crates/risex-views/src/publish.rs`. Test: same file.

`users_since_seal: BTreeSet<(u64, u32)>` and `markets_since_seal: BTreeSet<(u64, u16)>` (`:70-71`) allocate a node per insert (`:340`, `:354`) and free it at `sealed()` (`:251-252`).

- [ ] Read every reader of the two sets first. If any reader relies on sorted order or on set semantics beyond "blocks above the seal", keep the type and record why; stop the task.
- [ ] Otherwise: `Vec<(u64, u32)>` / `Vec<(u64, u16)>`, pushed only when the last element differs, `retain` at `sealed()`, and the reader sorts and dedups into the existing `users` scratch.
- [ ] Test `a_rollback_republishes_each_user_touched_since_the_seal_once`: touch one user in three transactions of one block, roll back; the republished set names the user once. Passes before and after.
- [ ] `alloc-count`: `monitor_replay` lower. Commit `perf(views): the since-seal sets are lists trimmed at the seal`.

### Task 5: Reducer buffers on the fill path

**Files:** Modify `crates/risex-state/src/reduce.rs`, `crates/risex-state/src/taker.rs`, `crates/risex-state/src/state.rs`; `crates/risex-gate/src/lib.rs` and `bin/risex-indexer/src/reducer.rs` for the `_into` callers.

- [ ] `TakerFill`'s three `Vec`s (`reduce.rs:1022-1034`): when a fill is removed (`:1087`, `:599`, `:840`) its emptied `Vec`s go to a spare list on `State` (`spare_fills: Vec<TakerFill>`), and a new fill takes one from there.
- [ ] `taker.rs:143` `Vec::with_capacity(3)` becomes a `[T; 3]` with a length.
- [ ] `take_inexact_into(&mut Vec<_>)` and `opened_markets_into(&mut Vec<_>)` beside `take_touched_into` (`state.rs:225`), swapping buffers; the gate and the indexer's reducer use them. Remove the old method if it has no caller left.
- [ ] `state_clone` must not rise: the spare list is not cloned (`Clone` for `State` leaves it empty) — check how `State` derives `Clone` and write the two lines by hand only if needed.
- [ ] Tests; `alloc-count`: `reduce_all`, `reduce_reporting`, `monitor_replay` lower; `state_clone` equal. Commit `perf(state): taker fills and the per-transaction reports reuse their lists`.

### Task 6: `risex-views` hashes with foldhash

**Files:** Modify `crates/risex-views/Cargo.toml`, `crates/risex-views/src/lib.rs`, `shard.rs`, `wake.rs`, `sweep.rs`.

- [ ] In `lib.rs`: `pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::RandomState>;` and the same for `HashSet`, as `crates/risex-state/src/lib.rs:22-26`. The three files import the aliases; `::new()` becomes `::default()`.
- [ ] Any place that iterates one of these maps and emits in iteration order: list them in the ledger. The order was already random per process (SipHash with random keys), so nothing may depend on it; if a test does, that is a finding, not a reason to change the test.
- [ ] Tests. Allocations do not move; the gain is instructions, judged by CI's table for `monitor_replay`, `flush_widest`, `sweep`. Locally: `cargo bench -p risex-views` medians before and after in the commit body. Commit `perf(views): the shard and the wake filter hash with foldhash`, with a `Lines-Added` trailer if needed and one line justifying the dependency.

### Task 7: One seeded lookup per oracle log

**Files:** Modify `crates/risex-state/src/oracle.rs`, `crates/risex-state/src/reduce.rs`.

`reduce.rs:312` calls `is_seeded`, then `:313` `self.prices(..)` calls it again (`oracle.rs:206`).

- [ ] Split `Oracle::prices` into the check and `prices_of_seeded(&self, market, now) -> Option<Prices>` (the body after the check); the `OracleData` arm calls `is_seeded` once and then `prices_of_seeded` when seeded. `prices` stays for every other caller.
- [ ] Tests (the mirrored-price tests cover both branches). Gain is instructions on `reduce_oracle`, judged in CI. Commit `perf(state): an oracle log checks the seed once`.

### Task 8: A shred's hex quantity without a `String`

**Files:** Modify `crates/risex-source/src/shred/wire.rs`, `crates/risex-gate/src/lib.rs:164-174`.

`quantity` and `quantity_opt` (`wire.rs:20-28`) deserialize a `serde_json::Value`, which allocates a `String` for `"0x1"`: one per transaction.

- [ ] Test in `wire.rs`: `a_quantity_reads_a_number_a_hex_string_and_rejects_text` (`7`, `"0x7"`, `"0X7"` as today's code treats it, `"seven"` is an error, an escaped string still parses).
- [ ] Replace the `Value` by a `Visitor` with `visit_u64`, `visit_str` (and `visit_borrowed_str` by default): no allocation for a number or an unescaped string. Same error text on failure. The gate's copy gets the same visitor in the same commit.
- [ ] `alloc-count`: `parse_frames` and `orderer` lower by about one per transaction. Commit `perf(source): a hex quantity is read without a string`.

### Task 9: The pending view (only if Task 0 says so)

**Files:** `crates/risex-state/src/book/derived.rs`, `query.rs`.

Run only if Task 0 attributes more than 30 % of `monitor_replay`'s bytes to the rebuild at `query.rs:123-173` (cloned levels, the orders map, one list per maker, dropped by every `forget`).

- [ ] Measure how many rebuilds one pass makes and their bytes (scratch, not committed).
- [ ] If over the bar: `forget` keeps the buffers (`clear` the maps and lists, mark the view stale) instead of dropping them through `OnceLock::take`; the view is rebuilt into them. If this needs `&mut Book` where callers hold `&Book`, stop: that is a structure change for phase 4; record the measurement and leave the code.
- [ ] Tests; `alloc-count`: `monitor_replay` bytes lower. Commit `perf(state): the pending view is rebuilt into the buffers it had`.

### Task 10: Release overflow checks, decided by CI

**Files:** Modify `Cargo.toml`.

- [ ] Last commit, alone: `overflow-checks = true` under `[profile.release]`. Local: `alloc-count` unchanged within slack.
- [ ] It stays only if CI's gate passes with it after the owner pushes; if the gate fails on it, a revert commit follows and the write-up records the table. Commit `build: overflow checks in release`.

### Task 11: Proof and write-up

**Files:** Create `docs/audit/2026-11-free-speed.md`; update the numbers in `crates/risex-gate/DESIGN.md` if it quotes them.

- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, `scripts/check-loc.sh origin/main`, `scripts/check-move.sh --declared origin/main HEAD`, `scripts/check-commits.sh`.
- [ ] Monitor equality on the mainnet range of plan 29 (27,052,810 to 27,065,178, with rollbacks) at 1, 2 and 4 shards: 0 differences. `risex-audit shadow` head against `origin/main`: 0 different fields. Work on a copy of the data.
- [ ] `scripts/check-gate.sh` on `alloc-count` output of `origin/main` and head (instructions null locally): every case ok.
- [ ] Write-up: the table of ten cases before and after (allocations, bytes), per task what it gave, what was reverted and why, the largest buffer capacities seen, what is not verified (instruction counts until CI; live latency: one `scripts/live-compare.sh` round only if the one-minute load is under 3).
- [ ] Commit `docs(audit): the free speed changes and what each gave`.

## Expected gain

A goal, not a promise: `monitor_replay` allocations from about 200,000 to under 100,000 per pass (15 to under 8 per transaction), `parse_frames` and `orderer` down by about one allocation per transaction, `reduce_oracle` instructions down by a few percent. Bytes move mainly if Task 9 runs. Live latency is not expected to move measurably; nothing here is on the thread hand-over.
