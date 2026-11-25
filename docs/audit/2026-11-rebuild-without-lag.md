# The replay pass no longer holds up the event index (plan 41)

Plan 40 made the replay pass of the index builder 15 to 18 times slower (234 to 545 blocks a second), so a full rebuild takes about
1 hour per 1,000,000 blocks. During it, newly sealed segments got no event index, and the builder ignored `stop`. After each 1,000-block
batch the replay now lists the sealed segments by name, runs the event pass over any new ones with its state kept in memory, reports
progress (the `shred_indexer_index_covered_block` gauge of `serve` moves), and returns if `stop` is set.

## 1. The copy

`data/lag-work`, built from plan 40's copy (`data/state-work` of that worktree, which was not written): the 69 sealed segments as hard
links, `open.rxl`, `anchors/` and `snapshots/` copied, no `index/`. Blocks 26,996,811 to 27,065,797; the replay ranges are plan 40's:
27,032,811 to 27,052,809 (19,999 blocks) and 27,052,811 to 27,065,178 (12,368 blocks), three state ranges, anchors at 27,032,810,
27,052,810 and 27,065,179.

## 2. Same answers, same speed

`shred-indexer index --log data/lag-work --once`, release build, no `index` directory:

| | plan 40 | this build |
|---|---|---|
| `inexact_blocks` | 32,367 | 32,367 |
| `changes` | 6,238,273 | **6,238,273** |
| `change_bytes` | | 993,009,408 |
| `inexact` marks | 0 | 0 |
| `risex-audit index history --samples 10000 --seed 1` | 0 different | 8,551 compared, 1,449 fell back, **0 different** |

The machine was busy (load average 7 to 23, other sessions building), so the absolute rates of plan 40 (545 and 234 blocks a second,
36.7 s and 52.8 s) could not be repeated. Plan 40's own binary (`target/release/shred-indexer` of its worktree) was run on an identical
second copy, `data/lag-base`, alternating with this build, each on a fresh `index` (seconds of the two replays):

| run | this build | plan 40's binary |
|---|---|---|
| 1 | 40.0 / 59.5 | 39.8 / 58.8 |
| 2 | 39.8 / 58.0 | 41.8 / 59.4 |
| 3 | 51.8 / 67.0 | 41.8 / 64.8 |
| best | 39.8 s (502 a second) / 58.0 s (213 a second) | 39.8 s (502) / 58.8 s (210) |

Two earlier runs under heavier load (load average 13 to 20): this build 53.9 / 79.4 s, plan 40's binary 121.6 / 70.9 s. Against the
same binary in the same minutes the speed is unchanged. Against plan 40's recorded 545 and 234 it is about 8 % lower on this machine
on this day, which the baseline binary shows too; it is not a measurement of a regression and not of a pass. The per-batch cost this
plan adds is one `read_dir` of 69 names and a call that reads the store's coverage.

## 3. The lag, live

`shred-indexer index --log data/lag-work --idle 5` as a standing builder on a fresh `index`, with the 5 newest sealed segments moved to
`data/lag-held`. Once the event pass had indexed the other 64, the held segments were linked back one at a time, 20 s apart (the replay
of the three ranges lasted about 140 s here, so 30 s apart would have left some for after it). Seconds from the link to the line
`the replay pass gave way to newly sealed segments`, which is when the segment's event index is written:

| segment | linked (UTC) | event index written | lag | where the replay was |
|---|---|---|---|---|
| 27,060,811-27,061,810 | 08:09:29.58 | 08:09:32.59 | 3.0 s | range 1, batch 1 |
| 27,061,811-27,062,810 | 08:09:49.63 | 08:09:52.16 | 2.5 s | range 1, batch 9 |
| 27,062,811-27,063,810 | 08:10:09.69 | 08:10:11.17 | 1.5 s | range 1, batch 19 |
| 27,063,811-27,064,793 | 08:10:29.76 | 08:10:36.84 | 7.1 s | range 2 (the state range of the anchor 27,052,810) |
| 27,064,794-27,065,179 | 08:10:49.80 | 08:10:58.02 | 8.2 s | in the idle wait of 5 s, then range 3 |

The first three took one batch each (1.5 to 3 s). The fourth waited 7.1 s: range 2's batches are slower (234 blocks a second is 4.3 s a
batch on a quiet machine) and the machine was loaded; the log does not show the batch times, so a lag of about two batches is not
explained further. The fifth was sealed between two passes, so it waited for the next pass (idle 5 s) and then for a batch.
Before this plan every one of them would have waited for the end of the rebuild: 140 s here, an hour per 1,000,000 blocks on a long log.
The replay's own range is unchanged, so the blocks of the held segments were replayed by the next pass (`inex` reached 27,064,793 in the
third replay; the second pass of the standing builder covered the rest).

`inex` of the three state ranges ended as in a one-shot build: 31,982 blocks replayed in this run (the held ones' replay was left to
the pass that followed), no marks.

SIGTERM during a replay (12 s into the first range, fresh `index`): the builder returned its report and exited with code 0 **4.5 s**
later, against `BUILDER_STOP` of 10 s. Before this plan it would have run to the end of the range.

## 4. Not measured

- The cost of `sealed_names` on production's directory of about 20,000 segments: a `read_dir` of the names, sorted, every 1,000
  replayed blocks. 69 names cost nothing visible.
- A rebuild of a production-sized log (hours): the replay was measured on 32,000 blocks.
- The catch-up of a segment that is damaged: pinned by `crates/risex-index/tests/damaged.rs` for the event pass, not by a new test.

## 5. Reproduce

```
cargo build --release --bins -p risex-indexer -p risex-audit
mkdir -p data/lag-work/segments
for f in <plan 40's data/state-work>/segments/*; do ln "$f" data/lag-work/segments/; done
cp <plan 40's data/state-work>/open.rxl data/lag-work/ && cp -R <plan 40's data/state-work>/{anchors,snapshots} data/lag-work/
RUST_LOG=info target/release/shred-indexer index --log data/lag-work --once
target/release/risex-audit index history --log data/lag-work --samples 10000 --seed 1
# the lag: move the 5 newest segments to data/lag-held, run `index --log data/lag-work --idle 5`, link them back 20 s apart,
# read the `gave way to newly sealed segments` lines; kill -TERM during a replay and time the exit
```
