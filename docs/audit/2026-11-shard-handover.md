# Shard hand-over: one queue message per flush (plan 26)

**Verdict: reverted.** The change was built, passed the equality runs at 0 differences, and cut the offline cost at two shards,
but live at two shards `shred_to_verdict` was higher, not lower, and the plan's target needed it lower. The code is in
git history (`1d7a5df`, `d97e79f`) and the revert is `c249f5f`.

## What was tried

1. A shard thread got the updates of a flush as one `ToShard::Updates` message instead of one message per update.
2. A shard thread with nothing pending at a flush's commit got no message (the wake filter), and an owed full set was retried
   every 100 ms without another transaction.

## Equality

Mainnet blocks 27,052,810 to 27,065,178 (2,673,107 transactions, 247 injected rollbacks): 1, 2 and 4 shards at batch 1, and 2 shards at
batch 32. **0 differences in all four.** `shard_messages` was 3,104,087 for 2,699,493 flushes at two shards (1.15 per flush, at
most one per shard), 4,168,368 at four, 179,238 for 90,321 flushes at batch 32.

## Offline (`publish_and_shard_us_per_tx`, no per-block full pass, loaded machine, load 5 to 9)

| Shards, batch | main | branch |
|---|---|---|
| 1, 3 (3 rounds) | 5.67 5.65 5.55 | 5.86 5.65 5.40 |
| 1, 32 (3 rounds) | 1.67 1.60 1.62 | 1.61 1.60 1.63 |
| 2, 1 (2 rounds) | 3.04 2.93 | 2.74 2.84 |
| 2, 3 | 1.87 1.87 | 1.83 1.83 |
| 2, 32 | 0.70 0.71 | 0.60 0.61 |

One shard: no change within the rounds' spread. Two shards: 3 to 14 % less. 15 interleaved `risex-audit shadow` replays: median
apply 95.5 ms on main (91.6 to 103.1) and 96.0 ms on the branch (90.0 to 105.1): no regression. The criterion `width` bench at one shard
differs by less than its own spread.

## Live (1,200 s, 5 processes at once, all exit 0, `states_equal` true, 0 rollbacks, 0 queue or shard overflows)

| Run | `shred_to_detected` p50 / p99 | `shred_to_verdict` p50 / p90 / p99 | verdict samples | `check` p50 |
|---|---|---|---|---|
| main, 2 shards | 51 / 415 | 71 / 223 / 575 | 416,526 | 0 |
| main, 2 shards (control) | 51 / 415 | 71 / 223 / 575 | 414,526 | 0 |
| branch, 2 shards | 51 / 415 | 95 / 287 / 703 | 189,663 | 14 |
| main, 4 shards | 63 / 511 | 79 / 223 / 639 | 837,012 | 0 |
| branch, 4 shards | 51 / 447 | 95 / 287 / 703 | 255,841 | 9 |

The control pair does not differ at the median or p99, so the 24 µs and 128 µs rises at two shards are outside the noise floor.
`shard_messages` per flush on the branch: 0.95 at two shards (205,824 for 216,847), 1.34 at four.

## Why the verdict is not comparable, and why it still decides

Main stamps one verdict per flush per shard, including a shard the flush gave nothing, whose check takes under 1 µs. The branch stamps
only shards that had updates. So the branch's population is the busy shards alone (190 k samples against 415 k), and its median moves
up even if each busy shard were no slower. The numbers cannot separate "slower" from "fewer fast samples". What they do show is that
`shred_to_detected` and `shred_to_applied` are unchanged and that no live figure the plan named got lower. The plan's rule was to revert
when the live numbers do not pay, and the revert is a new commit that is cheap to undo, so it is reverted.

## What would settle it

Stamp the verdict once per flush when the last shard that had updates has checked, on both binaries. That is the figure a consumer
waits for and it does not depend on how many idle shards report. Re-apply `1d7a5df` and `d97e79f` on top of that stamp and rerun the live
pair with the control.

## Not done, not verified

- `typos` is not installed here; the spelling check was not run.
- The offline and shadow figures were taken at load 5 to 9; the live runs at load 4 to 7. Another session's benchmark was not running.
- The branch's end snapshots were not checked with `risex-audit`; the live end check is `states_equal`.
- The live window had no rollbacks, so rollback behaviour is covered by the equality runs only (247 injected).
