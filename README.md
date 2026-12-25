# risex-shred-indexer

An event-sourced indexer for the RISEx perps and spot contracts on RISE, fed by the shred stream. It rebuilds the
contracts' state from their events, bit for bit, keeps a pending copy that is ahead of the sealed chain by
the shreds, and tells a consumer which accounts are liquidatable within microseconds of the shred that
caused it.

## Architecture

```mermaid
flowchart LR
  WS[shreds] --> O[order]
  RPC[sealed receipts] --> O
  subgraph pending thread
    O -->|tx| P[pending state]
    P -->|touched| PUB[publisher]
  end
  PUB --> SH[shards 0..N] --> C[consumer]
  O -->|sealed block, bounded| S[sealed state]
  S --> LOG[(event log)] --> H[history, indexes]
  S --> SNAP[(snapshots)]
  S -. copy on rollback .-> P
```

- **Order** (`rise-order`): shreds are early, receipts are the truth. One pure state machine emits
  transactions, seals and rollbacks.
- **Reduce** (`risex-state`): events in, contract storage out; 0.5 to 0.8 µs a transaction, no I/O.
- **Pending and sealed sides**: the pending thread only applies shreds and publishes. Disk, chain reads and
  checks run on the sealed side, behind one bounded channel.
- **Monitor** (`risex-risk`, a plugin over `risex-views`): the publisher sends what a transaction touched; shards
  hold the accounts and compute verdicts with the contracts' own margin arithmetic. Equal to a full pass, checked on
  mainnet.
- **Rules** (`risex-rules`): invariants of the state as one table, a row each. The tests, `risex-audit shadow`, the full pass at
  each periodic snapshot and `--plugin rules` read the same rows ([what each says](docs/audit/2026-12-rules.md)).
- **History** (`rise-log`, `rise-history`, `risex-index`): every sealed block's logs, append-only; the
  state at any block and the lookups are rebuilt from it.

### Why it scales

Only what the chain makes serial is serial: ordering and applying transactions to one state. The rest fans
out.

| More of | Lands on | Not on the shred path because |
|---|---|---|
| Transactions | one core, over a million a second | mainnet runs a few hundred |
| Accounts | shards (cores, later machines) | a transaction costs what it touched, not what exists |
| Markets, price moves | the wake filter | only accounts whose slack is used up are rechecked |
| History, readers | the sealed side and files | no disk write and no reader lock on the pending thread |
| Consumers | bounded queues | a slow one gets a full set later; detection does not wait |

### Against the other programs

Keeping chain state current, on the same 100 recorded mainnet blocks (13,023 transactions), one core, no network:

| | This indexer | `risex-liquidator` (Rust) | `risex-app-backend` liquidation (Go) |
|---|---|---|---|
| What it mirrors | everything from events: balances, positions, funding, oracle, orders and book queues, pending maker fills, gaps, fees | orders and funding from events; positions and collateral read by `eth_call`s, an event marks them stale | from events: USDC balance, positions, order book, gaps; not the settlement queue |
| All 13,023 transactions | 7.3 ms (1.78 M a second) | 23.1 ms (0.56 M) | 152 ms (0.085 M) |
| An order placed or cancelled, median | 0.38 µs | 1.6 µs | 10.2 µs |
| An oracle price update, median | 7.5 µs | 2.8 µs | 9.5 µs |
| Live heap of its state at 1x / 16x accounts | 15.7 / 44.3 MiB | 3.4 / 34.4 MiB | 59 MiB at 1x |
| State after the blocks | reference (equals the chain) | identical on every field compared; 31 legs and 23 users stale by design | identical on every field compared |

The liquidator leaves positions and collateral to the chain (the reads are not in its figure), and the Go managers were driven
over a partly seeded start state. The liquidator is quicker only on the price update. An earlier version of this table
showed differences in state and a faster liquidator; they were defects of the harness ([why](docs/audit/2026-11-state-drift-of-the-other-two.md)).
The full comparison is in [docs/audit/2026-11-state-update-benchmark.md](docs/audit/2026-11-state-update-benchmark.md); its
harness, `benches/state-update`, is removed, and the last commit whose tree matches it is `c694077c`.

![Median time to apply one transaction, by kind, for the three programs](docs/img/state-update.png)

Finding liquidatable accounts, one recorded price transaction naming every market:

| | Trigger | Work per trigger | Result | Detection (median), 1x / 16x accounts |
|---|---|---|---|---|
| This indexer | every transaction and mark move | what it touched or woke | exact, checked on mainnet | 7.1 µs / 8.5 µs (wake filter), 38 µs / 0.44 ms (exact recheck) |
| `risex-liquidator` (Rust) | price change | every account | full pass in memory | 1.20 ms / 21.4 ms |
| `risex-app-backend` liquidation (Go) | oracle event or 15 s timer | every portfolio | candidates, re-read by `eth_call` | 6.2 ms / 105 ms |

![Detection time at 1, 4 and 16 times mainnet's accounts](docs/img/detection.png)

The three flag the same units. A 5 % move of the largest market is closer (wake filter 0.37 / 6.4 ms, liquidator 1.24 / 22.1 ms), and
this indexer's full pass is slower than the liquidator's (6.1 against 1.21 ms at 1x). Offline: no `eth_call`s, no streams,
no transactions.

Details, proofs and limits: [docs/architecture.md](docs/architecture.md). The detection algorithm, its scaling and
other exchanges: [docs/health-detection.md](docs/health-detection.md). Each crate has its own `DESIGN.md`.

## Layout

Libraries are under `crates/` (`rise/` the engine, `risex/` the RISEx dapp, `plugins/` the monitor and the keepers and
alerts built on it, `dev/` the test kit and the speed gate), the three binaries (`shred-indexer`, `risex-audit`,
`feed-watch`) under `bin/`, and results under `docs/`.

## Run

An image, a compose stack (the indexer, Prometheus, Grafana) and alert rules are under `deploy/`, built from the
`Dockerfile`:

```bash
docker compose --env-file deploy/env/mainnet.env -f deploy/compose.yaml up -d
```

The image's command is `shred-indexer serve`, configured by environment variables: an empty volume imports the
chain's state, every restart resumes from the latest, and a stop on a cause parks the process instead of
restarting it. `/livez`, `/healthz` and `/metrics` are on port 9090. How to run, watch, restart after each kind of
stop, and upgrade: [`docs/operations.md`](docs/operations.md).

## Build and test

```bash
cargo build --release --workspace
cargo nextest run --workspace        # or: cargo test --workspace
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cargo bench --workspace --no-run     # the benchmarks compile; drop --no-run to run them
```

## Checks

`.github/workflows/ci.yml` runs the commands above on every push to `main` and every pull request, except
`cargo build --release`: its `cargo bench --no-run` builds `shred-indexer` and `feed-watch` in the bench profile, which
inherits the release settings, and compiles `risex-audit` only as a test harness. It also runs `cargo check -p <crate>`
for each library under `crates/*/*` alone (a crate that builds only beside the others fails there),
`cargo deny check` (`deny.toml`), `cargo machete`, `typos` (`typos.toml`), `scripts/check-commits.sh`,
`scripts/check-file-length.sh` (a source file has at most 800 lines, each `DESIGN.md` 60, `docs/architecture.md` 150),
`scripts/check-metrics.sh` (the dashboard and the alert rules name only metrics the service exposes),
`scripts/check-alerts.sh` (the rules and the Prometheus config that loads them parse, and
`deploy/prometheus/alerts.test.yml` passes, with the promtool of the image compose pins: it pulls it) and
`scripts/check-layers.sh` (the engine knows no dapp and no plugin, a plugin does not know the engine). On a pull
request it also runs `scripts/check-loc.sh`: source lines may not rise against the merge base unless a commit states
`Lines-Added: <n> <reason>`; `scripts/check-move.sh` when a commit says `Move: yes`; and the speed gate
(`crates/dev/risex-gate`, `scripts/check-gate.sh`, `docs/benchmarking.md`), which counts instructions and allocations
against the merge base. The documentation builds with warnings as errors. Every check script has a `--self-test`.

Commit messages follow Conventional Commits (`type(scope): subject`, at most 100 characters, no full stop at
the end). Check them before they are made:

```bash
git config core.hooksPath .githooks
```
