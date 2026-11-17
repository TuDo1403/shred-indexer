# Detector benchmark: this indexer, `risex-liquidator` and the Go liquidation service

Liquidation detection of three programs on one mainnet population, on one machine, 2026-11-17. The harness is
[`benches/detectors/`](../../benches/detectors/README.md).

## 1. What was found

- **The three flag exactly the same units.** 75 pairwise comparisons per run, in two runs, none differs: not a
  unit, not a closeout flag (§4). No difference to explain.
- **For a price transaction that names every market, this indexer's incremental path is far ahead** (§5 a):
  71 µs (step B) and 6.8 µs (step C) against 1.19 ms (liquidator) and 5.8 ms (Go) at 1x accounts, 975 µs and
  8.4 µs against 21.4 ms and 105 ms at 16x. Step B is 17 to 22 times the liquidator's speed and 82 to 107 times
  Go's; step C 176 to 2,500 times and 860 to 12,000 times. The recorded transaction moves the computed mark of
  one market, held by 64 legs and orders at 1x; the other two programs are told a price changed and check
  everyone.
- **That advantage shrinks when the move is real.** The largest market down 5 %: step B 0.68 ms and step C
  0.40 ms against the liquidator's 1.20 ms at 1x, 12.0 ms and 7.5 ms against 22.9 ms at 16x (§5 a2). Step B
  is 1.8 to 1.9 times faster than the liquidator there and step C about 3 times, not 100.
- **Results that do not favour this indexer.** Its full pass (`sweep`) is 3.5 to 4.9 times *slower* than the
  liquidator's (6.1 ms against 1.23 ms at 1x, 77 ms against 22 ms at 16x) and only 7 to 20 % faster than the
  Go service's (b). The liquidator's per-account check is faster (0.30 µs against 0.71 µs; 0.71 µs is `account_view`, the
  whole margin view, not the monitor's recheck). Applying the transaction costs more here (13.7 µs against
  2.4 µs and 5.2 µs), though the reducer does far more (§5 d).
- **The Go service is the slowest at detection (a, a2, b) and per account (c)**: 4.9 to 5.4 times the
  liquidator on the recorded transaction and 4.2 to 5.3 times on the full pass, before its three `eth_call`s
  per candidate, which no offline run covers. It is the fastest at applying a deposit (e).
- **The liquidator's cost is about what it was** at its latest commit: full detection 1.23 / 5.00 / 21.98 ms at
  1x / 4x / 16x, against 1.2 / 5.0 / 19.5 ms at `c299fbe` on 2026-11-15 (13 % more at 16x, from another run
  on another load).

## 2. What was measured

| | Commit | Entry points |
|---|---|---|
| This indexer | `f563825`, the base of this branch; the harness commit changes no crate | `Publisher::note_tx`, `Publisher::flush`, `Shard::apply` (with `Update::Commit`), step B (`Shard::new`) and step C (`Shard::with_wake(true)`); `risex_views::sweep` and `unhealthy` |
| `risex-liquidator` | `345f7307bc9362a80fe7e78de6d7709a8f2f98b1` (`origin/main`, fetched 2026-11-17, exported with `git archive`) | `evaluate` of `src/components/health_monitor.rs` (copied: it is private), over clones of the two watch values; `PriceWorld::update`; `AccountWorld::apply` |
| `risex-app-backend` (Go) | `a0889cc6ba51cec3d2e29d0e7d1a1b0e557837b4` (`origin/master`, fetched 2026-11-17, exported the same way) | `DetectUnhealthyCrossAccounts` and `DetectUnhealthyIsolatedPositions` in `services/liquidation/margin_checker.go`, with the managers the service builds (`PortfolioManager`, `OrderManager`, `MarkPriceManager`, `MarketConfigManager`, `GapReplayManager`), filled through `ApplySnapshot` and `Seed` |

Machine: Apple M4 Max, 14 cores, 36 GiB, macOS (Darwin 27.2.0), Rust 1.96 release builds (the indexer's
profile: thin LTO, one codegen unit, mimalloc), Go 1.27.4 (`go.mod` asks for 1.26.4), the Go side compiled with
`go test -c`.

Load: not idle. The one-minute load average was 5.3 at the start of the run reported below and 5.8 at its end
(14 cores). What was running: the macOS window server and a browser, the desktop app, and another session's
live `risex-indexer` follow (about 8 % of one core). No build or benchmark ran beside the measurements.

Five full runs were made while building the harness; the last two are the same code. The tables are the
first of those two. Between the two, medians differ by 7 % at the median; entries above 1 ms by up to 16 %
(Go's 16x detection 105 ms against 121 ms, the sweep 77 ms against 88 ms) and sub-microsecond entries by up to
30 % (the machine's clock ticks every 42 ns). The order of the programs does not change in any row of a, a2, b.

## 3. Method

**Population.** The replay fixture's state at block 26,946,852, brought to just before block 26,946,853
transaction 52 (`0x589ef31e…b7a1`, 56 logs: 54 `OracleData` and two `PerpsPremiumEmaUpdated`), the first
transaction after the snapshot whose logs are all price events. It was exported once to JSON lines (markets,
accounts, legs, resting orders, gaps, marks, funding, and the transaction's oracle samples) and read by the
liquidator's loader and by the Go benchmark. 4x and 16x copy every account that holds a position under new
user ids with its positions, collateral and gaps, but not its resting orders or pending fills: the earlier
two-way harness's replication. This indexer's programs run on the state the files were written from, the
same snapshot through the same copying function; the counts in §4 show that the populations hold the same
things.

**Interleaving.** Each timed measurement is 200 rounds after 10 dropped; every round runs each program once,
and the program that goes first rotates. State a program changes is put back between rounds, outside its
timer. The Go program is timed inside its own process around the call (the pipe to the harness is outside
every timer); the Go heap is collected after each reset, outside the timer, so that the previous round's
allocation is not charged to the call. (c) is timed one program after the other, 1,000 accounts each.

**What each timed path is.**

| | This indexer | Liquidator | Go |
|---|---|---|---|
| a | the transaction is applied to the state (not timed here), then `note_tx`, `flush`, the shard's updates and its commit: step B rechecks the holders of every market whose row changed; step C rechecks the accounts whose threshold the move crossed | what the health monitor does on a price change: clone both watch values, then `evaluate` over every account | what `runPriceDrivenDetection` calls: both detection functions with the transaction's market ids |
| b | `unhealthy(&sweep(state))` | the same as a: its only path | both functions with `nil` market ids, as the 15 s cycle |
| c | `account_view` | `health::cross` and each isolated leg | `evaluateCrossMarginHealth` and the isolated function on one portfolio, with its orders and gaps fetched as the loop does |
| d | `State::apply_tx` of the 56 logs | decode each oracle log, update the price world, publish one clone (its price indexer batches) | `MarkPriceManager.OnTransaction` |
| e | one balance change, then `note_tx`, `flush`, commit | `AccountWorld::apply` of a `DepositedCollateral` | `PortfolioManager.OnTransaction` of a `Deposit` |

## 4. Counts and agreement

What each program holds (the Go benchmark's `counts`, the liquidator's worlds, the indexer's views):

| | 1x | 4x | 16x |
|---|---|---|---|
| Population: registered accounts / with a view / with a leg | 25,100 / 13,860 / 3,041 | 34,076 / 22,836 / 12,017 | 69,980 / 58,740 / 47,921 |
| Population: legs / resting orders / markets | 6,017 / 4,336 / 54 | 23,684 / 4,336 / 54 | 94,352 / 4,336 / 54 |
| Liquidator: accounts with collateral / legs / orders / owners | 3,041 / 6,017 / 4,336 / 25,100 | 12,017 / 23,684 / 4,336 / 34,076 | 47,921 / 94,352 / 4,336 / 69,980 |
| Go: portfolios / cross accounts / non-empty legs / isolated / orders | 13,860 / 2,424 / 5,889 / 986 / 4,336 | 22,836 / 9,696 / 23,556 / 3,944 / 4,336 | 58,740 / 38,784 / 94,224 / 15,776 / 4,336 |
| This indexer: accounts with a view / legs in the views | 13,860 / 6,017 | 22,836 / 23,684 | 58,740 / 94,352 |

The differences in these counts are counting rules, not missing inputs. The liquidator holds the accounts that
have a leg (3,041) and sweeps only those; this indexer and the Go service hold every account with a balance
(13,860), the Go service as portfolios it walks on every pass. Go counts 128 fewer legs (5,889 against
6,017, at every scale) because it counts non-empty positions, and 128 legs are active only through a resting
order, with size 0. Go's 2,424 cross accounts are those with a non-zero cross position.

Flagged units after the recorded transaction: **0 in all three, at all scales.** The transaction moves one
market's computed mark by a little, so the check cannot rest on it. The same comparison was made after the
largest market's mark (market 1) was set to 95, 90, 80 and 110 % of its value, identically in all three
programs, from the state before the transaction:

| | -5 % | -10 % | -20 % | +10 % |
|---|---|---|---|---|
| 1x, units flagged | 101 | 207 | 361 | 46 |
| 4x | 404 | 828 | 1,444 | 181 |
| 16x | 1,616 | 3,312 | 5,776 | 721 |

At every row the full pass, step B, step C, the liquidator and the Go service flag the same set of units
(users and, for isolated positions, markets), with the same closeout flag (this indexer's `Closeout`, the
liquidator's `Verdict::Closeout`, Go's `ActionADL`). That is 5 comparisons for the recorded transaction and
20 for the four moves at each scale: 75 per run, in two runs, with no unit flagged by one and not another. The
1x counts are the earlier two-way harness's.

So there is **no difference between the three flagged sets to report, and nothing was tuned**. What the
agreement does not show:

- All three read the same exported inputs. An input that one program lacks in production is not tested: the Go
  service tracks one USDC balance (`handleDeposit` adds USDC alone) where this indexer sums every token's value
  in USDC, and the export gave Go that sum.
- Marks come from different sources: the liquidator and Go take the `markPrice` of an `OracleData` log; this
  indexer computes the median of the impact bid, impact ask and feed. After the recorded transaction they are
  equal in all 54 markets; that is one transaction.
- The recorded transaction flags nothing, and the scenarios move one market.

## 5. Timings

All figures from the first of two identical final runs, in `benches/detectors/README.md`'s terms: min / median
/ p99 over 200 rounds (1,000 accounts for c).

The recorded transaction's 56 logs name **all 54 markets** (every oracle transaction does) and move the
computed mark of one: market 30, held by 64 legs and resting orders at 1x, 127 at 4x, 379 at 16x. That is why
the liquidator and the Go service, which are told "a price changed" and check what they are told, do a full
pass for it, and why this indexer does not.

**a. Detection after the recorded price transaction**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, step B | 59.8 µs / 70.8 µs / 83.7 µs | 218.8 µs / 258.5 µs / 307.9 µs | 884.5 µs / 974.5 µs / 1.08 ms |
| this indexer, step C | 4.4 µs / 6.8 µs / 10.0 µs | 4.6 µs / 8.2 µs / 12.5 µs | 5.5 µs / 8.4 µs / 12.2 µs |
| liquidator | 1.12 ms / 1.19 ms / 1.32 ms | 4.61 ms / 5.00 ms / 5.67 ms | 19.78 ms / 21.39 ms / 22.51 ms |
| go | 5.48 ms / 5.83 ms / 7.66 ms | 22.97 ms / 26.94 ms / 33.07 ms | 99.59 ms / 104.60 ms / 114.09 ms |

**a2. The largest market's mark down 5 %**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, step B | 612.4 µs / 676.1 µs / 791.0 µs | 2.49 ms / 2.89 ms / 3.33 ms | 11.21 ms / 12.04 ms / 13.64 ms |
| this indexer, step C | 326.8 µs / 399.3 µs / 527.7 µs | 1.48 ms / 1.75 ms / 2.17 ms | 6.06 ms / 7.47 ms / 10.72 ms |
| liquidator | 1.11 ms / 1.20 ms / 1.37 ms | 4.55 ms / 5.13 ms / 6.03 ms | 21.27 ms / 22.90 ms / 26.05 ms |
| go | 2.99 ms / 3.25 ms / 4.13 ms | 10.16 ms / 12.14 ms / 14.00 ms | 45.30 ms / 49.36 ms / 55.96 ms |

**b. A full pass over every account**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, sweep | 5.54 ms / 6.08 ms / 8.31 ms | 16.96 ms / 18.80 ms / 21.11 ms | 71.01 ms / 77.24 ms / 92.68 ms |
| liquidator | 1.14 ms / 1.23 ms / 1.55 ms | 4.76 ms / 5.00 ms / 5.43 ms | 20.92 ms / 21.98 ms / 26.73 ms |
| go | 5.15 ms / 6.50 ms / 8.08 ms | 20.46 ms / 22.93 ms / 25.69 ms | 86.18 ms / 93.00 ms / 116.17 ms |

**c. One account (per-account median of 5, 1,000 accounts)**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, account_view | 583 ns / 709 ns / 5.8 µs | 625 ns / 750 ns / 5.5 µs | 584 ns / 750 ns / 4.8 µs |
| liquidator, health::cross | 210 ns / 295 ns / 1.5 µs | 229 ns / 326 ns / 1.5 µs | 339 ns / 394 ns / 1.4 µs |
| go, evaluate*Health | 4.4 µs / 6.0 µs / 20.0 µs | 4.5 µs / 5.8 µs / 17.5 µs | 4.7 µs / 6.3 µs / 17.1 µs |

**d. Applying the price transaction**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, reducer | 8.0 µs / 13.7 µs / 22.4 µs | 8.4 µs / 17.2 µs / 26.3 µs | 9.9 µs / 17.4 µs / 22.3 µs |
| liquidator, price indexer | 1.8 µs / 2.4 µs / 4.8 µs | 2.0 µs / 3.0 µs / 3.9 µs | 2.0 µs / 3.0 µs / 3.8 µs |
| go, mark price manager | 4.0 µs / 5.2 µs / 10.5 µs | 4.4 µs / 6.2 µs / 13.8 µs | 5.0 µs / 6.5 µs / 13.2 µs |

**e. One deposit, no price move**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, step B | 749 ns / 833 ns / 1.0 µs | 791 ns / 875 ns / 1.0 µs | 791 ns / 834 ns / 958 ns |
| this indexer, step C | 874 ns / 959 ns / 1.2 µs | 916 ns / 1.0 µs / 1.2 µs | 917 ns / 1.0 µs / 2.9 µs |
| liquidator, apply only | 417 ns / 750 ns / 5.3 µs | 666 ns / 959 ns / 2.3 µs | 708 ns / 1.1 µs / 2.4 µs |
| go, portfolio manager | 166 ns / 458 ns / 1.2 µs | 166 ns / 417 ns / 1.9 µs | 208 ns / 417 ns / 1.0 µs |


Reading them:

- **a.** Step C wakes accounts whose slack the move used up: none here, so 7 to 8 µs at every scale, the
  cost of noting, publishing the market row and committing. Step B rechecks every holder of the changed
  market and grows 14 times from 1x to 16x (the market's legs and orders grow 6 times, and the accounts 16). The
  liquidator and the Go service grow 18 times, with the accounts.
- **a2.** A 5 % move of the largest market wakes many accounts and the incremental advantage mostly goes: step
  B is 1.8 to 1.9 times ahead of the liquidator, step C about 3. Go's detection for one market is
  faster than its full pass (3.3 ms against 6.5 ms at 1x) because it skips accounts without a position there,
  but it still walks every portfolio.
- **b.** The full pass is the case this indexer does not optimise and the liquidator does: its `sweep` builds a
  whole `AccountView` (every margin number, for the API), the liquidator's `evaluate` a leaner health fold over
  an order-exposure index it keeps current. This indexer's own pass is 4 to 5 times slower. It was not profiled
  here.
- **c.** The liquidator's check is the cheapest; Go's is 20 times that (not profiled). This indexer's row is
  `account_view`; the monitor's own recheck of a unit is not a separate entry point.
- **d.** Not comparable in breadth: the reducer applies all 56 logs and every state change they carry; the
  liquidator's price indexer and Go's mark manager only store marks. Per transaction, the other two programs
  also spend what they spend keeping their own state current from the chain, which is not measured here.
- **e.** Step B and step C, an account change, leave a current verdict for the account in 0.8 to 1 µs. The
  liquidator's apply (0.75 to 1.1 µs) marks the account's collateral stale; its dirty checker reads the account
  from the chain at the next 1/16 s tick and `aggregate3`, which is not run here. The Go service's apply
  (0.4 µs) leaves **nothing** until the next trigger: an `OracleData` transaction, or the 15 s timer; an
  account change alone does not trigger a check.

## 6. What an offline benchmark leaves out

**The Go service.** For each candidate it returns, `processUnhealthyAccounts` filters by cooldown, vault and a
Redis check per account (`shouldSkipLiquidation`), then verifies with **three sequential `eth_call`s**
(`GetTotalTokenBalanceInUSDC`, `GetCrossMarginBalance`, `GetTotalCrossMaintenanceMargin`), `MaxConcurrentChecks`
at a time, before building and sending anything; none of that is timed. Its `runDetectionCycle` also runs the
full pass on a timer (`CheckInterval`, 15 s by default) whether or not a price moved, so it pays (b) every 15 s
on top of (a) per oracle transaction. Its input is `eth_subscribe logs` after an `eth_getLogs` catch-up, and
every transaction passes through its chain-event managers (portfolio, order, gap replay, order book, account
registry): that per-transaction cost is not measured, only the mark manager's part (d). The detection runs on one
goroutine of a busy process; GC and other goroutines compete with it, and the benchmark's heap is collected
beforehand.

**The liquidator.** Its WebSocket log subscription, the `watch` channel and the `spawn_blocking` hop around
`evaluate` are not timed; its price indexer batches the logs it has and publishes once, so there is one
evaluation per batch, not per log. The `warn!` log line it writes for each underwater account is left out of
the copy of `evaluate` (nothing is underwater after the recorded transaction; in the scenarios it costs a line
per flagged account). The dirty checker's `aggregate3` reads at `pending` every 1/16 s, and its executor, are
not run.

**This indexer.** Shred stream latency and ordering, the pending thread's loop, the reducer (timed in d, not in
a), the queue push to consumers and the sealed side are not in the monitor timings. One shard is measured;
a shard per core would divide step B by the number of cores (`2026-11-liquidatable-monitor.md` §3).

**All three.** Building, signing and sending a liquidation or an ADL, and the RLP, are outside every figure;
so is stream latency, which for each program is the network and its own queues. Detection is not a
liquidation.

**The measurement.** One snapshot (block 26,946,852) and one recorded transaction; 4x and 16x are copies, which
have no orders and no pending fills, so a real 16x population would differ in what it holds. The machine was
shared (§2). (c) is not interleaved. The Go heap is collected between rounds, which favours Go slightly. The
margin arithmetic of the three was not re-verified against the contracts here; their agreement is with each
other.

## 7. Reproduce

The README of [`benches/detectors/`](../../benches/detectors/README.md) has the commands: export the liquidator
at the commit to measure into `external/`, export the Go backend into a directory of your own and copy
`go/detector_bench_test.go` into `services/liquidation/`, then `cargo build --release`, `detector-bench export`
and `detector-bench run`. About three minutes at 200 rounds. The raw output of the two final runs is not
committed; the tables above are the first.
