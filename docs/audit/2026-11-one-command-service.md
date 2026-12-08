# One command to run the service

Plan 38 (`docs/superpowers/plans/2026-11-24-risex-indexer-38-one-command-service.md` at `81f3780c`): `shred-indexer serve`, the
way the bridge is run. One image, one command, settings from environment variables, one volume. Every start resumes
from the latest state by itself, an empty volume imports the chain's state, and a stop on a cause is a setting
(park, or import again within a budget). `run`, `index`, `backfill`, `api` and their tests are unchanged; `serve` is
beside them.

## What devops does now

Sets `APP_ENV` (default `mainnet`) and two URLs (`RPC__HTTP_URL`, `RPC__WS_URL`), gives the process one volume at
`/data`, and starts the image (its command is `serve`). Nothing has to be on the volume. They look at a pod only
when it is **parked** (alive, not ready, `/healthz` says why). The variables and what to do when parked are in
`docs/operations.md` section 2; the chart is prepared in `deploy/helm/`.

## The variables

Each is a clap argument with an `env`, and a flag of the same name in kebab case that wins over it. A value that is
set and does not parse ends the start with an error that names the variable: `tests/serve_config.rs` sets 16
invalid values (`MONITOR__SHARDS=0` and `257`, `FEED__SIZE_MB=abc`, `APP_ENV=testnet`, `MONITOR__ENABLED=yes`,
`RUST_LOG=info,[=x`, an empty `DATA__DIR`, ...) and asserts each is named and that the start never reached the node.

| Variable | Default |
|---|---|
| `APP_ENV` | `mainnet` (any other value is an error that lists what an environment needs) |
| `RPC__HTTP_URL`, `RPC__WS_URL` | required |
| `DATA__DIR` | `/data`: `log/`, `state.snap`, `out/`, `recovery.json` |
| `LISTEN__METRICS` | `0.0.0.0:9090`: `/livez`, `/healthz`, `/metrics` |
| `MONITOR__ENABLED`, `MONITOR__SHARDS` | `true`, `1` |
| `FEED__PATH`, `FEED__SIZE_MB` | unset, `64` (a feed needs the monitor: refused naming both) |
| `INDEX__ENABLED` | **`false`** (see the measurement below) |
| `API__LISTEN` | unset |
| `RECOVERY__REIMPORT`, `RECOVERY__REIMPORTS_PER_DAY` | `false`, `3` |
| `RUST_LOG` | `info`; one that does not parse is an error |

A table test (`every_setting_maps_onto_the_flag_run_would_get`) shows each setting gives `run` exactly the arguments
the matching flag gives it, and another lists every variable with its default. One flag has no variable on purpose
and is hidden: `serve --on-error=continue`, the flag `run` has, added only so the live loop could be followed on a
chain whose state this build cannot carry (below).

## The start table, as built

`bin/risex-indexer/src/recovery.rs` (a pure function, `begin`) and `service.rs` (the loop that acts on it).

| State on disk | `/data` | Recorded stops above that state | Begins |
|---|---|---|---|
| none | empty: no `state.snap`, nothing in `log/` but `LOCK` and `index/` | | **import**, then run |
| none | anything else in `log/` | | **parked** (never imported over) |
| a state | | none | **resume** |
| a state | | some, `RECOVERY__REIMPORT=false` | **parked** on the first stop above the state |
| a state | | some, `RECOVERY__REIMPORT=true`, fewer than `RECOVERY__REIMPORTS_PER_DAY` imports in 24 h | **re-import**, then run |
| a state | | some, re-import on, budget spent | **parked** |

A damaged log, an unreadable `coverage.json` or `recovery.json`, and a failed import (initial or re-import) park
with the error as the reason. A run that stops on a cause while serving goes back to the same decision. A decision
to resume right after a run stopped on a cause (the state on disk not below the stop) parks too, so no path
spins. The budget is `recovery.json` in the data directory, written before an import begins; a file that does not
parse is an error, not an empty budget.

Tests (`tests/serve_start.rs`, the real `run` over the run tests' fixture with an engine that imports and runs):
every row of the table; the budget at its edge (the third import is allowed, the fourth is not, the oldest stops
counting at exactly 24 h, a budget of 0 never allows one); the budget read back from a previous process; an empty
directory imports and a restart resumes with no import; a planted cause (a deposit to an account the registry does
not know) parks, says why, runs once and a restart parks without running; with re-import on the stopped state is
kept as `state.snap.stopped-<block>`, the chain's state is imported past the stop, `recovery.json` holds one import,
`shred_indexer_reimports_total` is 1, the event log's writer goes on across the gap (a new segment, no failure) and
a third start resumes with no import; a spent budget parks with re-import on; a directory that holds a log and no
state is not imported over; a signal during an import ends the service at once with nothing written; what an empty
directory is (`only_the_lock_and_an_empty_index_make_an_empty_data_directory`).

## The process

`tests/serve_process.rs`. The listener is bound before the start decision. `/livez` is 200 in every phase;
`/healthz` is `503 starting: choosing the starting state`, `503 importing the chain's state`, `503 parked: <cause>`,
and once a run is going its own verdict (`200 starting` while it catches up, `200 ok` once it follows).
`/metrics` gains `importing`, `parked`, `reimports_total`, `index_passes_total`, `index_failures_total` and
`index_covered_block` (the name test and `scripts/check-metrics.sh` are updated; two alerts, `ServiceParked` and
`ReimportedAfterStop`, are added). The in-process builder is a thread named `index-builder`: a pass that fails or
panics is counted and logged and tried again at the next one; it creates nothing until the log has a sealed segment.
The history service starts when `API__LISTEN` is set; its port answers `503 starting` until `log/index` exists, then
opens it. Shutdown order on SIGTERM: the run (its drain, up to 60 s), then the builder (10 s), then the history
service (5 s), and `main` ends the process with `exit` so that an import that cannot be interrupted (its storage reads
wait synchronously) does not hold the pod past 90 s. A node that accepts and never answers at the start is also
left by the signal (`sigterm_ends_the_start_that_waits_for_a_hung_node`, which failed before the fix).

## Measured

**Docker** (`docker build` 9 min 49 s cold; `docker compose up indexer` from an empty volume against the public
endpoint, `RPC__HTTP_URL=https://rpc.risechain.com`; a Docker 29 VM on this machine):

| Step | Time |
|---|---|
| process start to `/livez` and `/healthz` answering (`starting: choosing the starting state`) | under 1 s |
| `importing the chain's state` | from t+6 s |
| the import (816,297 words in the first 141 s, 3.4 M in all, 2,699 requests; two HTTP 429 rate-limit waits of 30 s each, and the chunk size falling from 50,000 to 3,125 slots) | **412 s** |
| the run began 0.9 s after the import and stopped on a cause 80 ms later (see below); parked | t+417 s |
| restart of the parked service (state found, stop above it) | parked again in 5 to 6 s, no import |
| stop cleared by hand in `coverage.json`, started | `starting state chosen from=Own`, no import, the run started and met the cause again, parked in 5 s |
| `docker stop` while parked | 444 ms, exit 0 |
| `docker stop` during the import (20 s in) | 279 ms, exit 0, only `LOCK` and `state.snap.lock` on the volume; the next start imported again |

Parked, the container held 322 MiB and 0.8 % of a core. `GET /v1/status` of the history service answered on the
mapped port while parked.

**Natively** (release build, `https://archive.rpc.risechain.com` for HTTP): an import took 178 to 220 s in nine
imports of this session (68 s once). `SIGTERM` to exit while following took 0 to 2 s (`--on-error=continue`: the
drain had nothing unsealed).

### The market 21 cause, and what it hid

Every start on mainnet today stops at its first block: `OracleData (log N): mark of market 21: mirrored ... index
84.47..., event ... 744.3...` (`docs/audit/2026-11-start-from-scratch.md`, "What the runs found that this plan did
not change"). This branch changes none of `risex-state`, `risex-reducer`, `risex-layout`, `risex-order` or
`risex-views` (nor any crate: `git diff origin/main -- crates` is empty). So the first real run of `serve` on mainnet
imports, stops on that cause and **parks**, which is the designed behaviour on a real cause, and everything after it
could not be shown on mainnet: following with `/healthz` `ok`, the builder's pass over a segment sealed while
serving, and SIGTERM while following in Docker. The loop-level tests above cover them with the real `run`.

### The builder against the live loop

Plan: 20 minutes each, in the same hour, `run` alone against `serve` with the builder and the history service, on
the public endpoint. **Not possible as written**: with `--on-error continue` (the only way to follow past the
market 21 cause) the live loop seals about 40 blocks from shreds and then every block comes from its receipts
(`pending is not ahead`), so a window is about 30 s long with 217 to 7,218 samples of `shred_to_applied`. What was
run instead, all in one hour, release build, one directory per run, each started from a fresh import with the dev
log's 70 sealed segments, anchors and history snapshots (878 MB, copied from `data/mainnet`, which was not written)
so that the builder had real work *during* the window, which is a burst heavier than the steady state (one
1,000-block segment, 0.3 to 0.5 s of work, about every 3 minutes):

| Run | `shred_to_applied` mean | p50 (bucket) | p99 (bucket) | samples | CPU s | RSS MB |
|---|---|---|---|---|---|---|
| `run` alone, 1 | 98.5 us | 64 us | 2.0 ms | 3,010 | 2.2 | 143 |
| `run` alone, 2 | 110.2 us | 128 us | 0.5 ms | 217 | 2.0 | 56 |
| `run` alone, 3 | 83.9 us | 64 us | 0.5 ms | 4,941 | 6.2 | 76 |
| `serve`, builder on, 1 | 680.9 us | 128 us | 16.4 ms | 3,933 | 106.7 | 336 |
| `serve`, builder on, 2 | 103.2 us | 64 us | 1.0 ms | 6,955 | 92.5 | 334 |
| `serve`, builder on, 3 | 211.3 us | 128 us | 4.1 ms | 3,266 | 55.7 | 201 |
| `serve`, builder off, 1 | 83.0 us | 64 us | 0.5 ms | 5,039 | 1.7 | 181 |
| `serve`, builder off, 2 | **1,927.1 us** | 1.0 ms | 16.4 ms | 7,218 | 2.4 | 63 |

Reading it: two of three runs with the builder on are above every `run` control, and the noise between two controls
is 26 us in the mean. But a run with the builder off (`serve`, no builder, the history service idle) was at 1.9 ms,
worse than any run with it on, so this machine's noise in an hour (other sessions build and test here) is larger than
anything the builder can be shown to add. The data cannot tell the builder's cost from that noise. The plan's rule
is to default `INDEX__ENABLED` to false when it costs more than the noise between two control runs; it could not be
shown to cost less, and the loop is the thing that must not move, so **`INDEX__ENABLED` defaults to false** and the
builder runs as a second container (`index` in the compose file, `index` in the pod of the chart, on the same
volume; `is_empty` ignores `log/index` so that a second container that starts before the first import does not
stop it). The 55 to 107 CPU seconds of the builder's runs are its 70-segment burst. To be re-measured on the cluster,
where the live loop does not stall: turn `INDEX__ENABLED` on with the container off, and compare p99 over an hour.

## Prepared for argocd, not applied

`deploy/helm/shred-indexer/` (Chart, `values.mainnet.yaml`, templates for the StatefulSet, the headless Service with
`publishNotReadyAddresses` so a parked pod is still scraped, and the ServiceMonitor) and `deploy/helm/README.md`,
which lists the six files to copy to `apps/shred-indexer/` and the entry to add to
`addons/argo-cd-apps/values.mainnet.yaml` beside `rise-bridge`. One replica, 500Gi `rise-standard-rwo`, a 90 s grace
period, liveness and startup on `/livez`, readiness on `/healthz`. `helm lint` and `helm template` run here; nothing was
installed on a cluster, and nothing was written to the argocd repository (read only: the bridge's chart and values,
`apps/rise-replica`'s StatefulSet).

## Checks

fmt, clippy `-D warnings`, `cargo nextest run --workspace` (1,330 tests; the 1,308 of the base are all still there and
22 are added; **one test, `risex-feed::ring::a_paced_writer_and_a_spinning_reader_lose_nothing`, fails at full
parallelism in two of two runs and passes alone three of three and with `-j 4`, where all 1,330 pass**: a timing test
in a crate this branch does not touch), doc tests, `cargo doc` with `-D warnings`, `cargo bench --no-run`, each library
alone, `check-loc.sh` (+1,458 lines, all stated in `Lines-Added` trailers), `check-file-length.sh` (`main.rs` is 782
of 800), `check-metrics.sh`, `check-commits.sh`, `check-move.sh`. The allocation gate against `origin/main`: all 12
cases within the gate's own slack, `check-gate.sh` ok (`sweep` moves by 0.7 % from run to run on one binary). `risex-audit
shadow` over `fixtures/replay` (100 blocks, 13,023 transactions): 0 errors, and `diff-snapshots` of its end state
against `fixtures/replay/end.snap.zst`: 0 different fields (no crate changed, so this is a check that it is so).

## Review

A fresh-context review of the whole branch (the plan's Review Focus) found no Critical finding and five Important
ones, all fixed with tests: SIGTERM during the start decision, a history service warning twice a second while the
index directory exists and no segment does, misspelt variables silently defaulting, `PendingThreadStuck` and
`AccountCheckOld` firing for a parked pod, and no test of a cause repaired in one process. Also fixed: an empty
`RUST_LOG`, the `keep_aside` order, the StatefulSet policy, two statements of this write-up. Only the signal fix was
seen failing first (as a hang); the others' tests were written in the same pass. Deferred minors: a re-import
landing below the stop is not refused (it wastes budget and parks); `run`'s log-writer failure now comes after the
metrics bind; `ReimportedAfterStop` can miss a re-import made at process start; stopped-state files are never
removed. After the fixes: 277 tests of the crate pass and `check-loc.sh` shows +1,528 lines, all stated.

## Rulings

See the report that came with this branch; the ones that change what an operator sees: an error in the start
decision, a refused directory and a failed import park instead of exiting; a run that ends by itself with no cause
exits with its code and is restarted by the supervisor; the stopped state is kept by a link before an import, not
moved; `INDEX__ENABLED` is false; the Service publishes not-ready addresses; the hidden `--on-error` flag.

## Not run

`typos`, `cargo machete` and `cargo deny` (not installed; CI runs them; no dependency was added and clap's `env`
feature adds no package). Following mainnet to `/healthz` `ok`, the builder's first pass over a segment sealed while
serving, and SIGTERM while following, in Docker, all behind the market 21 cause. The 20-minute, same-hour
measurement. The chart on a cluster, and the history service under load. A re-import against a live chain (the
loop-level test imports through a fake). The `RPC__WS_URL` of the chart serving `shreds`.
