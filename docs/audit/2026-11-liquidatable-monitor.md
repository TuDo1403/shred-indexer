# The liquidatable monitor (plan 20)

Results of `docs/superpowers/plans/2026-11-15-risex-indexer-20-liquidatable-monitor.md` at `81f3780c`, design
`docs/superpowers/specs/2026-11-15-liquidatable-monitor-design.md` at `81f3780c`. Branch `tudo/monitor-7bc227`, from `main` at `9967e64`
(main has since gained three CI-only commits). Nothing is pushed or merged. Chain: RISE mainnet (4153), contracts v0.1.30.

What exists: the reducer reports the accounts and markets a transaction touched (`State::report_touched`, `take_touched_into`);
`risex-views` has risk records and a market table (`risk.rs`), a `Publisher` (`publish.rs`), a `Shard` (`shard.rs`) and the
wake-up thresholds of step C (`wake.rs`); `risex-indexer run --monitor [--shards N] [--monitor-queue N] [--monitor-out F]
[--monitor-no-wake]` runs it on the pending state, with a bounded queue to a consumer that logs one JSON line per change.

## 1. The touched lists and what they cost the reducer

Filled where the fields are written (one setter for positions, balances, gaps, the isolated-unknown set, the book's mutators,
`oracle_mut`, `begin_block`), not per event kind. A take reports exactly the makers whose queued steps lie in the steps it claims.
Not encoded, not compared, cloned as off. A rollback copy keeps reporting on only through `State::restore_from`, which the
indexer's `Reducer::clone_from` uses.

| Check | Result |
|---|---|
| End snapshot of `risex-audit shadow` over the 1,000 recorded blocks, `diff-snapshots` against `main`'s | 0 different, after Task 1 and at the end |
| 15 interleaved replays, median `apply_micros_total`, reporting off, after Task 1 | main 107,719 us, branch 107,470 us (-0.2 %) |
| The same at the end of the branch (min to max) | main 109,627 (106,606 to 114,982), branch 104,107 (102,259 to 108,732): -5 %, the owner index makes `has_resting` cheaper in the reducer; run while two live runs were on the machine |
| criterion `reduce` `replay/all`, 6 interleaved rounds, medians | main 6.718 ms, branch reporting off 6.748 ms (+0.45 %), reporting on and drained per transaction 6.873 ms (+1.9 % over off; the first version, which allocated a list per transaction, was +7.7 %) |
| `STATE_REVISION`, `SCHEMA_VERSION` | not changed |

No path was found where state the fold reads changes without a report: the equality proofs of section 5 compare after every
transaction (fixture) and every block (log) and found 0 differences.

## 2. Records

`record(state, user)` gathers a leg through the same function the view uses (`account::gather`); `verdicts(record, table)`
joins it with the market rows through `risex_state::margin`. A record holds `active` (the full pass lists the account) and
each leg's margin mode (an unknown Isolated leg is still a unit), which the plan's interface lacked.

On the fixture's state (13,860 accounts, 3,041 with a leg), 1,000 accounts with a leg (2.15 legs each): `record` 1.60 us
each against the 1 us target (0.40 us finding the active markets: 54 position lookups and 54 owner lookups; 0.51 us the
check for pending fills of each leg; 0.7 us the rest), `verdicts` 0.45 us, `account_view` 2.5 us (31 us before the index of
a book's orders by owner and the pruned projection of pending fills). Equal to the view for every account at both ends of the
fixture, with the largest market's mark at -20, -10, -5 and +10 % (units changed verdict), and with fills pending. On
mainnet blocks the monitor's time per transaction is dominated by folding the touched accounts: see section 5.

## 3. Step B, shards, width

One shard called directly, publisher and shard included; the fixture's state, and copies with 4 and 16 times the accounts (a
copy has the positions, collateral, gaps and resting orders of an account, not its pending fills). The mark of the market with
the most holders, 5 % down and back. Full pass = `sweep` + `unhealthy`.

| | 1x (13,860) | 4x (55,440) | 16x (221,760) |
|---|---|---|---|
| Full pass | 6.62 ms | 34.1 ms | 172 ms |
| Step B, mark of the largest market | 637 us | 2.71 ms | 12.6 ms |
| Step B, median market | 112 us | 433 us | 1.72 ms |
| Step B, smallest market | 53 us | 195 us | 762 us |
| Step B, every market in one transaction | 1.54 ms | 6.80 ms | 30.0 ms |
| Start (one pass, one thread) | 20.4 ms | 98 ms | 458 ms |
| One transaction touching one account (two legs) | 1.08 us | 1.09 us | 1.15 us |
| What the loop pays for a mark move | 5.5 us | 6.3 us | 9.7 us |

The loop's share is about 5 us, not the 2 us of the design: 3.9 us of it is the 54 market rows compared because a feed names no
market. Width, 16x state, time until every shard has finished / what the loop paid:

| | 1 direct | 2 threads | 4 threads | 8 threads |
|---|---|---|---|---|
| Largest market | 12.5 ms / 12.6 ms | 6.32 ms / 13.5 us | 3.21 ms / 14.7 us | 2.36 ms / 38.9 us |
| Every market | 30.7 ms / 30.4 ms | 15.3 ms / 17.4 us | 7.68 ms / 38.8 us | 6.63 ms / 719 us |

Time falls close to in proportion up to 4 threads. Crossover against one shard called directly: a thread costs the loop 13 to
40 us and the hand-over about 10 to 25 us, so threads win when a mark move costs the direct shard more than about 50 us: two
threads give 56 + 20 = 76 us against 112 us for the median market at 1x; the smallest market at 1x (53 us direct) is the
break-even; at 16x every case measured is faster on two threads, and the loop pays 13 us instead of 12.6 ms. Not measured:
the hand-over of one update on an idle shard.

## 4. Step C

Thresholds inside the shard (`wake.rs`; the soundness argument is in its module doc): per exposed market the unit's balance
minus margin moves by at most `d * sens / 1e18 + 2` for a mark move `d`; allowed move = `(slack - 2 * legs) * 1e18 / (legs * sens)`;
a running total of absolute moves per market. Only a mark that moved with nothing else of its row changed is a price move;
everything else checks every holder as in step B. Total time, one shard, step B then step C:

| | 1x | 4x | 16x |
|---|---|---|---|
| Mark of the largest market (5 % and back) | 635 -> 437 us | 2.84 -> 1.90 ms | 10.5 -> 7.38 ms |
| Median market | 110 -> 51 us | 433 -> 200 us | 1.66 ms -> 729 us |
| Smallest market | 51.5 -> 13.7 us | 189 -> 39.9 us | 731 -> 147 us |
| Every market, 5 % | 1.51 -> 1.62 ms (slower) | 6.00 -> 7.12 ms | 26.1 -> 28.2 ms |
| A tick of 0.02 % in the largest market | 619 -> 9.9 us | 2.69 ms -> 25.9 us | 10.58 ms -> 87 us |
| Units checked per tick | 1,121 -> 3.75 | 4,484 -> 15 | 17,936 -> 60 |

**Kept, and the default** (`--monitor-no-wake` turns it off): on the sequence of small moves it is faster at 1x and at 16x, and
it equals step B everywhere compared. It is about 7 % slower only when every market's mark moves by 5 % at once. It does not
meet "under twice the 1x figure" at 16x: the units near the line grow with the accounts.

Equal to step B and to the verdicts after every update on 1,500 random populations of 1 to 8 accounts with 1 to 6 legs, random
factors and a walk of 40 steps with marks that go up and back and disappear (in the suite) and on 20,000 of 60 steps (release,
`--ignored`). The 2 units of rounding per market is a bound I proved but could not make a test fail without: not the property
tests and not a walk of a position of one raw unit.

> Superseded in part by `docs/audit/2026-11-monitor-loop-cost.md`: the 47 us a transaction of section 5 and the live latency of
> section 6 are now 2.0 us amortized with a batch of 32 in the replay; live shred-to-applied is still 191 us at the median
> with `--monitor` (a live shred carries about 1.5 transactions, so batching saves little).

## 5. Equality on mainnet data

The log is `data/mainnet` (a clone-on-write copy; the original is never written): state ranges 27,032,810 to 27,052,809 and
27,052,810 to 27,065,178. `bin/risex-indexer/tests/monitor_log.rs` (ignored, reads `RISEX_MONITOR_LOG`) starts from the range's
anchor state, applies every block with the monitor on, and compares the monitor's units with a full pass of the same state after
every block; marks of the largest market are pushed to 95, 90, 80, 110 and 100 % and then every market to 90, 70 and 100 %.

| Run | Blocks | Transactions | Differences |
|---|---|---|---|
| Range 2, 1 shard, thresholds | 12,368 | 2,673,107 | 0 |
| Range 2, 4 shards, thresholds | 12,368 | 2,673,107 | 0 |
| Range 1, 1 shard, thresholds | 19,999 | 2,006,693 | 0 |
| Range 2, 1 shard, step B | 12,368 | 2,673,107 | 0 |

Range 2 with thresholds: 2,534,402 records published, 948,662 market rows, 2,712,582 units checked, 10,854 changes (with the pushes), most users touched by one transaction 58, most units checked by one transaction 1,456 (3,355 in step B), 2,328 distinct
units unhealthy at some point of the pushes. The replay fixture: after every transaction of its 13,023, and after each of 9 pushes
(13,032 comparisons), 1 and 4 shards, steps B and C, 0 differences, 2,449 distinct units unhealthy at some push (release, 190 to 200
s each). These ran before the review fix of section 8, which concerns rollbacks and was tested separately; no rollback occurs
in them.

Cost on mainnet blocks (range 2, one direct shard, thresholds): the reducer 0.78 us per transaction; publishing and the shard
47 us at the median per transaction, 191 us at the 99th percentile, 1.4 ms at the 99.9th, 8 ms at the maximum. This is more than
the fixture suggests: the profile puts about half of it in `record` for the touched accounts, mostly the walk over the book's
pending fills that every touched account makes again (review finding 3, not fixed), and the division in the notionals of accounts
with many orders. 215 transactions a block leave the loop at about 10 ms a block.

## 6. Live

Link measured before: `eth_blockNumber` 0.48 to 0.88 s a call; one `eth_getBlockReceipts` of 886 KB at 0.9 MB/s: a degraded
link, as in the last three plans. Fresh `bootstrap` at block 27,151,380 (54 books, none failed, 27,258 requests, 1,043 s), then
two runs from the same snapshot at the same time for 1,200 s: this branch with `--monitor`, and `main`'s binary as the control.

| | monitor | control (`main`) |
|---|---|---|
| Blocks applied (from the snapshot) | 3,514 (2,981 caught up) | 3,512 (2,753) |
| Sealed from shreds / from receipts | 32 / 3,482 | 65 / 3,447 |
| Reducer errors, pending errors, undecodable, rollbacks | 0, 0, 0, 0 | 0, 0, 0, 0 |
| Pending equal to sealed at the end | yes | yes |
| Shred to applied p50 / p99 / p99.9 (us) | 351 / 4,095 / 7,167 | 15 / 175 / 415 |
| Shred queue p50 / p99 (us) | 175 / 4,095 | 13 / 143 |
| Transactions applied, `on_tx` p50 / p99 (us) | 637,302, 47 / 207 | 636,895, 0 / 12 |

Neither run is `ok()` (exit 1): on this link the shreds arrive after the sealed receipts and most blocks seal from receipts, which
`main` does as well. **The latency comparison decides nothing about the link, but it does show the monitor's own cost:** each
transaction costs the loop its 43 us at the median of `detect` (p99 191 us, p99.9 703 us, max 50 ms), which is added to
`on_tx`, so a burst of shreds queues behind it (shred queue p50 175 us against 13 us). Monitor counters: 490,733 records, 213,064
market rows, 516,653 units checked, 16 changes in 13 messages, 1 full set, queue overflows 0, rollbacks republished 0, suspect
periods 0, most users touched by one transaction 36; `shred_to_detected` p50 351 us, p99 4,095 us (7,584 shreds). At the end the
shard held 0 units and a full pass of the end snapshot (block 27,154,894) finds 0: equal, though a set of 0 is a weak check.

## 7. Against the keeper

The scratch benchmark `detect-bench` exists; it was not run again (it builds against the main checkout's crates and must be used
read-only). Its recorded figures, quoted as they are: the keeper's full detection per price change, medians, 1.2 ms at 1x, 5.0 ms
at 4x, 19.5 ms at 16x (1.17 to 1.36 ms at 1x in its two runs), the indexer's own full pass 16.4 to 18.0 ms at 1x then. Its 1x state
is block 26,946,852 of the fixture: 13,860 accounts with a balance in the indexer's count, 25,100 owners in the keeper's.

| Per mark move of the largest market | 1x | 4x | 16x |
|---|---|---|---|
| Keeper, full detection (recorded) | 1.2 ms | 5.0 ms | 19.5 ms |
| This work, step B, one shard (5 % and back) | 0.64 ms | 2.84 ms | 10.5 ms |
| This work, step C, one shard (5 % and back) | 0.44 ms | 1.90 ms | 7.4 ms |
| This work, step C, a tick of 0.02 % | 9.9 us | 25.9 us | 87 us |
| This work, step B on 2 / 4 threads, 16x | | | 6.3 / 3.2 ms |
| The indexer's full pass now | 6.6 ms | 34 ms | 172 ms |

What each figure leaves out. The keeper's is detection over its own state, once per price change, and leaves out keeping that
state current from the chain and the work of acting. Mine is the time from "a pending transaction was applied and its touched
lists were taken" to "the shard's verdicts are current", and leaves out the reducer's own 0.8 us, the delivery to a consumer
(a queue push) and the keeper's acting; it includes the fold of every touched account. The price changes are not the same: the
keeper's were the largest market by open interest notional, mine the one with the most holders, moved 5 % down and back
(a tick is 0.02 %). The 4x and 16x states are made differently (mine copy accounts with their orders but not their pending
fills). The mainnet figure of section 5 (47 us per transaction, 191 us at the 99th percentile) is the cost of every transaction,
not of a price change, and has no counterpart in the keeper's number. The full pass is faster than the keeper's benchmark found
(16 to 18 ms) because of the order index, which was not planned as a gain.

## 8. The whole-branch review and what it fixed

A fresh reviewer read the branch (nothing run). Fixed, each with a test: **Critical**, a seal cleared the set of what pending
had published while pending was already in later blocks, so a rollback of a later block left a shard on a withdrawal the
sealed block did not hold (test `a_seal_leaves_what_pending_published_for_later_blocks_to_a_rollback` failed first); **Important**,
step C's heaps grew by an entry per check without bound (compaction; a test that holds 5,001 entries without it). Not fixed, by
ruling: **Important**, each touched account re-walks its book's pending fills (a redesign of `record`; the figures are above).
Deferred minors are in the final report of the run.

## 9. Not covered

- The live comparison decides nothing about latency (degraded link); the live run's equality at its end is a set of 0 units.
- Rollbacks and pending errors are proven in tests (`monitor.rs`, `monitor_shards.rs`) and by one live run each, not in the long
  mainnet equality runs, and the review fix was made after those runs.
- Shards on other machines, the keeper's integration, an undo log (see the plan's "Not in this plan").
- `Publisher::start` folds on one thread (the plan says scoped threads): 458 ms at 16x.
- A market whose book is dropped and comes back (only `risex-audit` re-adds books).

## 10. Reproduce

```bash
cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings
cargo test --release -p risex-views --test monitor_replay -- --ignored      # every transaction of the fixture
cargo test --release -p risex-views --test wake -- --ignored                # 20,000 random populations
RISEX_MONITOR_LOG=<copy of data/mainnet> RISEX_MONITOR_FROM=27052810 RISEX_MONITOR_TO=27065178 RISEX_MONITOR_PERTURB=1500 \
  cargo test --release -p risex-indexer --test monitor_log -- --ignored --nocapture
cargo bench -p risex-views --bench monitor; cargo bench -p risex-views --bench risk; cargo bench -p risex-indexer --bench width
risex-indexer run --config config/mainnet.toml --snapshot s.snap --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com \
  --seconds 1200 --out-snapshot e.snap --out run --monitor --monitor-out changes.jsonl
```
