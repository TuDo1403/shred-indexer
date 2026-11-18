# Correctness fixes (convergence phase 1)

Plan: `docs/superpowers/plans/2026-11-17-risex-indexer-29-correctness.md`; spec: `docs/superpowers/specs/2026-11-17-convergence-design.md`
sections 3, 4 and 9. Each defect was a claim read from the code, so each task began with the test that shows it. Written 2026-11-18.
Machine: one Mac, shared with other sessions; the load before and after each timing is stated where one was taken.

## 1. A rebuilt shard is told the doubt: real, fixed

`Monitor::recover` rebuilt a shard that fell behind from `Publisher::republish`, which never sent the doubt. The test
(`monitor_shards.rs::a_shard_rebuilt_during_a_doubt_still_reports_it`) holds shard 0, overflows its queue, flushes one transaction with a
reducer error (shard 1 gets the doubt, shard 0 drops it), frees shard 0 and drives flushes until it is rebuilt. Before the fix the consumer's
last doubt line was `null` (left `Some(false)`, right `Some(true)`). Fix: `republish` takes the monitor's `suspect` and emits it before
the commit. A second test checks that a rollback after the rebuild ends the doubt for both shards and the units equal a fresh start's.
The first version of the test failed for another reason (both shards overflowed with a queue of 8 on a loaded machine): the unheld
shard is given 2 ms per transaction to drain. Lines added: 6 (the commit's trailer says 8). Open: nothing.

## 2. An untrusted state is not saved, and not called settled: real, fixed

Four new tests failed before the change, and three existing tests that asserted the old ruling failed with it. Under `--on-error
continue` a block with causes advanced `cleared`, the periodic and final snapshots were written, and the monitor was told "settled".
Now `Progress::condemned` is set at the first cause the run goes on past: `cleared` stands still, no periodic or final snapshot is written
from there (a snapshot of an earlier block stands), the sealed side logs one `warn!`, and the pending side tells the monitor `stopped(at)`
once. A run without a cause is unchanged (`a_continued_run_with_no_cause_writes_its_snapshots`). This reverses the ruling of
`docs/audit/2026-11-hot-loop-split.md` section 8 (the owner was told and did not object; the dated line is in that document).
Tests changed with it, none weakened beyond the reversal: `on_error_continue_records_and_goes_on` (no `out.snap` now), the two
`monitor.rs` pending-error tests (the doubt is not ended; renamed), the first `monitor_split.rs` test (renamed: never settled), and
`split.rs`/`split_thread.rs`, which read the state a run wrote and lost the incidental failing deposit in block START + 3. Lines
added: 41. Open: the JSON report does not say the run was condemned (the log line does).

## 3. One contracts commit for the ABI, the layout and the mirror: real, stopped and reported

The test (kept in the session notes, not committed, since it fails on this tree) fails: the ABI is from `63c114efe` and the others from
`17b73018d` (`v0.1.30`; an ancestor of `63c114efe` by five commits: the delist feature and two skills commits). The ABI was rebuilt at the tag
(archive of the tag, dependencies copied from the checkout, `forge build --offline --skip test --skip script`, the jq pipeline of
`scripts/sync-abi.sh` into a scratch directory): 137 events, byte-identical to 137 of the committed 143. Six committed events are not
in `src/` at the tag; they are declared in `script/legacy/` interfaces (legacy emergency guard and legacy Stork contracts):

| Event | Declared in (v0.1.30) |
|---|---|
| `EmergencyCleared(address,uint256)`, `EmergencyTriggered(address,address,uint256,bytes32,uint256)` | `script/legacy/ILegacyEmergencyWithdrawGuard.sol` |
| `SetMaxPriceAge(uint64)`, `SetOracle(uint16,bytes32,bytes32)`, `SetStork(address)`, `SetTokenOracle(address,bytes32)` | `script/legacy/ILegacyRISExStork.sol` (`SetMaxPriceAge` also in `ILegacyRISExFallbackOracle.sol`) |

None of them occurs in `fixtures/replay` (62,146 logs, counted by topic0); `docs/audit/2026-11-event-completeness.md` names none. No mainnet
rescan was made. Nothing was changed. The owner decides: keep the six (older deployments may emit them) and pin `SOURCE` to the tag with
`scripts/sync-abi.sh` taught the legacy interfaces through `EXTRA`, or drop them (a log of a legacy contract then stops decoding).

## 4. A sealed block must follow the one before it: real, fixed

There was no comparison at all (the test failed to compile: `Block::parent_hash` did not exist). `Block` gains `parent_hash:
Option<B256>`; a node's header gives it (a header without one is malformed), the event log and recorded envelopes do not (`None`,
unchecked as before). The sealed side compares it with the hash of the last block applied, which starts as the snapshot header's hash. A
block that differs ends the run whatever `--on-error` says: nothing of it is applied or logged, no snapshot is written for it, and the
cause names both hashes in the log line and in the recorded stop (`coverage.json`). Tests: a wrong parent in the middle, a wrong parent of the first block
after the snapshot, a chained run to its end, and the RPC header. The other tests' `Block` literals gained `parent_hash: None`.
Lines added: 28. Open: a source that gives `None` is not checked (the event-log and file sources).

## 5. Overflow checks in release: measured, left for the instruction gate

`overflow-checks = true` in `[profile.release]` (set by `--config` for the measurement, not committed). The instruction half of the gate
runs only on Linux in CI on a pushed branch, and nothing was pushed, so the decision the plan makes depend on it cannot be made here.
Measured locally, criterion, 12 interleaved rounds (order alternated), 1 s warm-up, 3 s of 20 samples each; load 2.3 when the builds
finished, 13.6 at the start of the timing and 6.5 at its end (other sessions were running):

| Case | off, median | on, median | on/off of medians | paired ratios, median (min to max) |
|---|---|---|---|---|
| `reduce` `replay/all` | 6.60 ms | 6.75 ms | 1.022 | 1.014 (0.969 to 1.079) |
| `monitor/1x/mark_median/total` | 41.9 us | 42.6 us | 1.015 | 1.001 (0.970 to 1.060) |
| `monitor/1x/one_account/total` | 709 ns | 705 ns | 0.995 | 0.997 (0.950 to 1.052) |
| `monitor/1x/full_pass` | 6.35 ms | 6.25 ms | 0.984 | 0.990 (0.914 to 1.097) |

The cost is inside the noise of this machine for every case, about +1 to +2 % for the reducer, which is the same size as the gate's
2 % floor, so CI could go either way on `reduce_all`. Allocations (`alloc-count`, both builds): eight of ten cases identical; `monitor_replay` (+9)
and `sweep` (-75) move, and those are the two the gate documents as inexact. The flag does not reach `U256` sums: ruint's `+`,
`-` are `wrapping_*` whatever the profile says (`ruint-1.18.0/src/add.rs:190`), so `totals.rs:171` and `account.rs:198` (`+=` on `U256`)
stay silent wraps with it on, and would need `checked_add`.

The sites the review named, by reading: `book.rs:130` (`size_steps - filled_steps`): an order enters with `filled < size`
(`book.rs:416`) and a cancel raises `filled` by at most `open <= queued` with a checked add (`book.rs:574`). `book.rs:385, 503, 691`
(`queued - claimable(..)`): `claimable` is `intervalOverlap(.., queued)`, at most `queued`. `settle.rs:158, 162` (`claimed += steps`,
`segment_offset += steps`): the walk takes at most `claimable - claimed` and `size - segment_offset` (a `checked_sub` at `settle.rs:76`),
and `book.rs:325-338` reports a state where either bound is broken. `risk.rs:134` (`bookless -= ..`): only the row replaced in `set` is
subtracted, and it was added when it was set. `totals.rs:171`, `account.rs:198`: `U256`, see above. None was changed.

Decision: left. Turning it on is one line (`overflow-checks = true`) to be made when CI's instruction gate allows it, per package
for `risex-state`, `risex-views` and `risex-order` if only those move; a panic it adds is a crash where a wrap is silent today, and
the sites above say it would take a broken invariant. The two `U256` sums are a separate small change if the owner wants them checked.
