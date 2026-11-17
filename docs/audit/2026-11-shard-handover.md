# Shard hand-over: one queue message per flush (plan 26)

**Verdict: reverted, twice. The new stamp stays.** One queue message per shard per flush, with no message to a shard the flush
gave nothing, was built and passed equality at 0 differences. It cut the offline cost at two shards, but live it did not lower
`shred_to_verdict` on either stamp. The first round compared two stamps that cannot be compared (section 2). The second round
used the stamp of `f5a600f` for both binaries and the head was not lower (section 3).

| Commit | What |
|---|---|
| `1d7a5df`, `d97e79f` | the hand-over, round one |
| `c249f5f` | its revert |
| `f5a600f` | **kept**: `shred_to_verdict` is one sample per flush, at the last shard with updates; `check` counts only commits with updates |
| `29b8f73` | the hand-over again, on the new stamp |
| `bf6300e` | its revert |

## 1. What was tried

1. A shard thread got the updates of a flush as one `ToShard::Updates` message instead of one message per update.
2. A shard thread with nothing pending at a flush's commit got no message, and an owed full set was retried every 100 ms without
   another transaction.

## 2. Round one: the stamp was the problem

Equality over mainnet blocks 27,052,810 to 27,065,178 (2,673,107 transactions, 247 injected rollbacks): 0 differences at 1, 2
and 4 shards and at 2 shards with batch 32. Offline `publish_and_shard_us_per_tx`, loaded machine (load 5 to 9):

| Shards, batch | main | branch |
|---|---|---|
| 1, 3 (3 rounds) | 5.67 5.65 5.55 | 5.86 5.65 5.40 |
| 1, 32 (3 rounds) | 1.67 1.60 1.62 | 1.61 1.60 1.63 |
| 2, 1 (2 rounds) | 3.04 2.93 | 2.74 2.84 |
| 2, 3 | 1.87 1.87 | 1.83 1.83 |
| 2, 32 | 0.70 0.71 | 0.60 0.61 |

One shard is flat within the rounds' spread; two shards cost 3 to 14 % less. Fifteen interleaved `risex-indexer shadow` replays: median
apply 95.5 ms on main and 96.0 ms on the branch. Live, 1,200 s, at two shards, the branch's `shred_to_verdict` p50 / p99 was 95 / 703 us
against 71 / 575 us for `main` and 71 / 575 us for its control. That was not a comparison: `main` took a sample for every shard of every
flush, including a shard the flush gave nothing (check under 1 us), so its median was diluted (415 k samples against 190 k for the branch).
The result was inconclusive, and so were the two shard figures of plan 25.

## 3. Round two: the same stamp for both

The stamp: each shard notes, at a commit that had updates and came by a shred, the shred's arrival, the flush and when its delivery
ended. At the end of the run the flush's verdict is the latest end over the shards. A shard the flush gave nothing adds no sample and
delays none, and `check` counts the same commits. The cost is a 48 byte tuple per flush with updates, kept until the report is built (a
`shortcut:` comment in `runner.rs`). Tests: `a_verdict_waits_only_for_the_shards_that_had_updates` (two shards, the one the flush gave nothing is
held for 400 ms, the verdict is taken at once) and `a_verdict_is_the_slowest_shard_that_had_updates` (both touched, the held one sets it);
both failed on the old stamp with 6 samples for 3 flushes.

**Equality at the head**, as in round one: 0 differences at 1, 2, 4 shards and at 2 shards with batch 32 (`shard_messages` 3,104,087 for
2,699,493 flushes at two shards).

**Live**, 1,200 s, five processes at once from one fresh bootstrap (block 27,313,510); every run exited 0 with `states_equal` true and no
queue or shard overflow. Load average: 2.0 at the start (the bootstrap had just finished), 6.0 mid-run and 5.0 at the end, which includes
the five processes themselves. No other session's benchmark was running (`quiet after 0 s`). `p50 / p90 / p99` in microseconds:

| Run | `shred_to_detected` | `publish` | `check` | `shred_to_verdict` | verdict samples |
|---|---|---|---|---|---|
| stamp only, 2 shards (A) | 79 / 191 / 479 | 19 / 71 / 159 | 21 / 63 / 143 | **159** / 351 / **831** | 152,604 |
| stamp only, 2 shards (B, control) | 79 / 191 / 511 | 19 / 71 / 159 | 21 / 63 / 143 | **159** / 351 / **895** | 155,170 |
| head, 2 shards | 79 / 191 / 511 | 19 / 71 / 159 | 21 / 71 / 143 | **175** / 351 / **895** | 150,017 |
| stamp only, 4 shards | 87 / 207 / 511 | 25 / 79 / 175 | 11 / 55 / 119 | 159 / 351 / 831 | 150,564 |
| head, 4 shards | 79 / 207 / 511 | 21 / 71 / 159 | 11 / 59 / 119 | 175 / 383 / 831 | 156,077 |

The sample counts are now about equal, as they should be. `shard_messages` per flush on the head: 0.93 at two shards (202,420 for
217,672), 1.32 at four.

**Decision by the plan's targets.** At two shards the control pair differs by 0 us at the median and 64 us at p99. Kept needed the head
lower at the median than the stamp-only binary by more than that, and not higher at p99 beyond it. The head is 16 us higher at the median
and level at p99 (895 against 831 and 895). The target is not met, so the hand-over is reverted; at four shards the head is not lower
either. Round one's 24 us rise was partly the stamp; here the same comparison gives 16 us.

Why it did not pay: `shred_to_detected` and `publish` are the same, so the hand-over costs nothing at the publisher, and the shard's check
is the same. What the single message saves (one wake per update) is offline CPU, which is under 1 us per transaction at one flush per
transaction. What it adds is a wait: the shard now gets its updates only at the commit, not as they are published, so its work starts
later by what the publisher still has to do after the first update.

## 4. The corrected two shard figure of plan 25

On one sample per flush, two shards, live today: `shred_to_verdict` p50 / p90 / p99 = 159 / 351 / 831 and 159 / 351 / 895 us, not
55 / 159 / 1,535 us; `check` p50 21 us, not 0. Machine and hour differ from plan 25's run (`shred_to_detected` p50 was 39 to 51 us then and 79 us
now), so the comparison with plan 25's before and after is not like for like; the one shard figures there were not measured again (about
6 % of flushes give a shard nothing in the equality fixture).

## 5. Not done, not verified

- `typos` is not installed here; the spelling check was not run.
- The one shard live figures were not measured on the new stamp.
- The offline and shadow figures of round one were taken at load 5 to 9; the live runs of round two at the loads above.
- The end snapshots were not checked with `risex-audit`; the live end check is `states_equal`.
- The live windows had one rollback (stamp only, run A) and none otherwise; rollback behaviour is covered by the 247 injected ones in the equality runs.
- The explanation in section 3 of why the hand-over did not pay is reasoning from the figures, not a profile.
