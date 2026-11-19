# Convergence: a smaller, faster, checkable repository

A program of work, not one plan. It comes from six read-only reviews of `main` made on 2026-11-17 (structure,
duplication, state machines and invariants, hand-written code against libraries, hot paths and benchmarks,
production readiness). Nothing here has been built or measured: every saving is an estimate from reading the
code against the recorded figures in `docs/audit/`, and is marked as such.

## 1. Where the repository stands

- 53,400 lines of Rust: 27,200 of source (13,000 in ten library crates, 14,200 in the two binaries) and 26,200 of
  tests and benchmarks.
- The layering holds: `abi`, `order`, `state` and `views` have no file, clock, thread or network use; no `unsafe`
  and no `unwrap` outside tests anywhere; typed errors in every library; every queue bounded; every file
  checksummed.
- What the reviews found wrong is concentrated in four places: the two binaries (library logic, duplication,
  one binary depending on the other), test support copied between crates, the monitor's failure paths (silent
  stops, one likely bug), and the absence of any gate that would catch a slowdown.

## 2. What the owner asked for, and what can be promised

| Asked | What this program does about it |
|---|---|
| Fewer lines | Source lines must fall. Estimated: about 500 removed safely, 200 more with care, against about 300 added by correctness fixes: **net about −300 to −400 of source** (−1.5 %). Tests: about 600 removed by a shared test kit, and several hundred added by the new proofs; tests are not held to "smaller" |
| Better performance, no regression | A gate in CI that fails on +2 % instructions or any new allocation; estimated gains in §6 |
| Rules against mistakes | §3: twelve rules, each mechanical |
| Invariants | §4: a register of every invariant with how it is enforced, and a rule that a change may only raise that level |
| Formal verification | §5: what each tool can honestly prove here, and what it cannot |
| Prefer a package to hand-written code | The review found no large win: most hand-written pieces are the right choice (§7). Two changes use what is already in the tree; one new crate is worth a measured trial |
| A loop that converges | §8: the stopping rule |

The honest size of it: this code is not bloated. The program is mostly about putting code where it belongs,
closing the gaps that make it unsafe to operate, and making regressions impossible to merge, with a modest
reduction in lines and a real but unmeasured gain in latency.

## 3. Rules

Each rule is checked by a script or by CI, not by intention.

1. **One concern per pull request**: a move, a deletion, a fix, or a speed change, never two. A reviewer must be
   able to say which gate proves it.
2. **A behaviour-preserving change proves identity**: the replay fixture ends in a state equal to
   `fixtures/replay/end.snap.zst`; `risex-audit shadow` over the recorded window gives the same snapshot as
   `main`; JSON reports have the same keys; `cargo nextest list` is the same set or a superset.
3. **A change under `crates/risex-state` or `crates/risex-views` reruns the monitor's equality**: the fixture
   after every transaction, and the mainnet range with injected rollbacks at 1, 2 and 4 shards, 0 differences.
4. **A pure move is checked as a move**: the multiset of lines before equals the multiset after (the check plan
   19 used).
5. **Source lines are a ratchet**: `scripts/check-loc.sh` prints source lines per crate against the merge base.
   A refactor may not raise the total; a fix states its added lines in the pull request.
6. **No test is weakened**: in a refactor, a test file may change its imports and helpers only; an assertion
   that changes needs its own pull request and reason.
7. **The speed gate** (§6) passes, and anything that touches a thread boundary, a queue or I/O also passes the
   live protocol.
8. **A claimed gain that does not show is reverted**, as plans 25 and 26 did, and the audit document keeps the
   numbers.
9. **A new dependency needs all of**: it removes more of our lines than it adds in risk, or a measured gain; a
   licence `deny.toml` allows; a release in the last six months; and a line in the audit document saying why.
10. **The invariant register (§4) only goes up**: a change may raise an invariant's level of enforcement and
    never lower it.
11. **Nothing new on the shred path**: no allocation, lock, system call or log line is added between a frame's
    arrival and its verdict; the allocation count in the gate enforces it.
12. **One writer per set of files**: phases that touch the same files run one after another, and after plan 27.

## 4. The invariant register

How each invariant is enforced today, and the level this program takes it to. Levels, weakest first: nothing,
example test, mainnet replay, property test, runtime check, type.

| Invariant | Today | Target |
|---|---|---|
| Pending equals sealed once everything is sealed | property test; model check at 2 blocks of 2 shreds, and ignored at 3 of 2 (phase 5) | + model check of every interleaving (small bounds) |
| A faultless stream never rolls back | property test; model check (phase 5) | same |
| `pending_tip ≥ next_sealed`, buffers within 64 blocks | nothing direct; model check at 3 blocks (phase 5; the 64-block window is not reached) | model check |
| A sealed block is never skipped; a copy is of the blocks sent before | structure, example; a model of the pending side against a stand-in for the sealed one (phase 5) | TLA+ or `shuttle` model |
| Not "settled" before the sealed side passed the block | runtime, example; two swappable `u64`; `Trust`, a property test and the model (phase 5; one defect fixed) | type (`BlockNumber`), model |
| Nothing is published from a stand-in state | a `bool`, one test; `Trust::may_publish` in the model and a property test (phase 5) | type (`Pending::{Live, Lost}`) |
| The monitor equals the full pass after every flush | fixture and mainnet replay; property test over random histories with resets, rollbacks and doubt (phase 5) | + property test over the real monitor with failed sends |
| The wake filter equals the exact recheck | seeded random test; bound proven by hand | + boundary property test of the bound |
| A reset shard equals a fresh start, **including doubt** | example, and a test that the doubt is sent at the rebuild (was the bug of §9, fixed); property test with resets and rollbacks, one trust value (phase 5) | property test; one trust value |
| A batch is of one block; verdict units match legs | one block per batch: `debug_assert` only; a note at a time move and a short unit list: runtime in release (phase 1); the first: a test of what release does, no error added (phase 5) | runtime for the first too |
| Ported Solidity equals the contracts | 4 functions property-tested on 128-bit inputs; mainnet; every function against a 512-bit reference over the full range (phase 5) | every function against a big-integer reference, full range |
| Log: torn tail cut, a seal crash loses nothing | examples, every truncation point of a three-record segment, and damage before a whole record is an error (phase 1); every crash step of a seal and every cut of an open file (phase 5) | every crash step |
| decode(encode(x)) = x; damage is an error | examples; property tests on arbitrary and damaged bytes (phase 5; six defects fixed) | fuzz targets |
| Index keys sort numerically | two examples; property test over the key builders (phase 5) | `kani` |
| Book: every chunk event is the predicted chunk | runtime, mainnet; differential test against an eager reference (phase 5) | + differential test against an eager reference |
| Stops are recorded durably and in order | runtime since phase 1: directory sync after the rename, stops read sorted and unique, an operating-system lock per writer; not tested against a power loss | runtime |
| A sealed block follows the last one applied; a state with a cause counted against it is neither saved nor called settled | nothing; `Trust::condemned` in the model (phase 5) | runtime since phase 1 (the parent hash where the source gives one; `condemned`) |

## 5. Verification: what each tool can do here

| Tool | Use | Limit |
|---|---|---|
| Property tests (`proptest`, already a dependency) | the monitor under failed sends; the wake bound at its boundary; ported math against a big-integer reference; the settlement walk against an eager reference; log truncation at every byte | finds counterexamples, proves nothing |
| `stateright` on the real `Orderer` | every interleaving of shreds, faults and seals for 3 blocks of 2 shreds | small bounds only (about 10⁵ to 10⁶ states, estimated) |
| TLA+ (one small specification) | the pending and sealed sides: settled only after cleared, a stop told before the end, a copy equal to sealed | a model of the design, not of the code |
| `kani` | small pure functions: interval overlap, id packing, key byte order, the quantity parser | impractical on 256-bit division and on codecs with vectors |
| `cargo fuzz` | the shred JSON, log records, the snapshot header: never panic, canonical round trip | needs nightly; runs outside CI |
| `loom` | almost nothing: the channels are tokio's and the standard library's | not worth it; said so to avoid a false promise |
| Types | one trust value; `Pending::{Live, Lost}`; newtypes for block numbers, steps, ticks and timestamps at the five call sites where same-typed arguments can be swapped | touches signatures across crates |

## 6. Speed: the gate and the expected gains

**The gate (CI, shared runners).** Wall-clock thresholds are useless there: the recorded drift is 5 to 15 % by
the hour. The gate counts instructions and allocations on ten benchmarks over committed inputs, building the
merge base and the head in the same job, and fails at +2 % instructions or any rise in allocation count. A
commit trailer lifts one row for a deliberate change. Three benchmarks are new: the fixture replayed through
publisher and shard, a flush of the widest account, and the oracle price transaction alone. The
instruction-count tool needs Linux and its interface must be checked before adopting it.

**The live protocol (a quiet machine, by hand).** Four processes from one fresh bootstrap: base twice as the
control pair, candidate twice; 1,200 s; three rounds with the launch order rotated; valid only if every run
exits 0 with equal states and sample counts within 5 %; an effect counts if it exceeds twice the control
pair's difference and one histogram bucket.

**Expected gains.** All estimates; today's medians are 55 µs from shred to verdict with one shard, 0.38 µs for
an order transaction, 7.5 µs for an oracle price transaction, 6.1 ms for a full pass.

| Change | Expected | Effort | Exactness |
|---|---|---|---|
| Spin briefly before parking on the shred queue | −8 to −15 µs shred to verdict; a core while spinning | small | none |
| `foldhash` and vectors indexed by market in the shard and wake filter | −2 to −4 µs on a market maker's flush | small | none |
| Wake filter: reuse buffers | −1 to −2 µs per recheck | small | none |
| Parse: drop the unread field, no string per number, one collection | −1 to −2 µs of 5 | medium | none |
| Oracle: check "seeded" once per log | 7.5 → about 5.5 µs | small | none |
| A 256-bit fast path where 512 bits are never needed | about −10 % of a full pass | small | property test |
| Publish a leg, not the whole record | −4 to −6 µs on a maker's flush | large | proofs rerun |
| A health-only full pass (the reference stays) | 6.1 → 1.5 to 2.5 ms | medium | proofs rerun |
| Profile-guided optimisation | 5 to 15 % typical; never measured here | medium | none |
| alloy without `providers` | about 65 fewer crates to build | small | none |

If the small items hold, shred to verdict goes from 55 µs to roughly 35 to 45 µs. That figure is a sum of
estimates and will be replaced by the protocol's measurement.

## 7. Packages against hand-written code

| Ours | Verdict | Reason |
|---|---|---|
| Hash maps in the shard and wake filter (default hasher) | replace with `foldhash`, already in the tree | the state crate already does, 3 to 4 times faster on these keys |
| A second histogram in `drive.rs` | fold into our own | 35 lines |
| Shred JSON (`serde_json`) | trial `sonic-rs`, measured on both architectures | 55 % of parse time is skipping; it wants a CPU-specific build, a risk on x86-64 |
| Queue to a shard thread | trial a wait-free ring only if threaded shards are wanted | needs a spinning reader |
| Our histogram, channels, backoff, log format, WebSocket client, 256-bit arithmetic, RocksDB | keep | each measured or reasoned in the review; RocksDB lost to `redb` on speed but won on size by 4.5 times |
| Snapshot codec (`bincode` 2, unmaintained) | move to `postcard` when forced | off the latency path |

## 8. The phases and the stopping rule

Each phase is its own plan and pull request series, run after plan 27 lands.

| Phase | What | Lines | Risk |
|---|---|---|---|
| 0. Gates | the instruction and allocation gate, three new benchmarks, `check-loc.sh`, the move check, `--locked`, doc warnings as errors, the Solidity mirror check in CI | + scripts and benches | none to behaviour |
| 1. Correctness | §9, each with a failing test first | + about 300 source | low; adds checks |
| 2. Free speed | the small rows of §6 | about 0 | none to exactness |
| 3. Delete and merge | shared test kit; the audit tool's four storage readers and three contexts into one; test-only code out of production types; the second histogram; five copies of the monitor's fan-out block; stale comments; step B and C renamed in code; the binary renamed | − about 500 source, − about 600 tests | low |
| 4. Structure | report rows and the JSON-lines writer to a library, so the audit tool no longer depends on the service; the monitor's runner to a library (it is reimplemented twice today); the service as a library; one apply-and-report step where five exist; twelve file splits; timing harnesses out of the test suite | moves about 6,000; removes about 150 | medium |
| 5. Types and proofs | §4 targets and §5 tools | + tests; source about flat | low |
| 6. Operations | a metrics and health endpoint over the existing counters; distinct exit codes; pruning; a data-directory lock; a run section in the README; a licence | + about 250 source | low |
| Later, measured first | publish a leg; the health-only pass; a SIMD parser; profile-guided optimisation | | |

**Stopping rule.** After each phase, two independent reviews (one for correctness, one for size) read the
result. The loop ends when two consecutive rounds report nothing above a nit, the gate is flat, and the source
line count did not move. A finding that keeps returning becomes a rule in §3 or a lint.

## 9. Defects the reviews found (phase 1)

Each was to be confirmed by a failing test before it was fixed; none had been reproduced. Executed on 2026-11-18; the account of each,
with the failing test, the lines added and what is left, is `docs/audit/2026-11-correctness.md`.

| Defect | Consequence | Outcome |
|---|---|---|
| A shard rebuilt after falling behind is not told the state is suspect (`Monitor::recover` resets it; `republish` never sends the doubt) | with more than one shard, verdicts from an untrusted state reported as trusted | real; fixed (task 1) |
| `--on-error continue` still writes snapshots, and tells the consumer "settled" when pending merely equals sealed | an untrusted state saved and trusted at the next start | real; fixed (task 2); reverses a ruling of `2026-11-hot-loop-split.md` §8 |
| The ABI is pinned to one contracts commit and the storage layout and mirror lock to another | decoding and layout can disagree | real; **left**: rebuilt at `v0.1.30` the ABI has 137 events, the committed one 143, and the six extra are `script/legacy/` events; the owner decides |
| No parent-hash check on sealed blocks | a reorganisation or a load balancer mixing forks goes unseen | real; fixed (task 4), for sources that know the parent hash |
| Release builds do not check integer overflow (to be measured before turning on) | a wrap instead of an error | measured, **left**: within this machine's noise, the gate's instruction half needs a pushed branch; `U256` sums wrap whatever the profile says |
| A dead shard or consumer thread is treated as a full queue; failed writes of verdicts are discarded; verdicts are not flushed per message | verdicts stop with no sign | real; fixed (task 6) |
| Snapshot, anchor and coverage writes do not sync the directory; stops are read unsorted; no lock on the data directory | a recorded stop can vanish; two processes corrupt the open segment | real; fixed (task 7); the lock is per file, and the index store has its own |
| The open log segment is truncated at the first bad record wherever it is | damage in the middle silently drops synced blocks | real; fixed (task 8) |
| A stream that is never idle starves the sealed fetch; a stuck sealed side holds the stop | liveness | real; fixed (task 9) |
| The stream's connection errors are never logged; the monitor has no log line | an outage with no cause shown | real; fixed (task 10) |

## 10. Decisions for the owner

- Three timing harnesses (about 700 lines) live in the test suite and carry several equality proofs: move them
  to the benchmarks (proposed) or delete them.
- The `follow` command (about 170 lines) proves ordering by a digest, which `run` now does by comparing states:
  keep or remove.
- Spinning costs a core: accept it for 8 to 15 µs, or keep parking.
- Release overflow checks: turn on if the measured cost is within the gate.
