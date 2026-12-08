# Correctness fixes (convergence phase 1)

Plan: `docs/superpowers/plans/2026-11-17-risex-indexer-29-correctness.md` at `81f3780c`; spec: `docs/superpowers/specs/2026-11-17-convergence-design.md` at `81f3780c`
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

**2026-12-01, closed by convergence phase 3, round 14 (R14-A).** `report.json` holds `condemned` (the block and transaction of the first cause gone past), and a condemned run is not proved: its exit is not 0.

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

## 6. A dead shard, a dead consumer and a failed write are reported: real, fixed

Reading the code: `Fanout::send_to` took `TrySendError::Disconnected` for a full queue (`behind`), so a shard thread that ended
was retried at every seal for the rest of the run and its verdicts were gone; the consumer discarded every failed `writeln!` and flushed
once at the end; a panicked thread made `finish` return zero counts. The tests (a lock a thread panicked holding makes the shard or
consumer thread panic at its next message: the test locks `hold` and `shard_hold` that were there, with `expect` where they were
`lock()` dropped) failed to compile before the change (`dead`, `shards_dead`, `panicked`, `write_errors` did not exist). Now: a dead shard is
`shards_dead` (not an overflow or a reset), `Monitor::dead` names it, and the pending side ends the run with an error that names it
(`a_dead_shard_ends_the_run_with_an_error`, with a source that waits a real 50 ms so the thread is gone first); a closed consumer queue
is `consumer_gone`; a failed write or flush is `write_errors` (the first is logged at `error!`) and the consumer goes on, flushing after
each message (the consumer's unit tests: a failing writer is counted twice; one flush per message); `finish` counts a panicked thread;
`RunReport::ok` is false unless `MonitorReport::healthy`. Not done as the plan wrote it: `Monitor::dead` returns the shard
(`Option<usize>`), not a `bool`, since the error names it; and the read-only output file was replaced by a failing writer in a
unit test because `Monitor::start` creates its file. The unit tests are in `src/` and count: 161 lines added in all (the trailer of
the commit says 52 and an empty commit after it states the other 109). Open: `RunReport::ok` is not asserted false by a test (the
fields it reads are).

## 7. Stops and snapshots survive power loss; one writer: real, fixed, with rulings

The coverage tests failed (stops out of order, two for a block); the others failed to compile. `risex_store::write_atomic` is the one
write (file, sync, rename, directory sync; its steps are recorded in order by a unit test through a private function that reports each
step); the snapshot write and `write_whole` use it, which removed the copy in `risex-history`. `Coverage::load` sorts the stops and
rejects two for one block. `risex_store::FileLock` (an operating-system lock, `File::try_lock`) is taken for a run on `<log>/LOCK`
and `<out-snapshot>.lock` (before the log writer opens its segment: `RunPaths::lock`, called by `main`), and by `backfill` on
`<log>/backfill.lock`. Rulings against the plan: the lock is on a named file and not on a directory's `LOCK`, because
`docs/audit/2026-11-backfill.md` §9 runs a standing backfill beside the live writer on one log directory and a shared `LOCK` would
forbid it; `index` takes none, because `<log>/index` is a RocksDB store that refuses a second writer by its own `LOCK` (a test
shows it, and passes without a change); `risex-log` keeps its own `sync_dir`, since it does not depend on `risex-store`. Lines
added: 138. Open: the locks are tested as a type and for `RunPaths`; `main` calling them is not exercised by a test; nothing
tests a real power loss; `risex-audit` commands that write a data directory take no lock.

## 8. Damage in the middle of the open segment is not a torn tail: real, fixed

`OpenSegment::open` cut at the first record that was not whole. Now it scans every later byte for a start of a whole record (the length
read, hashed only where it fits and holds a block number; the bound is in the doc comment of `whole_record_after`) and fails with
`LogError::DamagedOpen { path, at, whole_after }`, cutting nothing, when one is found. A torn tail is cut as before, with a `warn!`.
Tests: a flipped byte in the second of five records (file unchanged); every truncation point of a three-record file reopens to the whole
records before it. They failed to compile first. Lines added: 43. Open: a segment whose damaged record is also the last is
cut as a torn tail, which it cannot be told from.

## 9. The sealed fetch is not starved, and a hurry ends a wait on the sealed side: real, fixed; live round not run

With 3,000 shreds queued and a sealed block ready, 3,000 shreds were taken before the seal (`follow.rs`); with the change 128 (the
fetch is a task on a one-thread runtime that tokio makes yield every 128 operations; the turn the fetch is given comes every
`FAIR_AFTER` = 64 shreds). A sealed side that takes nothing held the pending side past the stop and the hurry: the test timed out before
the change and now ends at the hurry, with the block it could not hand over reported unsealed (`first` and `last` are that block,
which is all the pending side knows). Cost on the shred path: a counter increment and a compare per shred, nothing allocated; the
allocation gate is unchanged. Lines added: 98. **The live round of `scripts/live-compare.sh` was not run**: see section 12.

## 10. The reasons are logged: real, fixed

`StreamItem::Disconnected` gains `reason` (connect error, a connect that did not come, subscribe, read error, the 5 s silence, a close),
with the URL's credentials and query replaced by `<hidden>`; a failed connect now reports a disconnection, which it did not.
`crates/risex-source/src/shred/stream.rs` is changed by additions only: 94 lines added, none removed. `drive` logs the reason at `warn`
and its 60 s line carries the monitor's counters and the sealed channel's depth through a closure (`Monitor::live`, atomics the shards and the
consumer count into beside their reports). The first reducer error of each pending block is logged at `warn`. Tests: a refused
port gives a reason that names the refusal without the token, user or password; the live counters follow the shards. Not asserted: the
log lines themselves (no log capture in the tree). Lines added: 181. Open: a connect that keeps failing logs one `warn` per
backoff (at most every 10 s).

## 11. Two invariants checked in release: real, fixed

`verdicts_from` summed the units it was given when they were fewer than the legs; `Publisher::time_moved` with a note outstanding published
the new time's rows before the noted account. Both failed in release, and the assertions still fire in a debug build (the tests expect
that: `should_panic` in debug, the handling checked in release). Fixed as the plan says. Lines added: 7 (the trailer says 6).

## 12. Proofs

Machine: one Mac shared with other sessions; the one-minute load is stated for each run. Nothing was pushed, so the CI half of the gate
did not run.

| Proof | Result |
|---|---|
| The monitor against the full pass, mainnet 27,052,810 to 27,065,178 (12,368 blocks, 2,673,107 transactions), `RISEX_MONITOR_ROLLBACKS=50`, batch 32, wake on, release, on a clone-on-write copy of `data/mainnet` | **0 differences** with 247 rollbacks at 1 shard (load 21.9 before, 8.4 after), 2 shards (8.4, 4.5) and 4 shards (4.5, 4.5); each about 100 s; no shard overflow |
| The monitor after every transaction on the replay fixture (`monitor_replay.rs`, in the workspace run) | passes |
| `risex-audit shadow` over `recordings/replay-26946853` (blocks 26,946,853 to 26,947,852, 238,778 transactions), head against `origin/main` (`07f5a72`) | `diff-snapshots`: 0 different (13,860 balances, 93,441 positions, 54 books, 2,210 gaps compared); the files differ in bytes because the state's hash maps serialise in a random order, as they do between two runs of one binary; load 4.3 before, 11.4 after |
| The gate's allocation half, head against `origin/main` | every case ok: allocations 0 % except `reduce_all` +0.01 %, `sweep` +0.27 % (inexact cases), bytes at most +0.57 % (`reduce_all`) and +0.23 % (`orderer`: `Block` is a field larger); instruction counts n/a (Linux CI) |
| `scripts/check-loc.sh origin/main` | exit 0: source lines +703, the trailers state 704 |
| `scripts/check-file-length.sh`, `scripts/check-move.sh --declared origin/main HEAD` | exit 0 (largest file `reduce.rs`, 1,230, untouched; `stream.rs` 766) |
| `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace` | clean; 998 pass |
| `scripts/check-commits.sh origin/main..HEAD` | **fails** on two subjects over 100 characters (see below) |

The workspace suite is 998 passed, 16 skipped at the last full run. `typos`, `cargo deny` and `cargo machete` are not installed here
and did not run.

Two commit subjects were over the limit (109 and 110 characters). The owner had them reworded before the branch was first pushed:
the seal fetch fix and the store durability fix now have shorter subjects, with the same trees.

The trailers: task 1's says 8 and its rise is 6; task 6's says 52 and a following empty commit states the other 109; task 11's says 6
and its rise is 7. The sum (704) is one more than the rise (703).

## 13. The whole-branch review

A fresh reviewer read the branch (13 commits at the time) against the plan's review focus. Two Important findings were fixed, each in its
own commit: a rollback after `--on-error continue` condemned the state restored pending from it and re-ended the doubt (the monitor is now told
again after each rollback; the test failed first), and a rebuilt shard's full set carried the outbox's stale doubt (the outbox now takes the shard's;
a unit test; the consumer-level test cannot see it, since one doubt is shared by all shards). A dead worker that was also behind was recounted at
each recover; fixed with the second, untested. Deferred minors, none fixed:

- `finish_monitor` does not tell a cause the run went on past if the last seal was the last item handled.
- `restore` (rollback hand-over) and a stop without a hurry still wait on a stuck sealed side; the hurry covers the seal hand-over only.
- `whole_record_after` accepts a "record" of eight chosen bytes and is about quadratic in a large torn tail.
- The first reducer error of a pending block is a `warn!` on the shred path (one log line, once per block with an error).
- The consumer flushes (a `write`, not an fsync) after each message, which makes overflows likelier in a burst; not measured.
- The 60 s status line is still starved by a never-idle stream.
- The split tests no longer compare a run with a sealed reducer error under `continue` with the reference follower.
- Several commits carry more than one concern by their subjects (the monitor reporting, the store, the loop fairness).
- `hide_secrets` does not cover a secret in the URL path; a fork stop is recorded at the block it was seen at.
