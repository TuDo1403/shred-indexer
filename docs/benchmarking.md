# Benchmarking

Three kinds of measurement, each for what it can show. Wall-clock time on a shared CI runner drifts 5 to 15 % by the hour, so no
threshold on it can gate a merge; that is why the gate counts, and why live latency has a protocol of its own.

## 1. The criterion benches

`cargo bench -p <crate> --bench <name>` (drop `--no-run`; `cargo bench --workspace --no-run` only checks that they compile). Time per
pass, on the machine at hand, for looking at a change while working, not for deciding one.

| Bench | Measures | Input |
|---|---|---|
| `risex-state` `reduce` | `replay/all`, `replay/all_reporting`: the reducer per transaction; `kind/<event>`: the transactions that hold one event | `fixtures/replay` |
| `risex-risk` `monitor` | the publisher and a shard for mark moves, one tick, one account, a start and the full pass, at 1, 4 and 16 times the accounts | the replay's start state |
| `risex-risk` `risk`; `risex-views` `views` | one account's record and verdicts; the account and market views | the replay's start state |
| `risex-indexer` `width` | the monitor on 1, 2, 4 and 8 shards over 16 times the accounts | the replay's start state |
| `risex-watch` `watch` | `Watcher::commit` after a commit that touched one account, with 0, 100 and 1,000 accounts below zero in the shard (what `feed-watch` pays before it prints) | generated |
| `rise-source` `shred_parse` | one frame into a `Shred`, three ways: `two_pass`, `one_pass_no_state` (`stateChanges` skipped: the live parse) and `one_pass_raw` (its text kept) | `benches/frames/frames.jsonl` (200 frames) |
| `rise-source` `envelope` | `parse_envelope` of one recorded block (651 allocations and 124 us, from 8,331 and 337 us) | `fixtures/26708390.json` |
| `risex-abi` `decode` | decode per log | `fixtures/26708390.json` |
| `rise-log` `codec` | the log's record codec | generated |

## 2. The gate (CI, every pull request)

`crates/dev/risex-gate` holds eighteen cases (`crates/dev/risex-gate/DESIGN.md`), each a whole pass over a committed input, on the calling thread but `host_shred`, which runs six workers, risk's as a direct call and five on threads, and a consumer thread for each plugin (its allocations are not exact). Two
counters, run on the merge base and on the head in one job, with the state's hash seeds fixed (`--cfg gate_fixed_hash`):

- **Instructions** (`gungraun`, Valgrind, Linux only): immune to the load of the runner.
- **Allocations** (a counting allocator): exact, bar a few allocations in the cases that iterate a hash map.

`scripts/check-gate.sh` compares them (the rules and the numbers are in `docs/audit/2026-11-gates.md`; the numbers the convergence
measured its changes against are in `docs/audit/2026-11-converge-baseline.md`): instructions may not rise by more than the larger of
2 % and four times the measured spread of the case, allocations may not rise in an exact case, bytes by no more than 5 %. A deliberate cost is stated in a commit message of the pull request:

```
Perf-Accepted: reduce_all one more map lookup per transaction, for the exactness proof
```

The trailer lifts that case only, and the table of the job shows it as accepted. The `build` job holds two more checks that are not about
time: `scripts/check-loc.sh` (source lines may not rise without `Lines-Added: <n> <reason>`) and `scripts/check-move.sh`, run on each
commit that says `Move: yes`, against its parent (a move is only a move). Run the gate by hand with `scripts/gate-run.sh out.json` (instructions on Linux
only) and `scripts/check-gate.sh base.json head.json <base>..HEAD`.

What it does not gate: live latency (section 3), anything with a second thread (the allocation counts are per process, so only `host_shred` runs
more than one, and its allocations are not gated as exact), and, on macOS, the Valgrind half.

## 3. The live protocol (a quiet machine, by hand)

`scripts/live-compare.sh`, for any change that touches a thread boundary, a queue or I/O, or that claims a latency gain. The rules, and
why each is there:

1. **Four processes at once, from one fresh bootstrap (two, when the base needs its own)**: base twice, head twice. The two base runs are a control pair, the two head runs
   a second. They see the same stream at the same moment, so the hour, the link and the chain's activity are the same for all four. Two
   binaries run one after the other see different hours, and the recorded drift between hours is larger than most effects here.
2. **One binary twice as the control pair.** An effect is the head differing from the base by more than twice the larger of the two
   pairs' own differences, and by at least one histogram bucket (8 sub-buckets per power of two; from 8 us, a bucket is
   2^(floor(log2 v) - 3)). Noise has been taken for an effect before; the pair says how much noise there was.
3. **The same stamp for both.** A comparison is valid only if both binaries stamp a latency from the same instant, with the same
   number of samples per flush. A round once compared a stamp taken for every shard of every flush with one taken per flush that
   had updates: 415 k samples against 190 k, and the median of the first was diluted by shards that had nothing to check
   (`docs/audit/2026-11-shard-handover.md` section 2). Sample counts within 5 % of each other, in all four runs, are a condition of a valid
   round. The clock matters in the same way: moving the shred stream to the pending thread stamped `recv` when that thread read the socket, so the
   time a frame waited in the kernel's buffer was in no stage, and a lower figure could come from where the clock starts, not from less
   work (`docs/audit/2026-11-hot-loop-split.md` section 6). Take the first instant from the same place in both.
4. **Equal states.** Every run must exit 0 with `states_equal` true and no queue, shard, reducer or fetch error and no
   overflow: a run that lost work is faster for the wrong reason. Any other run makes the whole round invalid, and an invalid round counts
   for nothing.
5. **1,200 s per round, three rounds, the launch order rotated.** One window is one sample of the hour; three show whether the effect
   stays the same way round. The verdict per metric and percentile is a difference only when every valid round shows it in the same
   direction; otherwise "no difference shown".
6. **A quiet machine and link.** The first round refuses to start above a one-minute load of 3 or when one `eth_blockNumber` takes more than
   0.3 s; each later round waits for up to 30 minutes for both to fall (the four processes of the round before leave the load up), and
   refuses then (`--force` overrides both and records that it did, with the last figures). Check that no other benchmark is running (`pgrep -fl "shred-indexer|risex-audit"`)
   and say the load in the audit document.
7. **A claimed gain that does not show is reverted**, and the audit document keeps the numbers.

```bash
scripts/live-compare.sh --base ./main/shred-indexer --head ./target/release/shred-indexer \
  --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json \
  --ws "$WS" --rpc "$RPC" --archive "$ARCHIVE" --seconds 1200 --rounds 3 --out runs/compare
scripts/live-compare.sh --summarise runs/compare   # the table and verdict again
```

The metrics are `shred_to_applied`, `shred_to_detected`, `shred_to_verdict`, `publish` and `check`, each at p50, p90 and p99 in
microseconds, with the sample counts and the flushes of each run. The script's summary and validity logic has a `--self-test`, on canned
reports. Each run is started as `shred-indexer run --monitor --shards 2` with whatever follows `--` added.
