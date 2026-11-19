# Operations: metrics, health, an image, a dashboard and alerts

Plan 34 (`docs/superpowers/plans/2026-11-19-risex-indexer-34-operations.md`), convergence phase 6. RISE mainnet,
chain id 4153, contracts v0.1.30. Run on 2026-11-19/20 on a development machine (macOS, Docker 29.8) over the
public endpoints. The run book is `docs/operations.md`.

## 1. What an operator now has

- `shred-indexer run --metrics <addr>`: `GET /metrics` (Prometheus text 0.0.4) and `GET /healthz`. Off unless given.
- `Dockerfile` (140 MB), `deploy/compose.yaml` (indexer, Prometheus, Grafana provisioned from files),
  `deploy/env/mainnet.env` and a template, 17 alert rules, a 29-panel dashboard, `scripts/check-metrics.sh`.
- `out/report.json` after every run, an error report when the run ended in an error, a log line for a dead monitor
  shard, and a corrected `DESIGN.md`.
- `docs/operations.md`: first start, exit codes and what to do after each, the metrics and alerts and what a bad
  value means, disk growth, a contracts upgrade.

## 2. Cost on the pending thread

Nothing is added per shred, transaction or seal. The only addition is at the status tick the loop already had:
with `--metrics` the tick is every 5 s (the status line stays at every twelfth, same fields, same order: a test
compares the two) and builds one `DriveTick`, copies a 256-bucket histogram (2 KB), counts markets (a loop over 54)
and takes a `try_lock`. Without `--metrics` nothing is built and the line is every 60 s as before.

One change is on a hot path: `Histogram::record` adds the sample to a running sum (one saturating add), because a
Prometheus histogram needs `_sum`. `alloc-count` is equal to `origin/main` on all ten cases (largest change:
`sweep` -0.28 %, which is noise on a case that is not stable). **Instruction counts were not measured**: Valgrind
runs on Linux only, so the gate reports `n/a` for every case here.

`Lines-Added`: 1,213 in total (486, 319, 309, 71, 24, 4), against about 400 expected. Most of it is the metrics text
(one line per metric), the verdict and listener, and the unit tests that sit in `src`.

## 3. Metrics and where each number comes from

Counters end in `_total`. A value that can fall or reset (connection bytes, backlog, stall maximum) is a gauge.
*Tick* = copied by the pending thread every 5 s (up to 5 s old); *live* = read when scraped.

| Metric | Source |
|---|---|
| `stream_malformed_total`, `stream_rpc_errors_total`, `stream_first_copies_total`, `stream_first_copies_differing_total`, `stream_connection_bytes` (gauge) | live: `StreamStats` atomics |
| `stream_gaps_total`, `since_shred_seconds` (gauge), `blocks_sealed_total` | tick: `FollowReport` in `drive` |
| `orderer_{shred_txs,seals_from_shreds,seals_from_receipts,rollbacks,completed_blocks,broken_blocks,timestamp_mismatches}_total` | tick: `Orderer::stats()` |
| `pending_tip_block`, `next_sealed_block` | tick: the orderer |
| `cleared_block`, `stopped`, `stopped_block`, `condemned`, `condemned_block` | live: `Progress`, which the sealed side writes |
| `sealed_backlog_messages`, `sealed_backlog_max_messages`, `pending_errors_total` | tick: the pending side's channel and counters |
| `fetch_timeouts_total`, `fetch_errors_total`, `fetch_stalled_max_seconds` | tick: `FetchStats` atomics (the stall maximum is monotonic) |
| `log_*` (written, dropped, skipped known, segments sealed, gaps, failed) | event log writer's `stats()`, read every 5 s by a future on the main runtime |
| `monitor_{queue_overflows,shard_overflows,shard_resets,suspect_periods}_total` | live: the monitor's `Live` atomics |
| `monitor_dead` | tick: `Monitor::dead()` |
| `markets`, `markets_without_mark` | tick: a loop over `state.markets()`, `state.prices(id).is_none()` |
| `snapshot_failures_total`, `accounts_negative_collateral`, `accounts_unknown`, `accounts_checked_block` | live: written by the periodic snapshot's blocking thread (section 5) |
| `shred_to_applied_seconds` (histogram) | tick: the loop's `Histogram`, 256 buckets folded to 8 µs … 4.19 s; `_sum` exact |
| `ticked_age_seconds`, `uptime_seconds`, `build_info` | computed at the scrape |

## 4. What health checks

`/healthz`: 200 `ok`; 200 `starting: N blocks behind` while the run has had no block sealed from shreds yet; 503 with
reasons one per line. Reasons: stopped; condemned; the event log failed; a monitor shard dead; the pending thread has
not copied for 30 s; no shred for `--health-shred-silence` (30 s) while blocks seal from receipts; the sealed side
more than 1,000 blocks behind pending. Each state is a test (`bin/risex-indexer/tests/serve.rs`). The last three
are judged only after the first block sealed from shreds.

Rulings that shape it: the sealed-fetch stall maximum never falls, so it cannot be a verdict (a single stall would
make the run unhealthy until restart): "far behind pending" stands in for it, and the maximum is a dashboard
panel. A stuck pending thread is not seen while the run is still catching up, because a catch-up may keep the
loop from reaching its tick; in the mainnet run below the tick did arrive during catch-up (`ticked_age_seconds`
never above 4), so this may be needlessly cautious.

## 5. The two invariant gauges

- **Oracle down** (`markets_without_mark`): at the tick, on the pending state, markets whose `prices()` is `None`:
  a feed older than its maximum age, or never seeded. At most 5 s old. A test counts a market no feed ever priced;
  the stale-feed case takes the same branch (`prices` is `None`) but was not built as a separate test.
- **Equity** (`accounts_negative_collateral`, `accounts_unknown`): `risex_views::sweep` on the copy the periodic
  snapshot already makes, on the blocking thread that writes it, after the file is written. **As old as the last
  periodic snapshot: up to `--snapshot-every` (600) sealed blocks**, shown by `accounts_checked_block`. 0 before the
  first. The snapshot file is byte-equal with and without a status (a test). The time of the sweep on a
  mainnet-size state was not measured separately; it delays only the next periodic write.
- **Conservation residual**: not built (out of scope: it needs a chain read per check).

On the real mainnet state the equity gauge reported **6 accounts with negative collateral** from the first check
(block 27,066,397) to the end, and the `AccountsBelowZero` alert fired. Not investigated: it may be bad debt that
exists on chain, or a state error; the first thing to do with this branch is look at those six.

## 6. The image

| | |
|---|---|
| Image size | 140 MB (stripped binaries; 941 MB with the release profile's line tables, 415 MB per binary) |
| Build time | 496 s first, cold (unstripped); 332 s and 380 s on the next two (base layers cached, sources recompiled) |
| Base images | `rust:1.96-bookworm`, `debian:bookworm-slim` |
| Run as | uid 10001, `ENTRYPOINT shred-indexer`, `risex-audit` in the same image |

## 7. Run against mainnet

The compose stack was brought up with a **copy** of `data/mainnet/runD-end.snap` (block 27,065,797; `data/mainnet`
was only read) in a throwaway volume, for ten minutes, then stopped and removed.

- The image's first start **failed**: `--monitor-out /data/out/verdicts.jsonl` needs `/data/out`, which the run
  only made at its end. Fixed (the run's locks create `--out`, with a test that failed first), image rebuilt.
- Ten minutes: 11,260 blocks from receipts (about 19 a second; the snapshot was about 440,000 blocks behind the
  chain, so the run never caught up and never took a shred: **`/healthz` said `starting` throughout**), 54 markets,
  0 without a mark, `/metrics` scraped every 5 s by Prometheus and by a `curl` loop (not every second), Prometheus
  target `up`, 17 rules loaded and healthy, Grafana's dashboard provisioned (29 panels).
- `docker compose stop`: 1 s, exit 1 (a run that stopped before a block sealed from shreds is exit 1 by design),
  `out/report.json` written, final snapshot written at the end block.
- **Hostile clients against the real container** (`docker/hostile.log` in the ledger): a client that sends nothing
  was closed at 2.0 s; one that sends a byte a second was reset; 10 MB: the server stopped taking input after 2.7
  MB (kernel buffers) and answered `400`; 2,000 idle connections: a real client during the flood was dropped (the
  cap of 16), and was served after the 2 s timeout. Blocks sealed during the test: 12.8 a second against about 19
  before and after over the whole run; the flood may account for part of that, which was not isolated. The run
  was not affected otherwise (container stayed healthy, no error).
- `promtool check rules` (17 rules) and `check config` pass from the Prometheus image; `docker compose config`
  is valid.

## 8. Checks

`cargo fmt --check`, clippy `-D warnings` on the workspace, `cargo nextest run --workspace` (1,111 passed,
20 skipped; 1,082 before this plan), doc tests, doc build with warnings as errors, `cargo bench --workspace
--no-run`, `scripts/check-loc.sh origin/main` (rise 1,213, all stated), `scripts/check-file-length.sh`,
`scripts/check-commits.sh origin/main..HEAD`, `scripts/check-metrics.sh`: all clean. `typos`, `cargo machete` and
`cargo deny` are not installed here and were **not run**; no dependency was added (`Cargo.lock` is unchanged).

`risex-audit shadow` of the head and of `origin/main`, both over 5,000 blocks (27,032,811 to 27,037,810,
607,720 transactions) of the development log from the anchor at 27,032,810: 0 errors, `diff-snapshots`: **0
different fields**. A run with and without a status over the same blocks (a test) ends with the same report
(counts, not timings) and the same periodic snapshot file.

## 9. Built and not run

- The stack against mainnet **caught up to the live tip**: the run never left `starting`, so no shred was applied in
  the container, `NoShredWhileBlocksSeal`, `PendingThreadStuck` and `Rollbacks` never had their state, and the
  healthy-and-following verdict was only tested on built snapshots.
- Alerts firing for a real fault: only `AccountsBelowZero` fired (a real condition). The rest were checked
  with `promtool` and read against the metric names.
- A scrape every second for a whole run (it was every 5 s), and hostile clients over a long run.
- Instruction counts (no Valgrind on this machine); `typos`, `machete`, `deny`; the image on Linux and any CI
  build of it; the unstripped profile build of the container.
- The sweep's time on mainnet-size state inside the periodic snapshot.

## 10. Not built

JSON logs; a licence file; pruning code (`docs/operations.md` section 12 says what can be removed by hand); the
conservation residual; testnet, staging and shadow environments (only a template); a live latency round; Tempo
traces; a unhealthy-metric exposed to Prometheus (the compose health check reads `/healthz`; the alert is built
from its parts); a stream disconnect counter (the alert is on gaps); the sealed side's report in `report.json`
when the run ends in an error (the file holds the error only).
