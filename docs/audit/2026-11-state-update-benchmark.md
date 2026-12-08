# State-update benchmark: this indexer, `risex-liquidator` and the Go liquidation service

How each of three programs keeps its copy of chain state current, on the same recorded mainnet transactions, and
what each holds afterwards. The harness was `benches/state-update/`, since removed: the last commit whose tree matches it is `c694077c` (it needed the
liquidator's export, which the tree never held, so no tree builds it here); `git show c694077c:benches/state-update/README.md`
reads it. Liquidation
detection, measured earlier the same day on the same population, is the secondary section (§9).

## 1. What was found

**Correction.** An earlier version of this document (commit `5af13ec`) reported that the liquidator and the Go managers
ended in different states from this indexer's, and that the liquidator was the fastest to update. Both came from defects in
this harness, found by bisecting the differences to their first transaction
([`2026-11-state-drift-of-the-other-two.md`](2026-11-state-drift-of-the-other-two.md)): the programs were given a dummy
perps-manager address, so each dropped every `PlaceOrder` and `CancelOrder`, and the Go start state had four faults. With
those fixed, nothing differs and the timings below replace the old ones.

- **Cost.** The 100 recorded blocks (13,023 transactions) take, per round, 7.3 ms in this indexer, 23.1 ms in the liquidator and
  152 ms in the Go managers: 1.78, 0.56 and 0.085 million transactions a second on one core at the median round. **This
  indexer is 3.2 times quicker than the liquidator and 21 times quicker than the Go managers.** Mainnet ran about 430
  transactions a second in the last live run, so the headroom is about 4,100, 1,300 and 200 times.
- **By kind** (median per transaction, §5): an order placed or cancelled (90 % of the transactions) 0.38 µs here, 1.6 µs
  liquidator, 10.2 µs Go; a fill 1.0, 2.2 and 14.3 µs. **An oracle price update is the exception: 7.5 µs here, 2.8 µs in the
  liquidator and 9.5 µs in Go**, because this indexer recomputes the mark from the oracle inputs and the others store the mark
  the log carries. A deposit, a withdrawal or an account setting costs the liquidator about 50 µs, against about 1 µs here and
  2 µs in Go (12 such transactions in the blocks).
- **The liquidator's figure leaves out its reads from the chain.** After the blocks it would read 23 users' collateral and 31 legs
  at its next head; everything else its events carried.
- **Agreement.** After the same blocks every field compared is identical to this indexer's (§6): marks (54), accumulated funding
  (Go, 54), registered accounts (liquidator, 25,100), resting orders (4,345 in both), order exposure on 6,018 legs, and, in the
  liquidator, 5,995 positions and 3,021 collateral rows it holds as read; in Go 13,860 balances, 5,894 positions with a size and 723
  open-size keys. The liquidator holds 31 legs and 23 users stale by design (they are re-read from the chain).
- **Memory** (live heap of the state, §7): this indexer 15.7 / 19.2 / 44.3 MiB at 1x / 4x / 16x; the liquidator 3.4 / 9.6 / 34.4; the Go managers 59 MiB at 1x (not measured at 4x and 16x, §7). They do not hold the same things (§3).
- **The Go start state is partly seeded** (§4): without the oracle-mark replay state, the Stork prices and the RLP loss manager.
  The Go figures are the managers' own apply cost over what the population holds, not a replay of the service's production start.

## 2. What was measured

| | Commit | What was driven |
|---|---|---|
| This indexer | `f563825`, the base of this branch; the harness commits change no crate | `State::apply_tx`, `opened_markets` and `take_inexact` per transaction, as the `reduce` benchmark times them |
| `risex-liquidator` | `345f7307bc9362a80fe7e78de6d7709a8f2f98b1` (`origin/main`, 2026-11-17) | per log, as its price indexer and portfolio indexer do: `PriceEvent`, `MarketEvent`, `AccountEvent` decoded and applied; after each block the three worlds cloned (what it publishes). Its reads from the chain at each head are not run |
| `risex-app-backend` (Go) | `a0889cc6ba51cec3d2e29d0e7d1a1b0e557837b4` (`origin/master`, 2026-11-17) | the service's chain-event managers in its order: account registry, market config, multi-market order book, gap replay, orders, portfolios, mark prices; one `OnTransaction` per transaction, a `BlockEnd` per block. Logs turned into events with the service's own topic map and `events.FormatEvent` before the timer |

Machine: Apple M4 Max, 14 cores, 36 GiB, macOS, Rust 1.96 release builds (the indexer's profile, mimalloc), Go 1.27.4.

**Load: not idle.** The one-minute load average was 3.8 before the first of the two runs reported here and 5.2 after the second
(14 cores); another session ran builds and a live follow on the machine. Medians per round of the two runs: 7.33 and 7.01 ms
(this indexer), 23.13 and 23.02 ms (liquidator), 152.3 and 154.2 ms (Go); the 99th percentiles are the load. (The runs of the
first version of this document were taken at a load of 11 to 25, and with the defect described in §1.)

**Units.** The replay fixture (`fixtures/replay`): block 26,946,852's state and the next 100 blocks, 13,023 transactions with
a log of a tracked contract, 62,146 logs. Each transaction's kind is decided once from the names of its logs' events, by
the first match of: fill (`OnTakeLevel`, `OnSettleMakerChunk`, `MatchOtcOrder`, `Liquidate`), deposit or withdrawal,
order placed or cancelled (`PlaceOrder`, `CancelOrder`, `ReduceOnlyOrderAdjusted`), account setting (margin mode,
leverage, isolated margin), market configuration, price update (every log an oracle or Stork price event), other. The
blocks: 388 price updates, 11,726 order placements and cancellations, 178 fills, 1 deposit or withdrawal, 11 account
settings, 719 other, none a market configuration (so that kind is not measured).

**Rounds.** A round replays all 100 blocks from the start state in one program; the three programs take turns, the first
rotating; 200 rounds after 10 dropped, so each kind has its transactions times 200 samples. The state is restored between
rounds outside the timers (a clone for this indexer and the liquidator, `ApplySnapshot` and a collection for Go). Every
program receives its input already decoded from the recorded logs: this indexer and the liquidator as alloy logs, Go as
`DomainEvent`s.

## 3. What each program mirrors

| State | This indexer | `risex-liquidator` | Go liquidation service |
|---|---|---|---|
| Collateral balances | from events, per token | read by calls (`getTotalTokenBalanceInUSDCByUserId`, projected PnL); an event marks the user stale | from events, USDC only (`handleDeposit`: "multi-collateral" is a TODO) |
| Positions | from events, with the settlement of pending maker fills projected | read by `getPosition`; a maker fill into a read leg is replayed, any other change marks the leg stale | from events: taker fills at VWAP, maker fills from synthetic matches |
| Funding | accumulated per market, from events | read at start, then `SettleFundingRate` | from match events |
| Oracle and marks | feeds, impact prices, premium EMA; the mark is computed (median of three) | the `markPrice` of each `OracleData` log | the `markPrice` of each `OracleData` log; Stork prices apart |
| Market configuration | from events | read at start, then `OpenMarket`, `UpdateMarketConfig` | from events |
| Open orders | order book mirror: every resting order, its tick and queue position, claimed and claimable steps | the tick queue of every resting order, taken from by each fill; its exposure per leg | order manager (orders) and the order book manager (levels, order ids) |
| Order book levels | per market, as queues of ticks | its tick index (not a depth by price) | levels by price |
| Settlement queue, pending maker chunks | mirrored (claimable, claimed, pending steps) | not mirrored; a fully claimed maker order is removed, other changes mark the leg stale | not mirrored as such; synthetic matches settle the maker side at the taker's event |
| Resting gaps | gap book | read per leg with its position | replayed from placements and the oracle-mark replay |
| Fees | fee tiers, defaults | none | the fee manager exists in the shared package; the liquidation service does not wire it |
| Account registry | from events | read at start (`getAddress` per id), then events | from events |
| Starting state | a snapshot (an import from the chain) and replay of the event log | `from_block`: a registry sweep, active markets, positions, orders and gaps by `eth_call`s at a block | a snapshot from S3 written by the snapshotter, or replay from `eventStartBlock` |

## 4. How the Go side is driven, and what it lacks

`benches/state-update/go/state_update_bench_test.go` (at `c694077c`) is a test in package `liquidation` of an export of the backend. It builds
the seven managers as `service.go` does and restores them from a snapshot made from this indexer's anchor population:
registry, market config, order book levels and orders (one order per row of the book, wide order id = resting id << 1 | 1, with its maker fee, levels as decimals scaled by 1e18, each level's queue in the order of the order's `seq`),
portfolios (balance = stored collateral plus projected PnL, one USDC balance; and every stored position with no size that carries a margin mode or leverage), accumulated funding, gaps, marks. The perps-manager address is the real one: the managers drop an order event of any other protocol. It then
turns the 62,146 logs into events and calls each manager for each transaction. 1,534 logs (2.5 %) are skipped before the
timer because the service's topic map does not contain them (SnapshotPremiumIndex 752, SetPrice 438, CollectedFees 138, DeductedFees 79, SettlementProgressed 70, AllowanceConsumed 43, CollectedBuilderFees 14); the managers returned no error in the last
round.

What the start state lacks, because there is no converter and the formats are internal: the oracle-mark replay state
(gap replay's input for new placements), the Stork prices (`PriceManager`) and the RLP takeover loss manager. A real service restored from its own snapshot has these. The Go figures measure the managers that were
driven over the state that was built; they do not claim to be the service's production cost, which also includes those
managers, the subscriber's decode, the event thread's checks and the database writes of other services.

## 5. Cost of a state update

min / median / p99 (n = transactions times 200 rounds; blocks times 200; rounds 200)

| | n | This indexer | Liquidator | Go |
|---|---|---|---|---|
| An order placed or cancelled | 2,345,200 | 83 ns / 375 ns / 791 ns | 250 ns / 1.58 µs / 5.38 µs | 1.38 µs / 10.2 µs / 36.9 µs |
| A fill | 35,600 | 375 ns / 1.04 µs / 5.83 µs | 83 ns / 2.21 µs / 13.2 µs | 667 ns / 14.3 µs / 79.0 µs |
| An oracle price update | 77,600 | 625 ns / 7.46 µs / 10.2 µs | 1.04 µs / 2.75 µs / 7.29 µs | 2.71 µs / 9.50 µs / 23.5 µs |
| A deposit or withdrawal | 200 | 625 ns / 1.04 µs / 1.92 µs | 45.0 µs / 48.5 µs / 86.0 µs | 1.75 µs / 2.29 µs / 2.92 µs |
| An account setting | 2,200 | 208 ns / 417 ns / 1.50 µs | 31.2 µs / 52.4 µs / 100.4 µs | 1.08 µs / 2.42 µs / 5.79 µs |
| Other (fees, registry, Stork, ...) | 143,800 | 0 ns / 83 ns / 250 ns | 0 ns / 84 ns / 333 ns | 541 ns / 916 ns / 1.88 µs |
| All transactions | 2,604,600 | 0 ns / 375 ns / 7.71 µs | 0 ns / 1.54 µs / 5.75 µs | 541 ns / 9.46 µs / 37.3 µs |
| A block (the sum of its transactions) | 20,000 | 29.8 µs / 58.1 µs / 199.9 µs | 52.8 µs / 168.9 µs / 854.0 µs | 295.3 µs / 1.07 ms / 6.25 ms |
| All 13,023 transactions (a round) | 200 | 6.95 ms / 7.33 ms / 9.11 ms | 22.07 ms / 23.13 ms / 25.11 ms | 146.78 ms / 152.35 ms / 167.84 ms |

Transactions a second on one core at the median round: 1,777,338 / 562,917 / 85,482 (this indexer / liquidator / Go).

Reading it:

- **This indexer does the most work per transaction and is the cheapest**: its reducer mutates in place structures built for
  that, and an order placement or cancellation costs 0.38 µs. The liquidator's order book is persistent (`imbl`) and each
  placement or fill rebuilds its indexes (1.6 µs, 2.2 µs for a fill); the Go managers keep an order in the order manager and
  again in the order book manager as decimals (`shopspring/decimal`) and pass each transaction through seven managers
  (10 µs, 14 µs for a fill). Not profiled.
- **The price update is where this indexer is slower than the liquidator** (7.5 against 2.8 µs): it recomputes each mark (the
  median of the impact bid, impact ask and feed) from the mirrored oracle, and the liquidator stores the `markPrice` of the log.
- **The liquidator's deposit, withdrawal and account setting cost about 50 µs** against about 1 µs here, because of what its
  invalidation does (not profiled). There are 12 such transactions in these blocks, so it is 0.2 % of the round.
- **What the liquidator's figure omits**: its reads from the chain. Over these blocks it left 23 users and 31 legs stale.
- The clone that starts a round and the restore in Go are outside the timers; the liquidator's block time includes cloning its
  three worlds once per block, as it publishes them, and this indexer's does not include `begin_block`.

## 6. Agreement of the resulting state

The states each program ends in after the 100 blocks, against this indexer's, for the fields they share. This indexer's state
at the end of these blocks equals the chain: `risex-audit views` against the archive RPC at block 26,946,952 compared 200,800
account numbers and 648 market numbers with the contracts' views, 0 different (checked by the session that asked for this
benchmark, not re-run here).

| Field | Liquidator | Go |
|---|---|---|
| Marks | 54 of 54 equal | 54 of 54 equal |
| Accumulated funding | not held between reads | 54 of 54 equal |
| Registered accounts | 25,100, as this indexer | not compared |
| Balances (stored collateral plus projected PnL) | 3,021 rows held as read, 23 stale; 0 differ | 13,860 of 13,860 portfolios; 0 differ |
| Positions with a size | 5,995 held as read, 31 stale; 0 differ | this indexer 5,894, Go 5,894, in both 5,894; 0 differ in size, quote, funding, mode or isolated balance |
| Resting orders | 4,345, as this indexer | 4,345, as this indexer |
| Order exposure | per leg (buy, sell, notional): 0 of 6,018 legs differ; 8 legs only the liquidator lists | open size per (user, market, side): 0 of 723 keys differ |

A "stale" row is one the liquidator would read from the chain at its next head, by design: a difference there is not one. The 8
legs only the liquidator lists are legs a placement activated (its own comment: an order that filled outright still names the
leg it opened); not individually checked.

Not compared: resting gaps (the liquidator reads them per leg, Go replays them), fees, the settlement queue, and anything in the
parts of the Go service that were not driven (§4).

## 7. Memory

Live heap bytes of the state for the same population, at 1x, 4x and 16x (the replication of §9: copies of the accounts that
hold a position, without orders):

| | 1x | 4x | 16x |
|---|---|---|---|
| This indexer, `State` (counting allocator) | 15.7 MiB | 19.2 MiB | 44.3 MiB |
| Liquidator, its three worlds (counting allocator) | 3.4 MiB | 9.6 MiB | 34.4 MiB |
| Go, the seven managers' state alone (heap in use after a collection) | 58.9 MiB | not measured | not measured |

Not like for like: this indexer's state is the whole mirror (every resting order with its queue position, the oracle, the
gaps, the fee tiers, pending maker chunks); the liquidator's is positions, collateral and the tick index of orders, with most
reads left to the chain; the Go figure includes the order manager, the order book levels, the account registry and 84,357
stored empty positions that carry a margin mode or leverage. The update benchmark's Go state at 4x and 16x cannot be measured with this replication: the Go account registry is a dense slice indexed by user id, and the copies' ids start at 2^26, so restoring the 4x population allocates 4.5 GiB and the 16x 21 GiB for the registry alone, which says nothing of the state (`detector-bench mem ... go-update 4` shows it); the detection benchmark's Go state (portfolios, orders, config, marks and gaps, without
the order book and the empty positions) was 22 / 45 / 128 MiB. This indexer's state grows less with the copies than the
liquidator's because a copy adds positions, balances, gaps and registry rows, not books or orders.

## 8. What this benchmark leaves out

- **The liquidator's reads from the chain** at every head (`resolve`: positions, collateral, gaps by `eth_call` and
  `aggregate3`), the dirty checker's 1/16 s reads at `pending`, its WebSocket subscriptions and the `watch` channel hops.
  Its numbers here are decode and apply only.
- **The Go service's** event thread (ordering and validation of the stream), its `eth_subscribe logs` and `eth_getLogs`
  delivery, its snapshotter and S3 start, the managers that were not driven (§4), and the databases and caches its other
  services write.
- **This indexer's** shred stream, ordering, sealed side and queues; the publisher and shards (timed in §9, not here).
- Transaction building, signing and sending, in all three.
- One recorded window of 100 blocks (about 100 seconds) of a quiet period, 90 % of it order placements and cancellations
  by market makers, one deposit or withdrawal and no market configuration change: those kinds have almost no samples
  (a deposit has 200, from one transaction) and no figure for a configuration change. A period with liquidations or a
  funding settlement would weigh differently.
- Kinds were assigned from the logs, so a transaction with a fill and a cancellation counts as a fill.
- The machine was shared and loaded (§2); the Go heap is collected before each round; the Go start state is partly seeded
  (§4); the clone of each Rust program's start state is outside the timer.
- Gaps, fees and the settlement queue were not compared (§6); the three states were compared with one another, and this indexer's with the chain by the session that asked for this benchmark.

## 9. Secondary: liquidation detection

Measured with `detector-bench run`, first before the scope moved to state update, and again on the harness as corrected
(§1: real perps-manager address, the Go start state fixed, `empty_leg` records in the population). The figures below are the
rerun, taken at a one-minute load of about 5 (§9.2). Against the first measurement the counts, the flagged sets and
the liquidator's and the Go service's detection times are unchanged within the run-to-run spread; only this indexer's step B moved
(−41 to −54 % in a, −16 to −23 % in a2, −25 % in e), because the code under test changed: the base now includes
`9cb66ef` (the flush compares only the markets written, and a shard recomputes only changed legs). These figures supersede the
liquidator's recorded ones in `docs/audit/2026-11-liquidatable-monitor.md` §7.

### 9.1. What was found

- **The three flag exactly the same units.** 75 pairwise comparisons per run, in six runs, none differs: not a
  unit, not a closeout flag (§9.4). No difference to explain.
- **For a price transaction that names every market, this indexer's incremental path is far ahead** (§9.5 a):
  38 µs (step B) and 7.1 µs (step C) against 1.20 ms (liquidator) and 6.2 ms (Go) at 1x accounts, 445 µs and
  8.5 µs against 21.4 ms and 105 ms at 16x. Step B is 31 to 48 times the liquidator's speed and 162 to 237 times
  Go's; step C 169 to 2,500 times and 870 to 12,400 times. The recorded transaction moves the computed mark of
  one market, held by 64 legs and orders at 1x; the other two programs are told a price changed and check
  everyone.
- **That advantage shrinks when the move is real.** The largest market down 5 %: step B 0.56 ms and step C
  0.37 ms against the liquidator's 1.24 ms at 1x, 9.3 ms and 6.4 ms against 22.1 ms at 16x (§9.5 a2). Step B
  is 2.2 to 2.4 times faster than the liquidator there and step C about 3.4 times, not 100.
- **Results that do not favour this indexer.** Its full pass (`sweep`) is 3.5 to 5.1 times *slower* than the
  liquidator's (6.1 ms against 1.21 ms at 1x, 77 ms against 22 ms at 16x) and only 8 to 23 % faster than the
  Go service's (b). The liquidator's per-account check is faster (0.29 µs against 0.71 µs; 0.71 µs is `account_view`, the
  whole margin view, not the monitor's recheck). Applying the transaction costs more here (14.4 µs against
  2.9 µs and 5.5 µs), though the reducer does far more (§9.5 d).
- **The Go service is the slowest at detection (a, a2, b) and per account (c)**: 4.9 to 5.5 times the
  liquidator on the recorded transaction and 4.3 to 5.5 times on the full pass, before its three `eth_call`s
  per candidate, which no offline run covers. It is the fastest at applying a deposit (e).
- **The liquidator's cost is about what it was** at its latest commit: full detection 1.21 / 5.02 / 21.93 ms at
  1x / 4x / 16x, against 1.2 / 5.0 / 19.5 ms at `c299fbe` on 2026-11-15 (12 % more at 16x, from another run
  on another load).

### 9.2. What was measured

| | Commit | Entry points |
|---|---|---|
| This indexer | `500a638` (`origin/main` at the rerun; the first measurement was at `f563825`, before `9cb66ef`) | `Publisher::note_tx`, `Publisher::flush`, `Shard::apply` (with `Update::Commit`), step B (`Shard::new`) and step C (`Shard::with_wake(true)`); `risex_views::sweep` and `unhealthy` |
| `risex-liquidator` | `345f7307bc9362a80fe7e78de6d7709a8f2f98b1` (`origin/main`, fetched 2026-11-17, exported with `git archive`) | `evaluate` of `src/components/health_monitor.rs` (copied: it is private), over clones of the two watch values; `PriceWorld::update`; `AccountWorld::apply` |
| `risex-app-backend` (Go) | `a0889cc6ba51cec3d2e29d0e7d1a1b0e557837b4` (`origin/master`, fetched 2026-11-17, exported the same way) | `DetectUnhealthyCrossAccounts` and `DetectUnhealthyIsolatedPositions` in `services/liquidation/margin_checker.go`, with the managers the service builds (`PortfolioManager`, `OrderManager`, `MarkPriceManager`, `MarketConfigManager`, `GapReplayManager`), filled through `ApplySnapshot` and `Seed` |

Machine: Apple M4 Max, 14 cores, 36 GiB, macOS (Darwin 27.2.0), Rust 1.96 release builds (the indexer's
profile: thin LTO, one codegen unit, mimalloc), Go 1.27.4 (`go.mod` asks for 1.26.4), the Go side compiled with
`go test -c`.

Load: not idle. The first measurement ran at a one-minute load average of 5.3 at its start and 5.8 at its end (14
cores). The rerun was made after two attempts at higher load (7 to 24, from a computer-use process of another tool and builds of
another session) that were discarded as too loaded: the two runs reported here started at 4.8 and 5.6 and ended at 5.6
and 5.5, with the window server, the desktop app and a browser the only busy processes. Between the two runs medians differ by
1.7 % at the median row; the first measurement's two runs differed by 7 %.

Four more runs at the higher load gave the same flagged sets and the same counts; their medians were 4.5 % off the quiet runs at the
median row and up to 30 % on Go's rows at 1x, which is why they were not used. (c) is timed one program after the other.

### 9.3. Method

**Population.** The replay fixture's state at block 26,946,852, brought to just before block 26,946,853
transaction 52 (`0x589ef31e…b7a1`, 56 logs: 54 `OracleData` and two `PerpsPremiumEmaUpdated`), the first
transaction after the snapshot whose logs are all price events. It was exported once to JSON lines (markets,
accounts, legs, resting orders, gaps, marks, funding, and the transaction's oracle samples) and read by the
liquidator's loader and by the Go benchmark. 4x and 16x copy every account that holds a position under new
user ids with its positions, collateral and gaps, but not its resting orders or pending fills: the earlier
two-way harness's replication. This indexer's programs run on the state the files were written from, the
same snapshot through the same copying function; the counts in §9.4 show that the populations hold the same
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

### 9.4. Counts and agreement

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
20 for the four moves at each scale: 75 per run, in six runs, with no unit flagged by one and not another. The 1x counts are the earlier two-way harness's, and the counts of the table above and of this section's first table did not change with the corrected harness (the `empty_leg` records add no leg, account or order to the liquidator or to the detection side of Go).

So there is **no difference between the three flagged sets to report, and nothing was tuned**. What the
agreement does not show:

- All three read the same exported inputs. An input that one program lacks in production is not tested: the Go
  service tracks one USDC balance (`handleDeposit` adds USDC alone) where this indexer sums every token's value
  in USDC, and the export gave Go that sum.
- Marks come from different sources: the liquidator and Go take the `markPrice` of an `OracleData` log; this
  indexer computes the median of the impact bid, impact ask and feed. After the recorded transaction they are
  equal in all 54 markets; that is one transaction.
- The recorded transaction flags nothing, and the scenarios move one market.

### 9.5. Timings

All figures from the first of two identical final runs, in the terms of `benches/state-update/README.md` at `c694077c`: min / median
/ p99 over 200 rounds (1,000 accounts for c).

The recorded transaction's 56 logs name **all 54 markets** (every oracle transaction does) and move the
computed mark of one: market 30, held by 64 legs and resting orders at 1x, 127 at 4x, 379 at 16x. That is why
the liquidator and the Go service, which are told "a price changed" and check what they are told, do a full
pass for it, and why this indexer does not.

**a. Detection after the recorded price transaction**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, step B | 19.9 µs / 38.2 µs / 56.5 µs | 85.0 µs / 123.7 µs / 158.8 µs | 360.2 µs / 444.9 µs / 567.2 µs |
| this indexer, step C | 3.9 µs / 7.1 µs / 16.2 µs | 4.4 µs / 8.2 µs / 13.4 µs | 6.0 µs / 8.5 µs / 13.1 µs |
| liquidator | 1.06 ms / 1.20 ms / 1.36 ms | 4.61 ms / 4.95 ms / 5.98 ms | 20.05 ms / 21.38 ms / 23.02 ms |
| go | 5.48 ms / 6.20 ms / 7.21 ms | 24.94 ms / 27.34 ms / 29.92 ms | 99.88 ms / 105.49 ms / 113.07 ms |

**a2. The largest market's mark down 5 %**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, step B | 429.9 µs / 556.2 µs / 693.5 µs | 1.91 ms / 2.28 ms / 2.56 ms | 8.69 ms / 9.26 ms / 10.54 ms |
| this indexer, step C | 279.5 µs / 368.1 µs / 521.6 µs | 1.24 ms / 1.51 ms / 1.81 ms | 5.33 ms / 6.42 ms / 7.92 ms |
| liquidator | 1.11 ms / 1.24 ms / 1.42 ms | 4.94 ms / 5.19 ms / 5.60 ms | 21.33 ms / 22.12 ms / 24.35 ms |
| go | 3.01 ms / 3.56 ms / 4.63 ms | 10.80 ms / 12.10 ms / 14.18 ms | 44.30 ms / 46.49 ms / 53.43 ms |

**b. A full pass over every account**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, sweep | 5.52 ms / 6.12 ms / 6.80 ms | 17.14 ms / 19.26 ms / 24.70 ms | 70.41 ms / 77.24 ms / 90.92 ms |
| liquidator | 1.07 ms / 1.21 ms / 1.32 ms | 4.68 ms / 5.02 ms / 6.28 ms | 21.02 ms / 21.93 ms / 23.96 ms |
| go | 5.26 ms / 6.62 ms / 8.02 ms | 20.68 ms / 23.62 ms / 27.46 ms | 85.92 ms / 93.36 ms / 106.74 ms |

**c. One account (per-account median of 5, 1,000 accounts)**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, account_view | 541 ns / 709 ns / 6.0 µs | 583 ns / 750 ns / 5.3 µs | 583 ns / 709 ns / 5.7 µs |
| liquidator, health::cross | 216 ns / 291 ns / 1.5 µs | 242 ns / 317 ns / 1.6 µs | 308 ns / 395 ns / 1.5 µs |
| go, evaluate*Health | 4.1 µs / 5.7 µs / 20.3 µs | 4.3 µs / 5.8 µs / 17.2 µs | 4.8 µs / 6.2 µs / 17.9 µs |

**d. Applying the price transaction**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, reducer | 7.2 µs / 14.4 µs / 17.5 µs | 8.7 µs / 16.6 µs / 25.8 µs | 10.5 µs / 16.9 µs / 26.0 µs |
| liquidator, price indexer | 1.7 µs / 2.9 µs / 7.1 µs | 2.0 µs / 3.0 µs / 4.4 µs | 2.2 µs / 3.1 µs / 6.1 µs |
| go, mark price manager | 4.0 µs / 5.5 µs / 8.8 µs | 4.6 µs / 6.5 µs / 13.4 µs | 4.4 µs / 6.5 µs / 10.7 µs |

**e. One deposit, no price move**

min / median / p99

| | 1x | 4x | 16x |
|---|---|---|---|
| this indexer, step B | 541 ns / 625 ns / 708 ns | 542 ns / 625 ns / 792 ns | 499 ns / 584 ns / 709 ns |
| this indexer, step C | 624 ns / 791 ns / 1.0 µs | 750 ns / 833 ns / 1.0 µs | 749 ns / 834 ns / 3.7 µs |
| liquidator, apply only | 541 ns / 750 ns / 1.5 µs | 458 ns / 834 ns / 4.4 µs | 583 ns / 917 ns / 2.2 µs |
| go, portfolio manager | 208 ns / 459 ns / 3.8 µs | 208 ns / 500 ns / 1.5 µs | 166 ns / 500 ns / 1.3 µs |

Reading them:

- **a.** Step C wakes accounts whose slack the move used up: none here, so 7 to 8.5 µs at every scale, the
  cost of noting, publishing the market row and committing. Step B rechecks every holder of the changed
  market and grows 12 times from 1x to 16x (the market's legs and orders grow 6 times, and the accounts 16). The liquidator and the Go service grow 17 to 18 times, with the accounts.
- **a2.** A 5 % move of the largest market wakes many accounts and the incremental advantage mostly goes: step B is 2.2 to 2.4 times ahead of the liquidator, step C about 3.4. Go's detection for one market is
  faster than its full pass (3.6 ms against 6.6 ms at 1x) because it skips accounts without a position there,
  but it still walks every portfolio.
- **b.** The full pass is the case this indexer does not optimise and the liquidator does: its `sweep` builds a
  whole `AccountView` (every margin number, for the API), the liquidator's `evaluate` a leaner health fold over
  an order-exposure index it keeps current. This indexer's own pass is 3.5 to 5.1 times slower. It was not profiled
  here.
- **c.** The liquidator's check is the cheapest; Go's is 20 times that (not profiled). This indexer's row is
  `account_view`; the monitor's own recheck of a unit is not a separate entry point.
- **d.** Not comparable in breadth: the reducer applies all 56 logs and every state change they carry; the
  liquidator's price indexer and Go's mark manager only store marks. Per transaction, the other two programs
  also spend what they spend keeping their own state current from the chain, which is not measured here.
- **e.** Step B and step C, an account change, leave a current verdict for the account in 0.6 to 0.8 µs. The liquidator's apply (0.75 to 0.92 µs) marks the account's collateral stale; its dirty checker reads the account
  from the chain at the next 1/16 s tick and `aggregate3`, which is not run here. The Go service's apply (0.5 µs) leaves **nothing** until the next trigger: an `OracleData` transaction, or the 15 s timer; an
  account change alone does not trigger a check.

### 9.6. What an offline benchmark leaves out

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
shared (§9.2). (c) is not interleaved. The Go heap is collected between rounds, which favours Go slightly. The
margin arithmetic of the three was not re-verified against the contracts here; their agreement is with each
other.

## 10. Reproduce

The README of `benches/state-update/` at `c694077c` (`git show c694077c:benches/state-update/README.md`) has the commands: export the liquidator at the
commit to measure into `external/`, export the Go backend into a directory of your own and copy both Go files into
`services/liquidation/`, then `cargo build --release`, `detector-bench export`, `detector-bench update` (state update,
about three minutes at 200 rounds, with agreement) and `detector-bench run` (detection), and `detector-bench mem`
(built with `--features count-heap`). The raw output of the runs is not committed; the tables above are the first run of two.
