# Cleanup, CI and benchmarks (plan 19)

Results of `docs/superpowers/plans/2026-11-15-risex-indexer-19-refactor.md` at `81f3780c`. Branch `tudo/refactor-54f3e8`, from `main` at `133a611`
(code of `2190085`). Nothing is pushed or merged.

## 1. Baselines (before any structural change)

Criterion, release profile (`lto = "thin"`, `codegen-units = 1`), Apple silicon laptop, other work stopped; each row is
criterion's own interval `[low estimate high]` for the whole group iteration, with the throughput it reports. Fixture:
`fixtures/replay`, 100 blocks, 13,023 stored transactions (only transactions with a log of a tracked contract are in the log, so this
is fewer than the 16,978 a `shadow` replay of the recordings applies; the end state is the same, see its README).

| Benchmark | Time per iteration | Per element |
|---|---|---|
| `replay/all` (13,023 tx, whole fixture) | 7.29 ms, **7.35 ms**, 7.41 ms | 0.56 µs per tx |
| `kind/PlaceOrder` | 2.93, **2.95**, 2.98 ms | |
| `kind/CancelOrder` | 1.61, **1.65**, 1.69 ms | |
| `kind/OrderWithClientId` | 2.95, **3.00**, 3.05 ms | |
| `kind/OnSettleMakerChunk` | 117.4, **117.9**, 118.7 µs | |
| `kind/OnTakeLevel` | 83.4, **87.9**, 92.1 µs | |
| `kind/OracleData` | 1.66, **1.67**, 1.69 ms | |
| `kind/PerpsImpactPricesUpdated` | 3.63, **3.66**, 3.68 ms | |
| `kind/PerpsPremiumEmaUpdated` | 724.9, **726.0**, 727.2 µs | |
| `kind/SnapshotPremiumIndex` | 306.4, **313.2**, 320.6 µs | |
| `kind/CollectedFees` | 154.7, **162.8**, 175.1 µs | |
| `kind/ValueUpdate` | 521.4, **522.8**, 524.8 µs | |
| `kind/SetPrice` | 46.7, **46.9**, 47.1 µs | |
| `kind/FallbackPriceUpdated` | 47.6, **48.2**, 48.9 µs | |
| `orderer/shreds_then_seal` (100 blocks) | 5.43, **5.46**, 5.49 ms | 0.42 µs per tx |
| `codec/encode` (100 records) | 551, **556**, 561 µs | |
| `codec/decode` (100 records) | 2.96, **2.98**, 2.99 ms | |
| `segment/seal` (zstd level 3, 100 blocks) | 75.4, **76.5**, 77.5 ms | |
| `segment/read` (open the log, read 100 blocks) | 6.75, **6.82**, 6.90 ms | |
| `decode/fixture_block` (existing, 294 logs) | 8.14, **8.16**, 8.19 µs | 36.0 M logs/s |
| `shred_parse` two_pass / one_pass / one_pass_no_state (existing, 200 frames) | 2.36 / 1.46 / 0.67 ms | |

A `kind/<event>` group times only the transactions that hold that event (two clock reads around each, about 40 ns, the same before and
after any change); the events occurring at least 100 times in the fixture each have one. `views` (existing) needs `RISEX_SNAPSHOT` and
measures nothing without it.

## 2. Proof that nothing changed

All against `main` (`2190085`, the code this branch started from), on the 1,000 recorded blocks 26,946,853 to 26,947,852.

| Check | Result |
|---|---|
| End snapshot of `risex-audit shadow`, `diff-snapshots` | 0 different after Task 3, after Task 4 and at the end |
| 15 interleaved replays, median `apply_micros_total` (min, max) | Task 3: main 103,935 (96,701 to 118,412), branch 102,696 (97,403 to 113,949). Task 4: main 99,301 (95,604 to 109,582), branch 100,208 (97,211 to 119,256), +0.9%, inside the spread. End: main 115,824 (111,356 to 122,303), branch 109,865 (102,273 to 114,707) |
| `history status` on a copy of `data/mainnet` (segments hard-linked, anchors and snapshots copied; the original is never written) | identical to `main`'s binary: three state ranges, no stops, no gaps |
| `history state-at` at 27,040,000, 27,052,809, 27,060,000 | block hashes equal; `diff-snapshots` 0 different |
| `index build` then `index check` on the same copy | 0 differences (`acct` 9,283,767, `txh` 10,077,043, `pend` 4,594,619, `kind` 897,067, `addr` 36) |
| `cargo test --workspace` | 791 passed, 7 skipped (796 on `main`: the removed commands and test took tests with them, the new ones add some) |
| `STATE_REVISION`, `SCHEMA_VERSION`, the log's `FORMAT`, the index's `BUILDER_VERSION` | not changed |

CI commands run locally, all passing: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo check -p <crate>` for each of the twelve crates, `cargo nextest run --workspace`, `cargo test --workspace --doc`, `cargo bench --workspace --no-run`, `scripts/check-commits.sh --self-test`, `scripts/check-commits.sh main..HEAD`, `scripts/check-file-length.sh`. **Not run** (not installed here, and nothing may be installed): `cargo deny check`, `cargo machete`, `typos`; their configuration (`deny.toml`, `typos.toml`) is written from their documentation. **The workflow itself has not run**: the first real CI run is after the owner pushes. The licences `deny.toml` allows are the ones the tree has: MIT, Apache-2.0 (with the LLVM exception), BSD-2-Clause, BSD-3-Clause, CC0-1.0, CDLA-Permissive-2.0, ISC, MPL-2.0, Unicode-3.0, Zlib. `scripts/check-commits.sh` over the history before the plan: 4 of 200 commits fail, all on a first line over 100 characters.

## 3. Lines of Rust, before and after

| Crate | src before | src after | tests and benches before | after |
|---|---|---|---|---|
| risex-abi | 122 | 124 | 131 | 129 |
| risex-audit | 9,397 | 9,070 | 5,423 | 5,023 |
| risex-config (new) | 0 | 316 | 0 | 116 |
| risex-history | 918 | 935 | 1,332 | 1,442 |
| risex-index | 1,592 | 1,601 | 1,068 | 1,079 |
| risex-indexer | 3,707 | 3,269 | 3,698 | 3,526 |
| risex-log | 1,374 | 1,402 | 671 | 754 |
| risex-order | 454 | 463 | 818 | 916 |
| risex-source | 1,142 | 1,079 | 429 | 475 |
| risex-state | 4,196 | 4,305 | 4,478 | 4,655 |
| risex-store | 203 | 218 | 576 | 587 |
| risex-views | 411 | 411 | 733 | 733 |
| **total** | **23,516** | **23,193** | **19,357** | **19,435** |
| all | 42,873 | 42,628 | | |

The plan expected about 2,000 lines removable; 245 net are gone (source -323, tests and benches +78). The cuts removed 1,043 lines of commands and tests, 55 of `import-book`, 148 of a sampled test, the stream's hold, and more; the benchmarks (about 350 lines), the fixture test, the new tests, the labels, the report types and the characterization tests add back. The deferred cuts (section 7) are about 400 lines.

Files over 500 lines: 15 (the list is the warning output of `scripts/check-file-length.sh`). Over 800: two, both on its allow list with their reasons, `risex-state/src/reduce.rs` (1,228, the reducer's exhaustive match, kept whole) and `risex-audit/src/replay.rs` (1,132, down from 1,442). Functions over 100 lines: 19, all carrying `#[expect(clippy::too_many_lines, reason = ...)]`: none was split.

## 4. Structure (Task 3)

New crate `risex-config` (`Emitters`, `Versions`, `load_tokens`, `ConfigError`; `Emitters::contracts()` replaces six lookups by string; `Versions::newest()` replaces two `at(u64::MAX).expect`). `risex-source` has features `rpc` and `shred` (default on): `risex-log`, `risex-history`, `risex-order`, `risex-index` build with neither, and `cargo tree -p risex-index -e normal` has no reqwest, hyper, tungstenite, alloy provider, futures or tokio. The log writer's queue is a `std::sync::mpsc::sync_channel`, so `risex-log` drops tokio. `verify.rs` became `ctx.rs` and `verify/seed.rs`, `replay.rs` lost `diff.rs` and `chain.rs`, `follow.rs` gave `drive.rs`, `run.rs` gave `ahead.rs` and `reducer.rs`, `main.rs` gave its scan command to `scan.rs`. Each move was checked by comparing the multiset of lines before and after (only signatures, visibility and rustfmt reflow differ).

## 5. The hot path (Task 5), each fix measured on its own

Every fix is an interleaved A/B of two benchmark executables (before and after, alternating, medians of 5 to 7 rounds). The baselines of section 1 cannot be compared with a run made later: the machine drifted by 5 to 7% on groups no change could touch (the final run of `decode/fixture_block` reads 8.0 to 8.3 µs again after the A/B showed 6.8; the same code, another hour).

| Fix | Number | Kept |
|---|---|---|
| 5.1 resting scans of a placement bound once; `Book::cancel_open` returns the open steps | `kind/CancelOrder` 1,606.5 to 1,529.0 µs (-4.8%); `replay/all` -0.5%; `PlaceOrder` -0.6%; control `SetPrice` +0.2% | yes |
| 5.2 `on_shred` takes the shred by value; `Ordered::Tx` and the buffer share `Arc<TxLogs>` | `orderer/shreds_then_seal` 5,703.7 to 3,064.6 µs (-46.3%) | yes |
| 5.3a topic0 table on `foldhash` | `decode/fixture_block` 8.2 to 6.8 µs (-16.4%) | yes |
| 5.3b the sealed side no longer decodes every tracked log again | not measurable offline (it is in the live `on_seal`); reducer bench with the new report type: `replay/all` -1.7% | yes |
| 5.4a visitor for quantities in `shred/wire.rs` | `two_pass` +1.3%, `one_pass` -0.4%, `one_pass_no_state` -0.6% | **no**, not committed |
| 5.4b digest instead of the clone of a block's first shred | not done (see rulings) | no |
| 5.5 correctness: log writer finished before an error propagates; grid confirmation limited to 10 s (53.03 s before) and a warning past 1 s; `apply_tx` returns each error with its log index and event; two `ReduceError` variants replace `MathError::Overflow` for a fractional leverage and an unknown margin mode | each with a test that failed first | yes |
| 5.6 `overflow-checks = true` | 109,838 to 113,284 µs (+3.1%, min +3.3%), above the plan's 3% | **no**, not committed |
| 5.6 fallback: checked arithmetic returning `BookError` at four of the five sites | `replay/all` 0.0%, `CancelOrder` -1.3%, `OnSettleMakerChunk` -3.7% | yes |
| 5.7 four large arms of `State::apply` as methods | `replay/all` +1.0%, others within +-1.2%: unchanged | yes |
| 5.8 the thread hand-over | **not done** (section 8) | no |

Benchmarks at the end of the branch (criterion, point estimate): `replay/all` 6.46 ms (7.35 at the baseline), `kind/CancelOrder` 1.39 ms (1.65), `kind/PlaceOrder` 3.05 ms (2.95), `orderer/shreds_then_seal` 3.02 ms (5.46), `codec/encode` 570 µs (556), `codec/decode` 2.94 ms (2.98), `segment/seal` 69.5 ms (76.5), `segment/read` 6.84 ms (6.82), `decode/fixture_block` 8.26 µs (8.16, drift), `shred_parse` two_pass 2.56 ms (2.36) one_pass 1.48 ms (1.46). The full table is the criterion output of `cargo bench`; only the orderer, the cancel path and the decode move, as the A/B says.

## 6. The contracts label (Task 6)

`Reader` keeps each segment's contracts label. `History::state_ranges` uses only the segments labelled `risex_store::CONTRACTS_TAG`, drops an anchor that lies inside another label, and a `state_at` past the range into a foreign segment is an error naming the block and both labels (`crates/risex-history/tests/labels.rs`; the first two tests failed before). A log of one label gives the same ranges (the third test, and `history status` on `data/mainnet`).

## 7. Rulings and what was left

- Fixture: a log directory (anchor, one sealed segment, 7.6 MB: 4.3 + 1.3 + 2.0 for the end state) rather than the plan's two file names; the end state is stored as a snapshot and compared as a state, because a snapshot's bytes follow hash-map iteration order and a hash of them differed on every run.
- `FollowReport` and its drain timeout moved to `drive.rs` with the loop that builds them, not to `follow.rs`: otherwise `drive.rs` imports its own report from its caller.
- `Index::visit` and `disk_bytes` keep `&str`: they take seven table names and `Table` is the four that have a coverage. `IndexError::History` became the private error of the builder's inexact pass.
- The `view`, `alone` and `view_or_revert` copies are one `call_or_revert`; a reverted `view` now fails at once instead of after three retries.
- `Order::queued()` (14 callers, `const fn`) stays plain arithmetic; the stored-steps invariant is held by every writer. `claimable_steps` and `pending_steps` stay: the model tests pin them.
- `Version.reducer` stays: read by the test that ties the entry to the store tag, documented in `config/versions.toml`.
- The log writer asserts `queue > 0` (tokio's channel panicked on 0, and `sync_channel(0)` is a rendezvous that would drop nearly every block).
- A visible change: `ErrorRow.error` begins `<Event> (log <n>): `, in `errors.jsonl` and in a run's stop cause; `follow` no longer accepts the `--replay` and `--history-every` it ignored; the commands `tail`, `report`, `stats`, `import-book` are gone and each document that named one says so and names the tag `pre-cleanup`.
- Done after the first proof run: the twin snapshot writers are one `spawn_write` (`bb7795b`), and the four commands that read storage share one `ChainArgs` with a `load()` (`e68d531`).
- Deferred cuts of Task 4, left on purpose (about 350 lines, no correctness effect): the shared test fixtures (the `State::new(Contracts)` literals differ in their addresses from test to test, so sharing them means rewriting every address constant a test uses), the eight `run_*` wrappers (62 call sites in `tests/run.rs`), `RunReport` sharing a struct with `FollowReport` (flattening `FollowReport` would add `lead_ms_*` and `seal_digest_*` keys to the run's JSON; a common struct touches every field access in the drive loop and its tests), and the three keep-the-slowest inserts (each keys on another field). Each is a mechanical edit with a real chance of changing what a test checks; none is needed by plan 20.
- Not done in 5.4b: the clone of each block's first shred needs an equality over a shred (it holds a `HashMap`) reimplemented as a digest, for one clone per block.

## 8. Not covered

- **The link, measured at 18:50 (+07) on 2026-11-15 before a live run was started:** three `eth_blockNumber` calls to `https://rpc.risechain.com` took 0.57 to 0.78 s each, and one `eth_getBlockReceipts` of 38 KB came at 54 KB/s. That is a degraded hour (plans 15 and 17 saw the same), and a latency comparison made in it would decide nothing. Besides, the newest snapshot in `data/mainnet` (block 27,065,179) was 72,500 blocks behind the tip (27,137,677): about 20 hours at the chain's rate of one block a second, so a run needs a fresh `bootstrap` first, which at this speed takes far longer than its 15 to 17 minutes.
- **Task 5.8 (the thread hand-over)** was not implemented: the live runs below were made on a link that cannot decide it.
- **The live runs of Task 7,** made after a fresh `bootstrap` at block 27,138,310 (30,849 requests, 54 books, none failed; 16 minutes). Each run was `risex-indexer run --snapshot-every 600 --log <dir> --seconds 1320` from the same snapshot, the branch binary (`HEAD` before this section) at 19:23 and `main`'s binary as the control straight after it, 1,322 s each, on the link measured above (0.5 to 1.0 s per call):

| | branch | control (`main`) |
|---|---|---|
| exit code | 1 | 1 |
| blocks applied (caught up from receipts first) | 2,630 (1,327; 100 s) | 3,952 (3,647; 1,015 s) |
| sealed from shreds / from receipts | 14 / 2,616 | 8 / 3,944 |
| shreds that arrived after their block had sealed | 80,714 | 85,647 |
| reducer errors, pending errors, undecodable logs | 0, 0, 0 | 0, 0, 0 |
| rollbacks, stream gaps, fetch errors | 0, 1, 0 | 0, 1, 0 |
| pending state equal to the sealed state at the end | yes | yes |
| event log: written, dropped, failed | 2,630, 0, no | 3,952, 0, no |
| `shred_queue` p50 / p99 (µs) | 23 / 383 | 35 / 191 |
| `shred_handover` p50 / p99 / p99.9 (µs) | 12 / 351 / 3,496 | 17 / 143 / 338 |
| `shred_to_applied` p50 / p99 / p99.9 (µs) | 29 / 703 / 3,517 | 47 / 319 / 479 |
| `on_seal` p50 / p99 (µs) | 207 / 767 | 207 / 1,151 |

Neither run reached exit 0, and for the same reason: on this link the shreds come after the sealed receipts, so a block is sealed from receipts and a run that seals mostly from receipts is not ok (`a_run_sealed_mostly_from_receipts_is_not_ok`). That makes the "exit 0" criterion of the plan unmet, by the link and not by the change: the control, which is `main`, does the same. Everything that the run can check about correctness is clean on both: no error, no undecodable log, no rollback, pending equal to sealed, and the log writer (now on a std channel) took every block with no drop. The latency tables rest on 1.6 to 1.9 thousand shreds each, after very different catch-up phases (the control spent 1,015 of its 1,322 s catching up), and the branch's p99.9 is one 3.5 ms outlier in `shred_queue`, `shred_handover` and `shred_to_applied` together (their maxima are equal), so no reading of them is a finding. What they do allow: the branch's median shred to applied is not worse (29 against 47 µs), which is what the faster orderer should give. The comparison of the hand-over change, and a healthy-link run of both, remain to be made.
- The inexact marks, and the state engine over the older v0.1.29 range, are not exercised by any proof here (the data has one label).
- `cargo deny`, `cargo machete`, `typos` and the GitHub workflow: not run.
- The git commit-msg hook is not enabled in this checkout (`core.hooksPath` is shared with the other worktrees); each message was passed through `scripts/check-commits.sh` by hand. The owner enables it with `git config core.hooksPath .githooks`.

## 9. Reproduce

```bash
cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings
cargo bench -p risex-state --bench reduce        # and the other benches of section 1
risex-audit shadow --snapshot recordings/replay-26946853/start.snap --dir recordings/replay-26946853/blocks \
  --from 26946853 --to 26947852 --out-snapshot end.snap --out out
risex-audit diff-snapshots --out diff.jsonl end.snap <the same from main's binary>
```

## 10. The whole-branch review

A fresh read-only reviewer went through `main...HEAD` with the plan's review focus: nothing Critical, one Important, eight Minor. Fixed, each with a test that failed first where the behaviour is code: the `cargo deny` advisories the tree carries (bincode and paste unmaintained, crypto-bigint through alloy-signer; ignored with a reason each, after checking the three ids in the local advisory database); a tracked undecodable log could be evicted from the reducer's capped rows by a flood of untracked ones in the same block (the run now reads the block's logs again when the rows overflowed); a grid call that hangs used the whole 10 s (an attempt now takes a third); an anchor on the last block of another label was dropped; the commit check passed on a range git could not resolve, matched its banned phrases mid-text and in the hook's scissors diff; `typos.toml` excluded `docs/audit`; `--log-queue` is capped at 100,000 because the queue is allocated whole. Left: `risex_order::tx_logs` is only used by a test, and `Book::cancel_open` is `pub` but used only in its crate. The reviewer's orderer, `cancel_open`, checked-arithmetic, feature and removed-item checks found nothing.
