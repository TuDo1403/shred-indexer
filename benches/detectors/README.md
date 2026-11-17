# Detector benchmark

Liquidation detection of three programs on one mainnet population, on one machine:

1. this indexer's liquidatable monitor (`risex_views::Publisher`, `Shard`, steps B and C) and its full pass
   (`risex_views::sweep`);
2. `risex-liquidator` (Rust), its health monitor;
3. the Go `risex-app-backend` liquidation service, `DetectUnhealthyCrossAccounts` and
   `DetectUnhealthyIsolatedPositions`.

Results and what they leave out: [`docs/audit/2026-11-detector-benchmark.md`](../../docs/audit/2026-11-detector-benchmark.md).

This is a crate outside the workspace (it has its own `[workspace]` and lockfile) because it also builds the
liquidator. Nothing here is built by `cargo build --workspace` or tested by CI.

## What is here

| Path | What |
|---|---|
| `src/pop.rs` | the neutral population: records, the 4x and 16x replication, the exporter |
| `src/liquidator.rs` | the liquidator's state from the population; its `evaluate`, copied (it is private) |
| `src/ours.rs` | the monitor driven as the monitor thread drives it |
| `src/golink.rs` | the Go benchmark as a child process, one line in and one line out |
| `src/main.rs` | `export` and `run`: counts, agreement, timings |
| `go/detector_bench_test.go` | the Go side: loads the population into the service's own managers |

## The population

The mainnet state of the replay fixture (`fixtures/replay`, committed): block 26,946,852 and the first
transaction after it whose logs are all price events (block 26,946,853, transaction 52, 54 `OracleData`
logs). `export` writes it once, as JSON lines, at 1x, 4x and 16x:

- 1x is the fixture's state as it is just before that transaction;
- 4x and 16x copy every account that holds a position under new user ids, with its positions, collateral
  and gaps, but no resting orders and no pending fills (the replication of the earlier two-way harness).

The liquidator and the Go service load these files, not the indexer's state. This indexer's own programs run
on the state the files were written from (the same snapshot, the same copying function), which `run` checks
by counting.

## Run it

You need Rust 1.96 (`rust-toolchain.toml`) and Go 1.26 or later. Nothing here writes into either repository
it reads.

1. Export the liquidator at the commit you want into `external/` (git-ignored), from a checkout that stays
   untouched:

   ```bash
   mkdir -p benches/detectors/external/risex-liquidator
   git -C "$LIQUIDATOR_REPO" fetch origin
   git -C "$LIQUIDATOR_REPO" archive origin/main | tar -x -C benches/detectors/external/risex-liquidator
   ```

2. Export the Go backend the same way, into a directory of your own, and put the Go file beside the package it
   tests (it needs that package's unexported names):

   ```bash
   export BACKEND_EXPORT=/some/empty/dir
   git -C "$BACKEND_REPO" fetch origin
   git -C "$BACKEND_REPO" archive origin/master | tar -x -C "$BACKEND_EXPORT"
   cp benches/detectors/go/detector_bench_test.go "$BACKEND_EXPORT/services/liquidation/"
   (cd "$BACKEND_EXPORT" && go mod download && go test -c -o "$GO_TEST_BINARY" ./services/liquidation)
   ```

3. Build, export the population, run:

   ```bash
   cd benches/detectors
   cargo build --release
   ./target/release/detector-bench export ../../fixtures/replay "$EXPORT_DIR"
   ./target/release/detector-bench run ../../fixtures/replay "$EXPORT_DIR" "$GO_TEST_BINARY" 200 | tee run.txt
   ```

   `$EXPORT_DIR` is any empty directory (about 46 MB). The last argument is the number of rounds per
   measurement (default 200; ten more are run first and dropped).

`run` prints `COUNTS` (what each program holds), `MARKS`, `FLAGGED` and `AGREE` (the flagged sets, pair by
pair, with an example of each unit only one side flags), `SCENARIO` (the same, after the largest market's mark
moves by -5, -10, -20 and +10 %), then `TIMING` for each measurement. Run it when nothing else is using the
machine: it prints `uptime` at the start and the end.

To run the Go side alone: `DETECTOR_POP=$EXPORT_DIR/pop-x1.jsonl DETECTOR_TX=$EXPORT_DIR/tx.json "$GO_TEST_BINARY"
-test.run TestDetectorServer`, then type commands (`counts`, `reset`, `apply`, `price`, `full`, `flags`,
`acct <owner>...`, `change <owner>`, `setmark <market> <price>`, `quit`); each answers with one line.

## What the timings are

Every measurement is `min / median / p99` over the rounds, the programs interleaved round by round with the
first one rotating. The Go program is timed inside its own process around the call; the Rust programs around
theirs; the pipe between them is outside every timer.

| | This indexer | Liquidator | Go |
|---|---|---|---|
| a. detection after the price transaction | `note_tx`, `flush`, the shard's updates and `Commit`, step B and step C | clone of both worlds, `evaluate` | `DetectUnhealthyCrossAccounts` and `DetectUnhealthyIsolatedPositions` with the transaction's market ids |
| b. full pass | `unhealthy(&sweep(state))` | the same as a (its only path) | the same calls with `nil` market ids |
| c. one account | `account_view` | `health::cross` and each isolated leg | the evaluate functions on one portfolio, with its orders and gaps |
| d. applying the transaction | `State::apply_tx` | decode, update, clone the price world, per oracle log | `MarkPriceManager.OnTransaction` |
| e. a change with no price move | one balance change, `note_tx`, `flush`, commit | `AccountWorld::apply` of a deposit | `PortfolioManager.OnTransaction` of a deposit |

(c) is timed one program after the other, 1,000 accounts each, per-account median of 5; it is not
interleaved.
