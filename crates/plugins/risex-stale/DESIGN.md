# risex-stale: design

The Stork staleness alert as a plugin: `stork_stale` is on for a price feed while its last observation is older than a
set age. A stale feed stalls the marks of the markets that read it, and with them funding and liquidation, so the alert
is a page. It is the first plugin that raises alerts and no intents; the host's sink writes `alerts.jsonl` on a
transition only and keeps the gauge `shred_indexer_alert{name,subject}`.

## Boundaries

- **Depends on** `rise-plugin`, `risex-state` (`Oracle::feed`, `Oracle::markets_of`, `Feed::stork_timestamp_ns`),
  `risex-abi` (the `ValueUpdate` topic) and `alloy`. Never on `rise-engine`; `scripts/check-layers.sh` enforces it.
- **`Stale: Plugin<D>`** for any `D` whose state is the RISEx `State`; not `CRITICAL` (a dead worker is reported and
  the run goes on), `WANTS_TIME`. No feed ring, so its record needs no `Codec`.
- **`StaleWorker: Worker`** keeps each feed's last observation and the time, and writes no rows (`Output = ()`).
- **Does not open** a file, a thread, a socket or a clock.

| File | Responsibility |
|---|---|
| `src/extract.rs` | `Stale`, `StaleRecord`, the option: the pending-thread half |
| `src/consume.rs` | `StaleWorker`, `subject`: the off-thread half |

## The rule

- **Option:** `stale:max_age_s=<seconds>`, default 60. It is the only option; a refusal names the one it did not take.
- **Stale:** `block_ts * 1e9 - stork_timestamp_ns > max_age_s * 1e9`, in integers, evaluated at each `Time` frame
  after that block's records. Exactly the age is not stale, one nanosecond more is.
- **Never updated:** a feed whose `stork_timestamp_ns` is 0 is not alerted: no `ValueUpdate` was seen for it (a feed
  registered, not one that stopped). A timestamp after the block's is a negative age, not stale.
- **Alert:** `stork_stale`, `Page`; the subject is the feed's number (below), the value its age in whole seconds. It
  is raised at the first `Time` that finds the feed stale and cleared at the first that finds it fresh, each once.

## Invariants

- The worker holds only what `full` and the frames rebuild: the feeds' observations and the time. a rebuild ends with the last
  `Time` the host sent (before the first, `full` ends with `StaleRecord::Now`, the state's time), and the worker
  evaluates at it as at a `Time`. A reset worker is a fresh one, and the set that follows gives it the feeds and the time, so its
  `full_output` (every feed stale at that time) is what it was: a rebuild writes no clear and no second raise.
- After a restart (an empty sink) the start's `full_output` raises each stale feed once, as of the start's time.
- `extract` reads only `&State`, and allocates nothing in steady state (the gate's `stale_extract`).

## Decisions and limits

- **Which feeds:** those a market that is not delisted reads (its index or mark feed). Stork serves feeds the markets
  do not use, and a delisted market reads none, so a stall of those stalls nothing. `extract` and `full` make the same
  test. `SetMarketLock` (a delisting or relisting) decides again the feeds of its market; `PerpsFeedsConfigured` (a
  rebinding) decides again every feed. The state lists no feeds, so `Stale` keeps the set it told the worker to watch
  (rebuilt by `full`). Each is said as `Feed` if a live market names it and as `Unwatched` if none does. The worker drops an
  unwatched feed at the next `Time` and clears its alert there, with the age then; a `Feed` for it first keeps it.
- **Subject:** a feed has no number, only a 32-byte price id. The subject is its first six bytes, big-endian: the id's
  twelve leading hex digits as a number (`printf '%012x'` of the label gives them), below 2^48, so exact in a double
  (JavaScript, jq before 1.7). Two watched feeds with one subject would be one alert, so the first `full` of a run
  panics, naming both ids: the plugin is built before the state is read and cannot refuse after it. A feed that
  comes later with a shared subject is not checked.
- **`note`** takes a log by its first topic (`ValueUpdate`, `SetMarketLock`, `PerpsFeedsConfigured`), whoever emitted it:
  `extract` reads the state, which took the event only from its own contract, so a log from elsewhere only says what it holds.
- Over blocks 27,052,811 to 27,065,178 of the recorded log (`bin/risex-indexer/tests/stale_log.rs`, ignored, needs a
  log) every line of `alerts.jsonl` equals what a pass that reads the state at each block derives, in three runs: the
  default age raises nothing (a feed is never two seconds old), an age of 1 s raises each of the 106 feeds once and
  clears none (none is unwatched), and with Stork's updates of four feeds held back for 30 to 140 blocks (the time
  stands still, the price does not move) the default raises the three that pass 60 s and clears them on resuming.
