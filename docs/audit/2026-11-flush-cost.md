# The monitor's flush cost (plan 25)

Results of `docs/superpowers/plans/2026-11-17-risex-indexer-25-flush-cost.md` at `81f3780c`. Branch `tudo/flush-cost-77bfda`, from `main` at
`defc17b` (merged as `4ee71a8`). Nothing is pushed or merged. Chain: RISE mainnet, contracts v0.1.30. Offline figures are from a
clone-on-write copy of `data/mainnet`, range 2 (state 27,052,810, blocks 27,052,811 to 27,065,178: 12,368 blocks, 2,673,107
transactions), one direct shard, harness `bin/risex-indexer/tests/monitor_log.rs` (release, no per-block full pass, `RISEX_MONITOR_BATCH`
as said). Commits: Task 1 `dc79fac`, Task 2 `da998f0`, Task 3 `13a4997`.

## 1. Before the cuts (Task 1: stage times and a verdict stamped at the shard)

`MonitorReport` now has `publish` (the loop's time in `Publisher::flush` with the hand-over, a direct shard's check taken out),
`check` (one shard's commit with its delivery, per commit and shard), `shred_to_verdict` (from the shred's arrival to the end of that
delivery, taken where the commit runs: the loop for a direct shard, the worker thread otherwise) and `market_rows_compared`.
`shred_to_detected` keeps its meaning (it ends at the publisher when shards are on threads). **Kept**: it is the instrument for the rest.

Offline, at `dc79fac` (the instruments only):

| Batch | Mean per transaction | `publish` p50 / p99 | `check` p50 / p99 | Rows compared | Rows published | Rechecks |
|---|---|---|---|---|---|---|
| 32 (89,497 flushes) | 1.99 us | 17 / 43 us | 35 / 79 us | 5,489,262 | 655,596 | 703,729 |
| 3 (895,156 flushes) | 9.46 us | 9 / 21 us | 17 / 43 us | 47,782,588 | 845,084 | 1,756,715 |

Live, fresh `risex-audit bootstrap` at block 27,296,315 (57 books, none failed, 32,508 requests, 1,037 s), then four processes at the
same time for 1,200 s (`run --monitor --shards 1|2`, batch 32), the Task 1 binary and the head each with 1 and 2 shards. Exit codes
0, 0, 0, 0; 0 reducer errors, 0 pending errors, 0 rollbacks, 0 stream gaps, `states_equal` true in all four; about 2,316 blocks each
(1,137 from receipts while catching up), 224,000 to 227,000 shred transactions, 232,000 to 234,000 flushes.

## 2. Task 2: a feed write reports its markets

`Oracle::markets_of` (a scan of the 54 markets' two feed ids), `State::feed_event`, `seed_feed`, `market_oracle_event` and
`seed_market_oracle` touch the markets of a written feed, and no reducer arm sets `Touched::oracle` any more (it stays for the block's
time moving and for `State::oracle_mut`). `flush` sorts and dedups the markets it noted. The replay test now also asserts every
market's published row equals `market_row` of the state after every checked transaction and every push.

| Offline | Before | After | |
|---|---|---|---|
| Batch 32: rows compared | 5,489,262 (53.9 a flush that is not a time move) | 2,550,332 (21.0) | published 655,596 = 655,596 |
| Batch 3: rows compared | 47,782,588 (52.6) | 3,942,668 (3.7) | published 845,084 = 845,084 |
| Batch 32: `publish` p50 / p99 | 17 / 43 us | 15 / 43 us | |
| Batch 3: `publish` p50 / p99 | 9 / 21 us | 5 / 15 us | |
| Batch 3: mean per transaction | 9.46 us | 8.03 us | |

The 54 comparisons remain at each block's time move (12,368 x 54 = 667,872 of the compared rows). **Kept**: every flush compares the
markets written and no more, the published rows are identical to the row, and `publish` is lower. At batch 32 the cut of the loop is
small (1.99 to 1.95 us a transaction) because a flush of 30 transactions amortizes the 54 comparisons already; at the live batch of
1 to 3 it is the larger part.

## 3. Task 3: the shard keeps each leg's contribution

`risk::leg_unit` and `verdicts_from` split `verdicts` (still the only arithmetic; `verdicts` calls both). The shard keeps
`(version of the market row, LegUnit)` per leg and recomputes a leg only when its `Leg` differs from the kept one or its market's row
was set since.

| Offline | Task 2 | Task 3 | |
|---|---|---|---|
| Batch 32: mean per transaction | 1.95 us | 1.64 us | |
| Batch 32: `check` p50 / p99 | 35 / 87 us | 23 / 71 us | |
| Batch 3: mean per transaction | 8.03 us | 5.59 us | |
| Batch 3: `check` p50 / p99 | 17 / 43 us | 8 / 27 us | |
| Leg computes (rechecks) | | 3,282,058 (703,729) at 32; 4,347,952 (1,756,715) at 3 | |

Legs computed per recheck, from a throwaway counter (not kept): median 1 at batch 1 (2,163,828 of 2,712,582 rechecks compute one)
and at batch 3, **2 at batch 32** (228,026 compute one, 107,635 two, 45,541 fifteen or more): a batch lets several legs of an account
change before it is rechecked. The plan's target of 1 at the median holds for the batches the live loop has (1.4 to 3), not at 32.
**Kept**: `check` is lower at every batch and p99 too.

## 4. Proof

The monitor against the full pass after every block, range 2, 247 rollbacks (`RISEX_MONITOR_ROLLBACKS=50`; the plan's
`RISEX_ALTER_EVERY` is the hot-loop harness's), at the head: 1 shard, 2 shards, 4 shards, and 2 shards with batch 32: **0
differences** each; again with 8 pushes of marks (`RISEX_MONITOR_PERTURB=1500`, 2,328 distinct units unhealthy at a push), 1 shard
and 2 shards with batch 32: 0 differences. `monitor_replay`, `monitor_batch` and `wake` with `--ignored` (release): pass. `risex-audit
shadow` over `recordings/replay-26946853` (1,000 blocks): `diff-snapshots` against `main`'s binary at `defc17b`: `"different": {}`
(93,441 positions, 13,860 balances, 25,100 registry entries compared).

Speed of the reducer (reporting off): `risex-audit shadow`, 15 interleaved runs of each, order alternated, `apply_micros_total`: `main`
104,822 us median (min 98,130), head 105,161 us (min 97,688): +0.3 % at the median, -0.5 % min to min, inside the spread of one
binary. Criterion `reduce` `replay/all`, 40 interleaved rounds under a machine load average of 10 to 15 from other sessions (the
absolute times moved between 6.6 and 17 ms): the upper quartile of rounds `main` 9.824 ms, head 9.858 ms (+0.3 %), medians 10.062
and 10.092 ms (+0.3 %); two rounds on a quiet machine read `main` 6.628 / 6.559 ms and head 6.644 / 6.849 ms. No slowdown is shown,
and none is explained, so no `sample` profile was taken; the noise of the machine is wider than the effect looked for.

## 5. Live

| p50 / p90 / p99, us | 1 shard, Task 1 | 1 shard, head | 2 shards, Task 1 | 2 shards, head |
|---|---|---|---|---|
| `shred_to_applied` | 71 / 239 / 1,151 | 55 / 159 / 703 | 51 / 159 / 831 | 39 / 111 / 703 |
| `shred_to_detected` | 71 / 223 / 1,151 | 55 / 159 / 703 | 51 / 143 / 831 | 39 / 111 / 703 |
| `shred_to_verdict` | 71 / 223 / 1,151 | **55 / 159 / 703** | 71 / 207 / 1,791 | **55 / 159 / 1,535** |
| `publish` | 13 / 51 / 175 | 9 / 39 / 127 | 15 / 51 / 175 | 9 / 35 / 119 |
| `check` | 13 / 51 / 143 | 8 / 29 / 87 | 0 / 29 / 111 | 0 / 19 / 63 |
| Rows compared | 8,667,135 | 621,642 | 8,670,156 | 621,877 |
| Rows published | 121,656 | 121,403 | 121,574 | 121,500 |
| Leg computes (rechecks) | | 532,845 (214,761) | | 533,482 (215,259) |

![Shred to verdict before and after, live](../img/shred-to-verdict.png)

(`check` p50 0 is below a microsecond; with two shards it counts both shards' commits.) The four processes ran at the same time on
the same link and stream, so what they differ by is the code and the scheduler. The head is lower at the median in `shred_to_verdict`
(71 to 55 us with one shard, 71 to 55 us with two) and at p99 (1,151 to 703 and 1,791 to 1,535 us). With one shard `shred_to_verdict`
equals `shred_to_detected` here because live flushes hold about one transaction (234,214 flushes for 226,793): `shred_to_verdict` is one
sample per flush per shard, stamped with the oldest shred of the flush, so at a larger batch it has fewer samples than
`shred_to_detected`, and the handover below is exact only at batches near 1. It is also taken when the consumer's queue dropped the message. There was no separate control pair, so what two runs of one binary differ by is not
measured here; the Task 1 and head runs also differ at `shred_to_applied`, which the cuts only touch through the direct shard.

**The handover** (`shred_to_verdict` minus `shred_to_detected` minus `check`, with two shards, p50): 71 - 51 - 0 = about 20 us at Task 1,
55 - 39 - 0 = about 16 us at the head; at p99 it is the larger part (1,791 - 831 - 111 and 1,535 - 703 - 63: 800 us or more, but a
difference of percentiles is not the percentile of a difference). It is as large as the whole `publish` (9 to 15 us) and larger than
the shard's check: one queue message per update and a thread wake per shard are the cost now. **That decides the next plan**: one
message per shard per flush (the updates of a flush in one `Vec`) is the next cut.

> **Note, 2026-11-17: the two shard `shred_to_verdict` and `check` figures below are superseded.** Until the stamp of
> `f5a600f`, `shred_to_verdict` took a sample for every shard of every flush, including a shard the flush gave nothing,
> whose check took under a microsecond, and `check` counted that commit too. The medians of two or more shards were
> diluted by those samples (the 55 us median and the 0 us `check` median). On a stamp of one sample per flush, at its
> last shard with updates, the same two shard live run of today gives `shred_to_verdict` p50 / p90 / p99 of 159 / 351 /
> 831 us and 159 / 351 / 895 us (two runs of one binary) and `check` p50 of 21 us. The one shard figures counted a sample
> for a flush that gave the shard nothing as well, about 6 % of the flushes of the equality fixture; they were not
> measured again. See `2026-11-shard-handover.md`.

## 6. Verdicts

| Task | Verdict | Numbers |
|---|---|---|
| 1. Stage times, verdict stamp | kept | the instrument; shows `shred_to_detected` stopped at the publisher |
| 2. Feed to markets | kept | rows compared 47.8 M to 3.9 M (batch 3), live 8.67 M to 0.62 M; published rows identical; `publish` p50 9 to 5 us (offline, batch 3), 13 to 9 us live |
| 3. Kept legs | kept | `check` p50 17 to 8 us (batch 3), live 13 to 8 us (one shard); legs per recheck median 1 at batch 1 and 3, 2 at 32 |

Targets: rows compared at most the markets written, met; legs per recheck 1 at the median, met at batch 1 and 3, not at 32 (2);
`publish` and `check` lower offline, met; live `shred_to_verdict` lower at the median and at p99 for both shard counts, met (no
control pair, see section 5).

## 7. Not done, not verified

- `typos` is not installed here and nothing was installed: the spelling check was not run.
- No pair of runs of one binary, so the live noise floor is not measured; the live comparison is one set of four processes.
- The criterion figures were taken on a loaded machine; the 15 interleaved replays were also (load average about 5).
- The live end check is `states_equal` and a monitor holding 2 changes; `risex-audit` was not run on the end snapshots of the live runs.
- `Publisher::start` is one thread; one message per shard per flush was tried and reverted, see `2026-11-shard-handover.md`.

## Reproduce

```bash
RISEX_MONITOR_LOG=<copy of data/mainnet> RISEX_MONITOR_FROM=27052810 RISEX_MONITOR_TO=27065178 RISEX_MONITOR_NOCHECK=1 \
  RISEX_MONITOR_BATCH=32 target/release/deps/monitor_log-<hash> --ignored --nocapture the_monitor_equals
# equality: drop NOCHECK, add RISEX_MONITOR_ROLLBACKS=50 RISEX_MONITOR_SHARDS=2 [RISEX_MONITOR_PERTURB=1500]
risex-audit bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json \
  --rpc https://archive.rpc.risechain.com --block <block> --out boot.snap
risex-indexer run --config config/mainnet.toml --snapshot boot.snap --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com \
  --seconds 1200 --out-snapshot e.snap --out run --on-error continue --monitor --shards 2
```
