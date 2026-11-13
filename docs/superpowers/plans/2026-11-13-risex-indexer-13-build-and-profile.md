# Build Settings and CPU Profile Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Take the CPU gains that need no design change (release profile, allocator), then profile the reducer, the parser and the live process for the first time and fix only what the profile shows is cheap and worth it.

**Architecture:** Everything is decided by three repeatable measurements that exist already: the offline replay of 1,000 recorded mainnet blocks (`risex-audit shadow`, which reports the reducer's own time), the frame-parse bench and the views bench. Each build setting is tried alone against the same baseline and kept only if it clears a fixed threshold. A profile then names the functions that dominate; two known suspects and whatever else the profile shows are changed only above a fixed share. The end state of the replay must stay byte-for-byte the same state.

**Tech Stack:** Rust 1.96 (edition 2024), cargo profiles, `mimalloc`, criterion 0.7, `samply` (or macOS `sample`) for profiles.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md`. Baselines: `docs/audit/2026-11-tail.md` (run C), `docs/audit/2026-11-first-shred-and-queue.md` (parse bench).

## Global Constraints

- Edition 2024, `rust-version = "1.96.0"`; `cargo clippy --workspace --all-targets -- -D warnings` stays clean; `cargo test --workspace` passes (585 before this plan).
- Panics keep unwinding: no `panic = "abort"`. The follow loop turns a panic of the fetch task into an error, and a test proves it.
- No CPU-specific build flag is committed. `target-cpu=native` is measured and reported; the deployment host's CPU is not known.
- The reducer's results do not change: after every change the replay's end snapshot equals the baseline's (`risex-audit diff-snapshots`: 0 different).
- A change is kept only if it clears its threshold below; otherwise it is reverted and the results document says so with the number.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.
- Chain data: subgraph first, then `https://archive.rpc.risechain.com`; no chunked log scans over the public RPC.
- Nothing is pushed, merged or published.

## The measurements

Inputs, git-ignored, in the main checkout: `/Users/tudo/repo/rise/risex-indexer/recordings/replay-26946853/start.snap` (state as of block 26,946,852) and `blocks/` (blocks 26,946,853 to 26,947,852, 238,778 transactions). If they are gone, make them again: a `risex-audit bootstrap` at any recent block, then `risex-indexer scan --rpc https://archive.rpc.risechain.com --record` for the 1,000 blocks after it.

| Name | Command | Figure |
|---|---|---|
| M1 apply | `risex-audit shadow --snapshot start.snap --dir blocks --from 26946853 --to 26947852 --out-snapshot out.snap --out out` ten times | median and spread of `apply_micros_total`; also wall time and peak memory (`/usr/bin/time -l`) of one run |
| M2 parse | `cargo bench -p risex-source --bench shred_parse` | `one_pass_no_state`, time per frame |
| M3 views | `RISEX_SNAPSHOT=start.snap cargo bench -p risex-views --bench views` | `sweep`, `account_view_widest`, `state_clone` |

**Noise** is the spread (max minus min) of M1's ten runs on the baseline, as a share of its median. **A gain** is a median that improves by more than twice the noise and by at least 3 %. Run nothing else on the machine while measuring.

## Review Focus

1. A build setting that speeds one measurement and slows another by more than the noise: it is not kept on the strength of the first alone; the document shows both.
2. The allocator in a test binary or a bench: it must be set in the two binaries only (`bin/risex-indexer`, `bin/risex-audit`), never in a library crate, so that libraries stay usable by a consumer with its own allocator.
3. Sharing a transaction between the orderer's buffer and what it emits: a rollback or a completion must still see the buffer's transactions unchanged, and a consumer must not be able to mutate what the orderer compares against the sealed block.
4. Skipping the second decode of a sealed log: a log that does not decode must still stop the run with the same report as today (`undecodable`, `stopped_on`).
5. Peak memory with the new allocator: a lower time bought with markedly more memory (over 25 %) is reported as a trade, not as a gain.

---

### Task 1: Baseline

**Files:**
- Create: `docs/audit/2026-11-build-and-profile.md` (section 1)

- [ ] **Step 1: Build the baseline** (`cargo build --release -p risex-indexer -p risex-audit`) and keep the two binaries aside as `*.baseline`.
- [ ] **Step 2: Run M1, M2, M3** and write section 1: each figure, the noise, the host, and the baseline's `out.snap` kept as `baseline.snap`.
- [ ] **Step 3: Commit.** `git commit --no-gpg-sign -m "docs(audit): baseline of the build and the profile"`

---

### Task 2: Release profile

**Files:**
- Modify: `Cargo.toml` (workspace root)

Try each alone against the baseline, then the kept ones together:

| # | Setting | Kept when |
|---|---|---|
| P1 | `[profile.release] lto = "thin"` | a gain in M1 or M2 and no loss beyond the noise in the others |
| P2 | `lto = "fat"` in place of P1 | a gain over P1 of at least 3 % in M1 or M2 (it costs build time: report the clean build time of each) |
| P3 | `codegen-units = 1` | as P1 |
| P4 | `RUSTFLAGS="-C target-cpu=native"` | never committed: measured on top of the kept settings and reported |
| P5 | `debug = "line-tables-only"` | always: it costs no speed (confirm with M1) and the profile of Task 4 needs it |

- [ ] **Step 1: Measure** each row with M1, M2 and M3.
- [ ] **Step 2: After each kept setting,** run the replay and `risex-audit diff-snapshots out.snap baseline.snap`. Expected: 0 different.
- [ ] **Step 3: Run the suite and clippy.**
- [ ] **Step 4: Commit** the kept settings. `git commit --no-gpg-sign -m "build: release profile chosen by the replay and the parse bench"` — the message lists each setting with its number.

---

### Task 3: Allocator

**Files:**
- Modify: `bin/risex-indexer/Cargo.toml`, `bin/risex-indexer/src/main.rs`, `bin/risex-audit/Cargo.toml`, `bin/risex-audit/src/main.rs`

**Interfaces:** `#[global_allocator] static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;` in each `main.rs`, with `mimalloc = { version = "0.1", default-features = false }`.

- [ ] **Step 1: Measure** M1 (time and peak memory), and M2 by parsing the bench's 200 frames in a release binary linked with the allocator (criterion benches link the system allocator: add the allocator to the bench with `#[global_allocator]` for this measurement only and do not commit that).
- [ ] **Step 2: Keep it** when M1 or the parse gains and peak memory is not more than 25 % above the baseline's; otherwise revert and record the numbers.
- [ ] **Step 3: Replay and compare** with `baseline.snap`: 0 different. Suite and clippy.
- [ ] **Step 4: Commit** if kept. `git commit --no-gpg-sign -m "perf: mimalloc in the two binaries"`

---

### Task 4: Profile

**Files:**
- Modify: `docs/audit/2026-11-build-and-profile.md` (section 3)

Tool: `samply` (`cargo install samply --locked`) if it installs and runs without elevated rights; otherwise macOS `/usr/bin/sample <pid> <seconds> -file <out>`. Say which was used.

- [ ] **Step 1: Profile the reducer.** The replay, repeated in a shell loop for at least 30 seconds of samples. Report the 20 functions with the most self time and the 10 call paths with the most total time, each as a share, with reading and decoding the recorded files reported apart from the reducer.
- [ ] **Step 2: Profile the parse.** The `shred_parse` bench binary (`--profile-time 30`).
- [ ] **Step 3: Profile the live process.** A `risex-indexer run` from a fresh `risex-audit bootstrap`, sampled for 5 minutes after `caught up`. Report, as shares of the process's CPU time: the stream task (socket, TLS, parse), the follow loop, the reducer on pending, the reducer on sealed, the sealed fetch and its decode, the orderer's clone of each transaction (`Ordered::Tx` built from the buffer), the decode of every tracked log at a seal in `run`, allocation and freeing, and everything else. Also report the process's CPU use as a share of one core.
- [ ] **Step 4: Write section 3** and commit. `git commit --no-gpg-sign -m "docs(audit): where the CPU goes"`

---

### Task 5: The fixes the profile allows

**Files** (each only if its rule fires):
- `crates/risex-order/src/orderer.rs`, `crates/risex-order/src/follower.rs`, consumers of `Ordered::Tx` in `bin/risex-indexer`
- `bin/risex-indexer/src/run.rs`
- whatever function the profile names

| # | Change | Made when |
|---|---|---|
| F1 | The orderer shares a transaction instead of cloning it: the buffer and `Ordered::Tx` hold an `Arc<TxLogs>` | the clone and the frees it causes are at least 3 % of the live process's CPU time |
| F2 | A sealed log is decoded once: `run` learns that a log does not decode from the reducer's own decode instead of decoding every tracked log again at the seal | that second decode is at least 3 % of the live process's CPU time |
| F3 | Any other single function or call path | it is at least 10 % of the reducer's or the parser's time **and** the change is under about 30 lines with no new dependency and no change of result; otherwise it is listed for a later plan |

- [ ] **Step 1: For each rule that fired, write the failing test first.**
  - F1 (Review Focus 3): in `crates/risex-order/tests/`, a rollback and a completion after transactions were emitted still compare against the buffer correctly (the existing tests cover it: they must pass unchanged), plus one test that `Ordered::Tx` hands out the same allocation the buffer holds (`Arc::ptr_eq`).
  - F2 (Review Focus 4): the existing `run` test for an undecodable tracked log must pass unchanged, and a new one asserts the report for a block that holds one undecodable log among decodable ones: `undecodable == 1`, `stopped_on` names that transaction.
- [ ] **Step 2: Implement,** one commit per rule.
- [ ] **Step 3: After each,** M1, the replay comparison with `baseline.snap` (0 different), the suite and clippy.

---

### Task 6: The result

**Files:**
- Modify: `docs/audit/2026-11-build-and-profile.md` (sections 4 and 5)

- [ ] **Step 1: Final M1, M2, M3** on the branch head, beside the baseline, with peak memory and the clean release build time of both.
- [ ] **Step 2: One mainnet run** of 20 minutes after `caught up` on the final binary: exit 0, 0 reducer errors, `states_equal` true, 0 rollbacks expected. Its latency table goes beside run C's with the activity of each, and the text says that one run cannot show a few microseconds.
- [ ] **Step 3: Write sections 4 and 5:** every setting and fix with its number and whether it was kept; what `target-cpu=native` would add; what the profile shows that was not changed, ranked, for a later plan.
- [ ] **Step 4: Commit.** `git commit --no-gpg-sign -m "docs(audit): the build settings and fixes that were kept"`

## Not in this plan

- Profile-guided optimisation, a SIMD JSON parser, narrower integer types, a dedicated thread for the loop.
- Any change of data structure or of what the reducer computes.
