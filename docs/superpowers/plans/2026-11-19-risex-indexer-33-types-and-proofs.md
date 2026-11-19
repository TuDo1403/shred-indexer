# Types and Proofs (convergence phase 5) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The invariants in the register (`docs/superpowers/specs/2026-11-17-convergence-design.md` section 4, lines 69-87) are checked by a machine over many cases instead of by a few examples, and the places where malformed bytes or a large number could panic or wrap silently return an error.

**Architecture:** Tests first, shipped code second. A `stateright` model drives the real `Orderer` and `Follower` through every interleaving at small bounds. The monitor's trust decision (suspect, settled, condemned), today spread over `Monitor` and `pending.rs`, becomes one pure value, `Trust`, that the same model can drive. Property tests cover the monitor against the full pass, the ported Solidity against a wide-integer reference, the book against an eager reference, and the parsers against arbitrary and damaged bytes. What they find is fixed with the failing case kept as a regression.

**Tech Stack:** Rust 1.96, `proptest` 1.12 (already in the tree), `stateright` (new, dev-only, MIT; approved by the owner 2026-11-19), `ruint` wide integers for references.

**Spec:** `docs/superpowers/specs/2026-11-17-convergence-design.md` sections 3, 4, 5.

## Global Constraints

- A new test that fails on `origin/main` is a finding: commit the fix with the test, one finding per commit, the failing input kept (a named test or a `proptest-regressions` file, committed). A test that passes on `origin/main` is committed alone as `test(...)`.
- No existing test is changed, weakened or removed. `cargo nextest run --workspace` keeps every test of `origin/main` and adds the new ones.
- Test time: the whole suite stays under 3 minutes on this machine (it is about 85 s now). A property test runs 256 cases by default; a model check runs at the small bound in the suite and at the larger bound behind `#[ignore]`, with the state count and time of both recorded in the write-up.
- Shipped-code changes are behaviour-preserving for every input the old code handled without panic or wrap. `alloc-count` stays within the gate; any commit touching `crates/*/src` or `bin/*/src` states the before and after. Nothing new is added on the shred path except a checked operation in place of an unchecked one.
- Source lines are a ratchet: a rise needs `Lines-Added: <n> <reason>` with the true number. Tests are not counted.
- `stateright` is added only to `[dev-dependencies]` of the crates whose tests use it. Before the first commit that adds it: `cargo metadata --format-version 1` licences of every package it brings, compared with the allow list in `deny.toml:15-27`; if one is not allowed, stop that task and report the package and licence. No other new dependency.
- CI runs `typos`, `cargo machete`, `cargo deny`, a doc build with warnings as errors: no invented words, no unused dependency, no dead intra-doc link.
- Commits: Conventional Commits, first line at most 100 characters (count it), unsigned, no attribution lines, new commits only, no history rewriting of any kind (no reset, no amend), never `.serena/`. No push, merge or pull request without the owner. Install nothing. `data/mainnet` is never written.
- Out of scope, decided: newtypes for ids (`BlockNumber`, user and market ids: no owner decision); `kani`, TLA+, `shuttle`, `cargo fuzz` (installs or a second model); a model of the sealed side's real code (it awaits the chain and writes files; the model uses a stated abstraction of it, Task 3); the u64 accumulators in the book (they panic under the release overflow checks already on).

## Review Focus

1. A model or property that passes because its generator never reaches the interesting case (no rollback ever generated, no shard ever reset, a fault that is always repaired before the seal). Each property test reports how many cases hit each branch (`prop_assume` rejects and a coverage counter asserted non-zero over the run).
2. A reference implementation that shares a bug with the code because it was written by reading the code. The Solidity references are written from `risex-contracts` at tag `v0.1.30` (read only, `/Users/tudo/repo/rise/risex-contracts`), the book reference from the contract's eager semantics, not from `book.rs`.
3. `Trust` extraction changing when `Suspect` or `Settled` is emitted. The existing `monitor_split.rs`, `monitor.rs` tests and the mainnet monitor replay are the judge; the consumer output of a recorded run is compared byte for byte before and after.
4. A checked operation that turns a wrap the contract also performs into an error. `U256` storage-slot arithmetic in `risex-layout` wraps on purpose (EVM semantics) and is not touched. For each changed site, the write-up states the bound that makes the error unreachable on valid chain data, or says it is reachable and what then happens.
5. A parser fix that rejects input the old code accepted and mainnet contains. Every parser change is followed by decoding the recorded fixtures and one mainnet log segment copy.

---

### Task 0: Baseline and the dependency

- [ ] `cargo nextest list --workspace`, suite time, `alloc-count` saved from `origin/main`.
- [ ] Add `stateright` to `crates/risex-order` `[dev-dependencies]` in a scratch state; run the licence check of Global Constraints; record the packages and licences in the ledger. Keep the manifest change for Task 1's commit.

### Task 1: A model of the orderer and the follower

Register rows 71, 72, 73; `crates/risex-order/DESIGN.md:109-131`.

**Files:** Create `crates/risex-order/tests/model.rs`; modify `crates/risex-order/Cargo.toml`.

The model's state holds the real `Orderer` and a `Follower<Trace>` (the `Trace: Apply` reference of `tests/follower.rs:14-34`; move it to the tests' `common` module if both files need it, without changing `follower.rs`'s assertions). Chain: `B` blocks of `S` shreds, one transaction each, fixed. Actions, each enabled by the state:

- deliver the next undelivered shred of any block within the window, drop it, deliver it twice, deliver it with a changed log, deliver it with a changed timestamp;
- a gap (`on_gap`);
- seal the next block (`on_sealed`), in order only.

Properties (`always`): `pending_tip >= next_sealed`; buffers span at most `MAX_AHEAD` blocks; pending begins with sealed; pending equals sealed when `!pending_ahead()`; `on_sealed` never returns an error for in-order seals. `eventually` / at terminal states: all blocks sealed implies pending equals sealed equals the chain. A second model with only faultless deliveries and arbitrary delay: rollbacks stay 0.

- [ ] Write the model with `B = 2, S = 2` in the suite and `B = 3, S = 2` behind `#[ignore]` (the spec's bound, expected 10^5 to 10^6 states). Record states and seconds for both.
- [ ] A counter test: at `B = 2, S = 2` the explored states include at least one of each `Cause` (`Broken`, `Timestamp`, `Incomplete`, `Logs`) and one completion without rollback.
- [ ] If a property fails: the counterexample path becomes a named example test in `tests/seals.rs` style, then the fix, one commit.
- [ ] Commit `test(order): every interleaving of shreds, faults and seals at small bounds`.

### Task 2: One trust value

Register rows 75, 76, 79, 87. Today: `Monitor.suspect: Option<At>` set in `note_tx` on a failed transaction and in `stopped`, cleared in `sealed_through` when `suspect.block <= cleared` and in `rolled_back`; `pending.rs` keeps `condemned_at` and calls `stopped` again after a rollback; `rollback_incomplete: bool` guards the final flush.

**Files:** Create `crates/risex-monitor/src/trust.rs`; modify `crates/risex-monitor/src/{lib,monitor}.rs`, `bin/risex-indexer/src/pending.rs`. Tests: `crates/risex-monitor/tests/trust.rs`.

```rust
/// What the consumer may believe of the pending state. Pure: no clock, thread or channel.
pub struct Trust { /* suspect: Option<At>, condemned: Option<At>, lost: bool */ }
pub enum Told { Nothing, Suspect(At), Settled }
impl Trust {
    pub fn failed(&mut self, at: At) -> Told;           // a noted transaction failed
    pub fn stopped(&mut self, at: At) -> Told;          // the run counted a cause
    pub fn condemned(&mut self, at: At) -> Told;        // the run goes on past a cause: never settled again
    pub fn sealed_through(&mut self, cleared: u64) -> Told;
    pub fn rolled_back(&mut self, completed: bool) -> Told; // false: the state is a stand-in
    pub fn may_publish(&self) -> bool;                  // false while the state is a stand-in
    pub fn suspect(&self) -> Option<At>;
}
```

- [ ] First, record the judge: run the binary's `monitor_split`, `monitor`, `split_thread` tests and save the consumer output files of `the_monitor_tells_a_threaded_run_s_consumer_what_a_joined_run_s` and of the mainnet monitor replay used in earlier phases (`RISEX_MONITOR_LOG`, if the data is present; if not, say so).
- [ ] Property test of `Trust` alone (proptest, sequences of the six calls with block numbers): never `Settled` while a failed transaction's block is above `cleared`; never `Settled` after `condemned`; `Suspect` is told at most once per doubt; `may_publish` is false from an incomplete rollback until a completed one; after `rolled_back(true)` with no condemnation the value equals a fresh one (row 79).
- [ ] `Monitor` holds a `Trust` in place of `suspect`; `pending.rs` calls `condemned` once and drops `condemned_at` and `rollback_incomplete`. The emitted `Update` sequence must be identical: all existing tests pass unchanged and the saved consumer outputs are byte-equal.
- [ ] `alloc-count` equal. Commit `refactor(monitor): the consumer's trust in the state is one value` with `Lines-Added`.

### Task 3: A model of the split's trust

Register rows 74 (the part the abstraction covers), 75, 76, 87.

**Files:** Create `bin/risex-indexer/tests/trust_model.rs` (or in `risex-monitor/tests` if it needs nothing of the binary); dev-dependency `stateright` there.

State: the real `Orderer`, the real `Trust`, and an abstract sealed side: `sent` (blocks handed over), `passed` (blocks it applied, `passed <= sent`), `cleared` (equals `passed` while not condemned), `condemned`, `stopped`, each block marked as carrying a cause or not. Actions: the Task 1 deliveries; a pending transaction fails; hand a sealed block over; the sealed side passes one block (with or without a cause, under stop or continue); a rollback copy answered (only when `passed == sent` for the blocks sent before the request) or the sealed side gone (incomplete).

Properties: `Settled` is never told while a block that made the state suspect is above `passed`; never after a cause under continue; a copy is of exactly the blocks sent before the request; `may_publish` is false whenever the pending state is a stand-in; at a stop, the last thing told is `Suspect`.

- [ ] State the abstraction in the file's head comment: which real behaviours of `sealed.rs` it stands for (`:296-329` stop, condemn, cleared; `copy_for_pending`) and which it leaves out (storage reads, files, snapshots).
- [ ] Small bound in the suite, larger behind `#[ignore]`; states and seconds recorded. A failing property: counterexample to a named test in `monitor_split.rs` style, then the fix.
- [ ] Commit `test(indexer): the consumer is never told settled too early, in every interleaving`.

### Task 4: The monitor equals the full pass, with resets and rollbacks

Register rows 77, 79; `crates/risex-views/DESIGN.md:184,191`.

**Files:** Create `crates/risex-views/tests/monitor_property.rs`; add `proptest` to `crates/risex-views` dev-dependencies.

- [ ] Reuse the population generator of `tests/wake.rs:350-436` as a proptest strategy (do not change `wake.rs`). Operations: record change, mark move, time move, flush, seal, rollback to the last seal, reset of one shard (`Publisher::republish`, with and without a doubt held), for 1, 2 and 4 shards, wake filter on and off.
- [ ] After every flush: the shards' units equal `sweep` (`assert_equals_sweep`, `tests/common/mod.rs:440`); a shard reset mid-doubt is told the doubt; after a rollback the shards equal a fresh start from the restored state.
- [ ] Coverage counters: resets, rollbacks and doubts each occurred in the run.
- [ ] Commit `test(views): the monitor equals the full pass under resets, rollbacks and doubt`.

### Task 5: The ported Solidity over the full range

Register row 81. Today four functions on 128-bit inputs (`crates/risex-state/tests/sol.rs:368-400`).

**Files:** Modify `crates/risex-state/tests/sol.rs` (add only).

- [ ] List every function under `crates/risex-state/src/sol/` (`mulWad`, `mulWadUp`, `sMulWad`, `collateral`, `median3`, `toWad`, `quoteMakerFill`, `tradingFee`, `executionLossReserve`, `isUnhealthy`, `intervalOverlap`, `toPriceUnchecked`, `skewSize`, `calculateFundingPayment`, and the rest). For each: a reference in 512-bit integers (`ruint::Uint<512, 8>`, signed by hand) written from the Solidity at `v0.1.30`, including where the contract reverts.
- [ ] Property per function over the full input width: the port returns the reference's value, and returns `MathError` exactly where the contract reverts. Edge strategy: weights toward 0, 1, `MAX`, `MAX - 1`, powers of two, `WAD` multiples.
- [ ] A mismatch is a finding: failing input kept, port fixed, the mirror lock (`audit/mirror.lock`) untouched unless a citation changes.
- [ ] Commit `test(state): every ported function against a wide-integer reference, full range`.

### Task 6: The book against an eager reference

Register row 85; `crates/risex-state/DESIGN.md:187-194`.

**Files:** Create `crates/risex-state/tests/book_reference.rs`.

- [ ] An eager book in the test file: every level a plain list of orders, a take settles every maker it crosses at once, cancels and adjusts applied directly; no lazy claimable counters, no segments. Written from the contract's semantics (`LibPerpsOrders.sol` and its matching library at `v0.1.30`), under 250 lines.
- [ ] Reuse the operation strategy of `tests/order_totals.rs:302-337` (Rest, Take, Cancel, Adjust, Settle; copy it, do not change that file). After every operation: per maker, filled and remaining steps, the chunks the real book predicts once fully settled, resting totals, and open depth per level equal the reference; the owner index equals a scan.
- [ ] This is the largest task. If the reference cannot be written faithfully under 250 lines, or the contract's rounding per chunk cannot be reproduced from the source in two hours of work, stop: commit what holds (depth, remaining steps, owner index) and record what was left.
- [ ] Commit `test(state): the lazy book equals an eager reference on random operations`.

### Task 7: Parsers on arbitrary and damaged bytes

Register rows 82, 83, 84.

**Files:** Tests in `crates/risex-log/tests/`, `crates/risex-store/tests/`, `crates/risex-source/tests/`, `crates/risex-index/tests/`; fixes in the sources named below. Add `proptest` to the dev-dependencies of the crates that use it.

For each parser two properties: arbitrary bytes never panic and never allocate more than a small multiple of the input; a valid encoding with one byte flipped, one byte removed or a tail cut is an error or decodes to a value that re-encodes to the same bytes.

- [ ] Log record: `decode` (`crates/risex-log/src/record.rs:287`); round trip `decode(encode(x)) == x` over generated blocks. Suspected: `record.rs:66` `first_log_index..` overflows.
- [ ] Log segment and open file: `read_sealed` (`segment.rs:161`), `scan` (`open.rs:42`). Suspected: `segment.rs:184` allocates `raw_len` from the file (bound it by a stated maximum segment size and by a ratio to the compressed length); `open.rs:61` `last + 1`. Every crash step of a seal (row 82): a model of the file system steps `write temp, sync, rename, sync dir, truncate open` with a crash after each, reopening after each: no block lost, none twice.
- [ ] Snapshot: `decode` (`crates/risex-store/src/lib.rs:194`).
- [ ] Block envelope: `parse_envelope` (`crates/risex-source/src/record.rs:105`). Suspected: `record.rs:63` `.zip(first..)` with a huge first log index.
- [ ] Shred frames: `Feed::on_text` paths (`one_pass`, `one_pass_raw`, `two_pass`) and `RawStorage::words` on arbitrary and mutated JSON: never panic.
- [ ] Index: keys sort numerically for all values (property over `keys.rs` builders, row 84); a short or over-long key or value read from the store is `IndexError::Corrupt`, not a panic (`store.rs:418,485,510,538,572-582`, `keys.rs:25,68`).
- [ ] Each confirmed panic or unbounded allocation: one commit, test and fix, `fix(log): ...`, `fix(source): ...`, `fix(index): ...`. After the fixes: all fixtures decode, and one mainnet segment copied to a temporary directory reads to the same block count as before (Review Focus 5).
- [ ] The passing properties: `test: the decoders hold on arbitrary and damaged bytes`.

### Task 8: Sums that wrap silently

`docs/audit/2026-11-correctness.md` section 5. `U256` `+` wraps in every profile; `I256` `+` wraps in release.

**Files:** Modify `crates/risex-state/src/book/totals.rs:171`, `crates/risex-views/src/account.rs:198-200`, `crates/risex-state/src/gaps.rs:132`, `crates/risex-state/src/taker.rs:209-212`, `crates/risex-state/src/position.rs:144`; tests beside each.

- [ ] For each site, first a test that drives it to the wrap (values near `U256::MAX` / `I256::MAX`) and shows the silent wrong value on `origin/main`; if the site cannot be reached with any state the reducer accepts, record the bound and leave the code.
- [ ] Reachable sites: `checked_add` into the error the function already returns (`MathError::Overflow` in `risex-state`; in `account.rs` the path `:166` already uses). Sites with a bound comment (`LibTick.rs:13`, `position.rs:119`, `margin.rs:72`, `taker.rs:122,151`, `oracle.rs:221`) are left; each gets a property test of its stated bound instead.
- [ ] `alloc-count` equal; these are on the fold and reducer paths, so the commit states the `reduce_all`, `monitor_replay`, `flush_widest`, `sweep` counts, and CI's instruction gate is the judge.
- [ ] One commit per site that changed: `fix(state): a resting notional that would wrap is an error`, and so on.

### Task 9: One batch, one block, in release

Register row 80: the third `debug_assert` (a batch of notes is of one block and the time does not move with notes unflushed, `crates/risex-views/src/publish.rs` near `:199` and `:245`).

- [ ] Test in `crates/risex-views/tests/monitor_batch.rs` style (new file): a note of another block without a flush, in a release-like build (`debug_assertions` off cannot be set per test: assert through the returned error). Decide the release behaviour as phase 1 did for the other two: an error returned to the caller, which ends the run with a cause. Follow the shape of commit `710a7e2` (phase 1's fix of the other two).
- [ ] Gate counts stated. Commit `fix(views): a batch that spans two blocks is an error in release`.

### Task 10: Proof and write-up

**Files:** Create `docs/audit/2026-11-types-and-proofs.md`; update the register table in the spec (the "Today" column only, lines 71-87) and the invariant tables of the crates' `DESIGN.md` that gained a check.

- [ ] `cargo fmt --all --check`, clippy with `-D warnings`, `cargo nextest run --workspace` (time recorded), doc tests, doc build with warnings as errors, `cargo bench --workspace --no-run`, `scripts/check-loc.sh origin/main`, `scripts/check-file-length.sh`, the commit check. The ignored large-bound models and the 20,000-case tests run once, results recorded.
- [ ] `alloc-count` through `scripts/check-gate.sh`; `risex-audit shadow` against `origin/main`: 0 different fields; the mainnet monitor equality at 1, 2 and 4 shards if the data is present.
- [ ] Write-up: per register row, what checks it now and at what bound; every finding (input, cause, fix, commit); model sizes and times; the abstraction of Task 3 and what it cannot show; what was stopped or left and why; what was not verified.
- [ ] Fresh-context whole-branch review, then its fixes.
- [ ] Commit `docs(audit): what is now proven, at what bounds, and what the proofs found`.

## Expected gain

A goal, not a promise: twelve of the seventeen register rows move from "example" or "nothing" to a model check or a property test; three suspected panics on damaged input and up to five silent wraps are confirmed or ruled out and, if real, fixed. No speed change is expected; a checked addition on the fold path must stay inside the gate or be reverted and recorded.
