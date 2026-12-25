# Running the indexer

How to run, watch, restart and upgrade `shred-indexer serve` (and, by hand, `run`). Written from the code
(`bin/risex-indexer/src`) and from running the image against mainnet (`docs/audit/2026-11-operations.md`,
`docs/audit/2026-11-one-command-service.md`). `docs/architecture.md` and the crates' `DESIGN.md` files are the longer story.

## 1. What it is, in operating terms

One process, `shred-indexer serve`, configured by environment variables, with one volume at `/data`. It follows RISE
mainnet: it catches up from sealed blocks, then applies shreds as they arrive; every 600 sealed blocks it writes the
sealed state to `/data/state.snap`; it keeps the event log (`/data/log`) and, when `API__LISTEN` is set, serves the account history from it. The account index
that service reads is built by a second process on the same volume (the `index` service of the compose file, the `index`
container of the chart): `INDEX__ENABLED`, the builder on a thread of this process, is off by default (below). One port, 9090, serves `GET /livez`,
`GET /healthz` and `GET /metrics` (Prometheus).

It is a single instance: two processes on the same `/data` are refused (a lock file).

**A stop on a cause does not end the process.** It parks: alive, running nothing, `/healthz` says why (section 2).
So a supervisor that restarts on exit (Kubernetes, compose `restart: unless-stopped`) never restarts it into the
same cause. What does exit is a process that could not start (an endpoint that answers another chain) or a run that
ended by itself without a cause; the next start resumes.

## 2. Run it: `serve`

```bash
docker build -t shred-indexer:local .
docker compose --env-file deploy/env/mainnet.env -f deploy/compose.yaml up -d      # the stack
docker compose -f deploy/compose.yaml logs -f indexer                                # what it is doing
curl -s localhost:9184/healthz                                                       # importing, starting..., ok
docker compose -f deploy/compose.yaml restart indexer                                # resumes; never imports again
# the stack also runs `index`, the account index builder, as a process of its own
```

Nothing has to be in the volume. An empty `/data` imports the chain's state at its newest block from `RPC__HTTP_URL`
(about 70 s on an archive node, under four minutes on the public endpoint), then catches up and follows. That import has
no relayer fee tiers: storage cannot list them, and `serve` has no setting for a list of relayers. Nothing the service
computes reads them (only the audit's `statediff` compares them), and `risex-audit bootstrap --relayers` writes a
snapshot that has them.

| Variable | Default | Meaning |
|---|---|---|
| `APP_ENV` | `mainnet` | selects `config/<APP_ENV>.toml` and `config/versions.toml`; only `mainnet` exists, any other value is an error at start that lists what an environment needs |
| `RPC__HTTP_URL` | required | sealed blocks and the import's storage reads (an archive node, or the public endpoint) |
| `RPC__WS_URL` | required | the shred stream |
| `DATA__DIR` | `/data` | everything it writes: `log/`, `state.snap`, `out/`, `recovery.json` |
| `LISTEN__METRICS` | `0.0.0.0:9090` | `/livez`, `/healthz`, `/metrics`: no authentication, do not publish |
| `MONITOR__ENABLED`, `MONITOR__SHARDS` | `true`, `1` | the liquidatable-account monitor (1 to 256 shards) |
| `PARTITION` | `0/1` | `K/N`: this process follows the route keys with `key % N == K` (an account's registry index, for the monitor), `N` at least 1 and `K` below it; anything else is an error at start, and so is a misspelt name that starts with `PARTITION`. Run one process for each `K` of `N` to scale out (section 17) |
| `PLUGINS__ENABLED` | unset | plugins to run by name, comma-separated (`run --plugin`); a plugin's options follow its name after a `:` and keep their own commas (`drift:raise_bps=100,clear_bps=50,blocks=5,stale` is two plugins); a name that is not known is an error at start. `risk` is what `MONITOR__ENABLED` turns on. `funding`, `limits` and `delist` are keepers, dry-run: they write intents to `out/intents.jsonl` (`funding`: settle a market's funding once its hour has passed; `limits:move_bps=500`: sync the collateral manager's withdrawal limits once its TVL has moved that many basis points from the one they were derived from; `delist:batch=50`: settle the positions left in a delisted market, that many users at a time). `stale` (an alert `stork_stale`, a page, while a Stork feed is older than `max_age_s` seconds, default 60) and `drift` (an alert `book_drift`, a warning, while a market's impact mid has been more than `raise_bps` (100) basis points from its index for `blocks` (5) blocks, until it is under `clear_bps` (50)) write `out/alerts.jsonl`, as does `rules` (no options; a page named after the rule with `_` for `.`, `account_spot_not_negative`, while a protocol rule that is cheap to ask is broken for an account a transaction touched: section 2; the other rules wait for the periodic snapshot), and `shred_indexer_alert{name,subject,severity}` is 1 while an alert is on (`severity` is `Page` or `Warn`). `book_drift`'s subject is the market id; a rule's is the account's user id; `stork_stale`'s is the first six bytes of the Stork price id read as a number, so `printf '%012x' <subject>` gives the id's first twelve hex digits (the feed ids are the `indexPriceId` and `markPriceId` of the oracle's `PerpsFeedsConfigured` events). Two watched feeds that share those six bytes end the start with an error naming both. `airdrop` is for `replay` only: `run` and `serve` refuse it by name. Each file is made at its first line |
| `FEED__PATH`, `FEED__SIZE_MB` | unset (no feed), `64` | the monitor's feed ring (section 15); put it on a memory volume |
| `INDEX__ENABLED` | `false` | the account index builder on a thread of this process. **Off**: it was not shown to leave the live loop alone (`docs/audit/2026-11-one-command-service.md`), so `shred-indexer index --log /data/log` runs as a second container instead. Never both: one writer of the store. Its metrics (`shred_indexer_index_*`) are not published by the indexer while it is off: the `index` process serves them (`--metrics`, section 8). The `index` service starts whatever `INDEX__ENABLED` says, so with `true` compose is started with `up -d --scale index=0` on every `up -d` (it removes a running `index`, and a plain `up -d` creates it again; `stop index` lasts only until the next `up -d`; the helm chart's sidecar is `indexSidecar.enabled`). The `index:9091` scrape target goes with the `index` service: with `INDEX__ENABLED=true` remove it from `deploy/prometheus/prometheus.yml`, or `IndexerDown` fires for it and does not resolve |
| `API__LISTEN` | unset (no service) | the account history service (section 16), for example `0.0.0.0:8080`; its port answers `503 starting` until the index is a store and the writer has opened the log (its segments directory or its open segment; looked at every 500 ms, then the open: it ends about 0.9 s after the index becomes readable, for a log of 19,000 one-block segments beside a small index; the index's open adds its own cost: what a builder's pass adds is measured, and its log is capped (`docs/audit/2026-11-index-store.md`, section 10), what grows with the index is not measured), and while an open of the log fails (retried after 0.5 s, then twice as long each time up to 60 s); `shred_indexer_history_serving` (section 8) is 0 for all of that and 1 once it answers |
| `RECOVERY__REIMPORT`, `RECOVERY__REIMPORTS_PER_DAY` | `false`, `3` | what a stop on a cause does (below) |
| `RUST_LOG` | `info` | the log filter; one that does not parse is an error at start |

A variable that is set but invalid (`MONITOR__SHARDS=0`, `FEED__SIZE_MB=abc`, `APP_ENV=testnet`) ends the start with an
error that names it; nothing falls back to a default. Each variable also has a flag of the same name in kebab case
(`--monitor-shards`), which wins over it. The snapshot interval, queue sizes and the health limits are `run`'s defaults:
they are not settings of `serve`. `API__LISTEN` needs the index: with `INDEX__ENABLED=false` the history port stays `503
starting` until a process builds `log/index` (the `index` container). A damaged sealed segment header or open file keeps it there
until repaired: each failed open reads the headers up to the damaged one, which takes at most what a healthy open does (406 to 429 ms for
a log of 19,000 one-block segments, measured beside a small index; the index's open adds its own cost: what a builder's pass adds is measured, and its log is capped (`docs/audit/2026-11-index-store.md`, section 10), what grows with the index is not measured here); the retries
double to 60 s apart, on those figures about 0.7 % of a core at the cap, and the service starts up to 60 s after the
repair. One flag has no variable on purpose and is hidden from `--help`: `serve --on-error=continue` records a cause and
goes on past it with the state condemned, for verifying a build against a chain whose state it cannot yet carry (section
6); never for a deployment. A block whose parent is not the last one applied stops the run even then.

### What a start does

`/data` is read first. The state on disk is the newer of `state.snap` and what the event log can replay.

| State on disk | `/data` | Recorded stops above that state | What happens |
|---|---|---|---|
| none | empty (nothing but the lock and `log/index`, which an earlier run's builder leaves: it holds no state) | | **import**, then run |
| none | anything else in `log/` | | **parked**: not imported over what is there; a person looks |
| a state | | none | **resume**: catch up from it, then follow |
| a state | | one or more, `RECOVERY__REIMPORT=false` | **parked** on the first of them |
| a state | | one or more, `RECOVERY__REIMPORT=true`, fewer than `RECOVERY__REIMPORTS_PER_DAY` in the last 24 h | **re-import**, then run |
| a state | | one or more, `RECOVERY__REIMPORT=true`, budget spent | **parked** |

A state written by another reducer (another state revision) is not damage: `serve` keeps it as
`state.snap.written-by-<reducer>` and imports again, outside the re-import budget; `run` without `--import` refuses it, naming both
reducers. Anchors in `log/` are read by any build of the same contracts tag and state revision; an anchor of another revision is
no damage either, and its range has no state for this build (section 17).

A start uses a state only under the config it was imported with: the eleven contracts the state acts on, the collateral tokens
and the spot tokens it follows, with their decimals, must be `config/mainnet.toml`'s `[emitters]`, `[tokens]` and `[spot_tokens]`. A state that differs (a token listed
since, an address that moved) is refused like another reducer's, but not at the same point. Another reducer's snapshot and
anchor are set aside (ignored, and left where they are) when they are read, and an older snapshot of this build that fits, outside
every range of the log, is then taken. A snapshot of another config is set aside when it is read; the log's state is checked when it
is chosen, and no older snapshot takes its place: a run from one re-applies blocks the log already holds, recorded under the config
the log's state is refused for, and the writer keeps the log's copy of them. A snapshot inside a range of the log (up to its last
block, such as one `risex-audit bootstrap --block` wrote) is the log's state only if the anchor of that range is this config's
too, which the start reads once and checks: if it is not (another config's, or another reducer's) the snapshot is set aside, and
the start refuses it naming its block, the log's last block and the anchor, so a bootstrap for a config release is made after the
log's last block (`run` says which). The start refuses, and `serve` imports at the tip. So beside a log that cannot give a state
either kind fails the start naming the snapshot set aside and the log, and beside a log whose state fits the snapshot is not used,
whatever its block: the run's next snapshot replaces it and it is not kept, as another reducer's is. A snapshot that is there and
cannot be read (another `SCHEMA_VERSION`, a checksum, a cut file, a permission) is damage, not a refusal: with no state to start from
instead the start fails leading with its path and why (`serve` parks with it as the reason), and `run --import` does not import over
it, as it does not over a damaged log; with the log's state to start from it is set aside with a warning. When the refusal
leaves no state to start from, `serve` keeps the snapshot as `state.snap.config-changed-<block>`, says what
differs in the log and in `/healthz`, and imports again under the config, outside the re-import budget; `run` without `--import`
refuses it, naming the state refused and what differs. `risex-audit views` checks a snapshot against the config and fails naming
what differs; `backfill --replay` and the other `risex-audit` readers of a snapshot (`shadow`, `shreds check`, `diff-snapshots`,
`whois`, `drop-books`) do not: a history may span a config change, each anchor right under the contracts it was taken with. A
config that changes the tracked list (a token added or removed, a contract moved; not a decimals-only change) also makes the
writer refuse `log/open.rxl`, written for the old list: seal or remove it before that start (section 17, first step).

An import starts from the state it imported or fails. When the log's last state block is past the import's (the node it read is
behind the log, say a lagging replica behind a load balancer), nothing is written: `serve` parks with `the import failed: ...`
naming both blocks and saying the node is behind the log, and `run --import` fails with it. `state.snap` is as it was, and a state
refused is already kept as above. Start again against a node that has caught up: the start finds the same refused state, keeps no
second copy under the same name, and imports. A re-import after a stop (`RECOVERY__REIMPORT=true`) is counted in `recovery.json`
before its import begins, so one a lagging node refuses spends one of the `RECOVERY__REIMPORTS_PER_DAY`: start again once the node
has caught up, with that setting raised for the start if the budget is spent, or when the oldest unit is 24 hours old. The import is
an anchor of the log: the start that follows registers it when it is past the log's last block, and the import registers it itself
when it is at that block (inside the last range, whose anchor is the old config's, which would run on through the run's blocks). A
block that already has an anchor, another reducer's say, is not written over: the import fails saying so, and `state.snap` holds the
import. Move that anchor aside with `serve` stopped (section 17) and start again: the start takes the snapshot, or, inside the range
of an anchor of the old config, refuses it, and `serve` imports again (`run` needs `--import`), which registers the import. Past the
log's last block no anchor is at the import's block (a range of one block would hold it), and a registration by the start that fails
there, for a disk error, is an `error!` (`the own snapshot could not be registered as an anchor`) that the run goes on past, with no
state range for its blocks: a later start registers its own snapshot at its own block (`state.snap` is rewritten every 600
blocks, `serve`'s own cadence; `run` has `--snapshot-every`), so the gap stays, unless the restart comes before `state.snap` is
rewritten: it finds the same snapshot and registers it. Otherwise fill it with `risex-audit bootstrap --block <S>` and
`risex-audit history anchor`, `<S>` being the `block` of that start's `starting state chosen` line. An
import at the log's last block cuts the old config's range at the block before it, so when the builder has indexed up to that block,
`inex` and the history tables no longer lie inside the ranges and it drops and rebuilds them (`what the inexact index
covers is no longer inside the state ranges (an anchor, a stop, a hole in the log or a segment of another contracts
label changed them); it is built again`): the inexact pass again, section 17 gives its cost.

A stop is a block the sealed state could not be carried through (a reducer error, an undecodable log of a contract of ours (a tracked
one that is not a `[tokens]` collateral token), a proxy of ours upgraded to an implementation `config/versions.toml` does not list, a market grid the
order book does not store or that could not be read, a mirror rule broken when a periodic snapshot is due, a block whose
parent is not the last one applied); it is recorded in `log/coverage.json`, so the state in history ends before it, and, when its block is above the
state's (the normal case), the next start finds it above the state and parks, or re-imports within the budget. The last is a block that was neither applied
nor logged (a reorganisation, or forks mixed): the stop is recorded all the same, but a replay has no block of it to meet.
A damaged log with no own snapshot that reads and fits to start from instead (also beside a state of another reducer or config,
which is not imported over it), an own snapshot that is there and cannot be read when nothing else gives a state (the reason leads
with its path), an unreadable `coverage.json` or `recovery.json`, an error of the event log's writer at its open (a damaged
`open.rxl`, or one written for another tracked list: `the run cannot begin: starting the event log: ...`) and a failed import are
errors of the start, and park with the error as the reason: an exit would only be restarted into the same thing. Beside an own
snapshot that reads and fits, a damaged sealed segment of the log is run past with a warning (the snapshot is the start, and the
blocks of the log it re-applies are skipped as known), unless the snapshot is at or past the log's end: then the log is not asked
for a state and no warning is given for damage past a sealed segment's header. A header that cannot be read fails the listing at any
snapshot block: the start warns `the event log cannot be read for a start`, runs from the snapshot, and does not register it as an
anchor (it cannot know that no range holds its block), so the blocks the run writes have no state range from it. A later start
that lists the log registers its own snapshot at its own block (the same one when `state.snap` has not been rewritten since,
which fills the gap), so the gap stays otherwise; `risex-audit bootstrap --block <S>` (`<S>` as above) and
`risex-audit history anchor` fill it. `run` exits with the writer's error as it is.

**A rule is broken.** At each periodic snapshot the run asks a table of rules about the whole state (`risex-rules`), of two
kinds:

- A **mirror rule** says that two values the indexer derives agree. A broken one means the indexer's own state is wrong
  (`mirror rule <id> is broken for <owner>: <what differs>`, cut at 300 characters), so it is a stop like the others: no snapshot is written from that
  state, `run` exits 2 and `serve` parks. The values went wrong at some block since the last snapshot, not at the block named, so
  do not go on from what is on disk: import the chain's state again (`serve` with `RECOVERY__REIMPORT=true`; `run` with `--import`
  and with `state.snap` and `log/` moved aside, since it imports only when it finds no state). Keep the log line and the files
  moved aside: it is a bug of the indexer, to report.
- A **protocol rule** is the contracts' own. A broken one is a fact about the chain, possibly an attack: the run goes on, and
  `RulesBroken` pages. The `error` line `a protocol rule is broken` has the rule, how many owners break it, the first five, and the
  figures of the first.
  Compare `state.snap` with the chain at its own block (`risex-audit views`, `risex-audit spot`): equal
  figures mean the chain broke the rule, different ones that the indexer is wrong.

**Parked.** No run. `/livez` is 200, `/healthz` is 503 `parked: stopped on a cause at block N: <cause>`,
`shred_indexer_parked` is 1 (and `shred_indexer_stopped` where the run stopped, when this process ran one; a start that parks has no run). The process waits for SIGTERM. A stop while
serving goes to the same decision: it parks (or re-imports within budget) and does not exit. What to do:
read the cause in `/healthz` and the log (`stopped on a cause`) and in `out/errors.jsonl`; fix it (section 14 for a
contracts upgrade); then delete the container or pod. The next start finds the same stop above the state and
parks again until you either set `RECOVERY__REIMPORT=true` (the state is then imported past the stop) or remove
the stop from `log/coverage.json` once the reducer can carry the state through it.

**Re-import** (`RECOVERY__REIMPORT=true`). Keeps the stopped state as `state.snap.stopped-<block>` (a link; delete it
when you no longer need it), imports the chain's state at the newest block into `state.snap`, counts the import in
`recovery.json` (written before the import begins: one that dies half way is spent), counts
`shred_indexer_reimports_total`, logs at `error` (`importing the chain's state again after a stop on a cause`), and
runs from it. The blocks between the stop and the import are a hole in the log (section 19), which
`shred-indexer backfill` (section 18) can fill later; history keeps its ranges honest and does not claim state
through the stop. If the cause comes back (a change in the contracts the reducer cannot follow), the budget (default
three imports in any 24 hours, persisted in the data directory so a restart does not reset it) ends the loop: the
service parks.

**Stopping.** SIGTERM ends the process in every phase, within the 90 s grace period: while importing at once
(nothing was written; the snapshot is written whole or not at all, at the end of the import), while following after
the run's drain (up to 60 s, then the snapshot), while parked at once. Then the index builder, then the history
service. The next start resumes.

### By hand: `run`

`run` (sections 5 to 7) needs a state to start from, one imported under the config it runs with (section 2): `--snapshot`,
the event log's own history, or `--import`, which does what `serve` does on an empty volume. A snapshot can also be made with `risex-audit
bootstrap` (15 to 25 minutes):

   ```bash
   docker run --rm -v shred-indexer-mainnet:/data --entrypoint risex-audit shred-indexer:local bootstrap \
     --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json \
     --rpc https://archive.rpc.risechain.com --block <BLOCK> --out /data/state.snap
   ```

   After a config release `--block` must be after the last block of `log/`: a snapshot inside the range of an anchor of the old
   config, the log's last block included, is refused (`run` names the block). `bootstrap` exits 1, and writes no snapshot, when a
   book failed to import. It takes `/data/state.snap.lock` first, so it is refused while a run holds that snapshot: stop the service
   before bootstrapping into its volume.

A normal start logs `starting state chosen`, `serving /livez, /healthz and /metrics`, `running from the start state` (saying where it came from: the snapshot, the log or the import),
`shred stream connected`. `/healthz` answers `200 starting: N blocks behind` while it catches up from the
snapshot, then `200 ok` from the first block sealed from shreds. Catch-up applies sealed blocks from their
receipts: about 16 blocks a second over the public endpoint (measured), against a chain that makes about one, so
a state a day old takes about an hour and a half to catch up; a restart after a short stop is quick. The first
figures for the two invariant gauges (below) appear after the first periodic snapshot, 600 sealed blocks in.

## 3. What must exist on disk

| Path (in the image) | What | Made by |
|---|---|---|
| `config/<env>.toml`, `config/versions.toml` | chain id and tracked addresses; which contracts version from which block | in the repository (mainnet only) |
| `audit/roots.toml`, `audit/layout/layout.json` | storage roots and layout, so marks the reducer cannot know are set from storage | in the repository |
| `/data/state.snap` | the state to start from, and where the run writes its periodic and final snapshots | `risex-audit bootstrap`, then the run |

## 4. The data directory (`/data`)

| Path | What | Grows |
|---|---|---|
| `state.snap`, `state.snap.lock` | the sealed state, rewritten every 600 blocks (temporary file beside it) | stays about 4 MB at the measured size |
| `state.snap.stopped-<block>`, `state.snap.written-by-<reducer>`, `state.snap.config-changed-<block>` | `serve` keeps the snapshot aside before it imports again: of a state that stopped on a cause at `<block>` (a re-import), that another reducer wrote, or that was imported under another config (`config-changed-<block>` is also the name of any in-range refusal: a snapshot inside the range of an anchor of another config or of another reducer; `<block>` is the block of the first state refused: the own snapshot's when it was refused, else the log's; the file kept is `state.snap` as it was, or nothing when absent); a link, or a copy where a link cannot be made, and one already kept stays | one for each stop, re-import or config change; delete one when you no longer need it |
| `recovery.json` | `serve`: when it imported again after a stop, so that a restart finds a spent budget (`RECOVERY__REIMPORTS_PER_DAY` in 24 hours) spent; written before an import begins | rewritten at each re-import |
| `out/report.json` | `run` only (`serve` writes none: its figures are in the log and `/metrics`): the report, the JSON printed at exit; after a run that ended in an error, `{"error": "..."}` | rewritten at each end |
| `out/errors.jsonl`, `out/inexact.jsonl` | reducer errors and inexact marks of the sealed side | with errors |
| `out/verdicts.jsonl` | the monitor's changes, one JSON line each (`--monitor-out`); a full set (a start, a rebuild, after a drop) is a line for each unit not healthy with `"full":true`, or the one line `{"block","full":true,"shard","tx"}` when its worker has none, so that a reader can drop the units it held of that shard | with liquidation changes |
| `log/segments/<first>-<last>.rxl`, `log/open.rxl` | the event log: sealed segments of 1,000 blocks, and the one being written. A segment put back by hand keeps its name, `<first>-<last>.rxl` with no padding and no sign; a misnamed one (`007-010.rxl`, `+7-10.rxl`) is warned of and not read | see section 12 |
| `log/snapshots/*.snap.zst` | history snapshots, every 3,600 blocks (`--history-every`) | see section 12 |
| `log/anchors/*.snap` | the state the log can replay from: imported from the chain, or the run's own start snapshot, which it registers when no state range holds its block. An anchor put back by hand keeps its name, `<block>.snap` with no padding and no sign; a misnamed one (`007.snap`, `+7.snap`) is warned of and not read (when the anchor of that block is not listed too, the ranges that start at it have no start) | one per start that registers |
| `log/coverage.json` | the stops: where the state in history ends (section 2), written by the live run, `backfill --replay` and `risex-audit history snapshots` | one entry for each stop |
| `log/snapshots/checked.json` | for each anchor, the block of the last history snapshot a checked fill (`backfill --replay`) wrote, where the next one resumes, and the reducer build that wrote it | stays small |
| `log/LOCK`, `log/history.lock`, `log/backfill.lock` | `LOCK`: the writer's lock, held for its whole run by the live run, `backfill --replay`, `risex-audit history anchor` and `history snapshots`, and `risex-audit log pack`, so a second one is refused; `history.lock`: held for a moment around each rewrite of `coverage.json` and `checked.json`; `backfill.lock`: one `backfill` at a time (a fetch runs beside the live run, a replay does not) | empty files |
| `log/index/` | the index store, if `shred-indexer index` is run | see section 12 |

## 5. The flags that matter

| Flag | Default | Meaning |
|---|---|---|
| `--snapshot`, `--out-snapshot` | | where to start from, where to write |
| `--snapshot-every` | 600 | sealed blocks between snapshot writes; also how old the account check gets |
| `--on-error` | `stop` | `stop`: a cause ends the run (exit 2), nothing saved. `continue`: record it, go on, condemn the state (nothing more is saved, and `run`'s exit is never 0: `report.condemned`), except that a block whose parent is not the last one applied still stops the run: for verification only |
| `--log`, `--history-every` | none, 3,600 | the event log; history snapshots |
| `--monitor`, `--shards`, `--monitor-out` | off, 1 | the liquidatable-account monitor |
| `--plugin`, `--partition` | none, `0/1` | the plugins (`risk`, `funding`, `limits`, `stale`, `drift`, `delist`, `rules`; `airdrop` only for `replay`), as `PLUGINS__ENABLED`; the share of the route keys this process follows (section 17) |
| `--feed`, `--feed-size` | off, 64 MiB | with `--monitor`: every update the monitor publishes is also written once into a ring in this file, for readers in other processes (section 15) |
| `--layout`, `--roots` | none | together: marks set from storage |
| `--metrics <addr>` | off | the endpoint of `run` (`serve` always has one, on `LISTEN__METRICS`); compose publishes it on localhost only |
| `--health-shred-silence` | 30 | seconds without a shred, while blocks seal from receipts, before `/healthz` says 503 |
| `--seconds` | none | stop after this long (tests) |

The endpoint has no authentication and no TLS: it binds `127.0.0.1` unless told otherwise, reads at most 4,096
bytes of a request within 2 s, serves 16 connections at once and closes after each answer. Do not publish it.

## 6. Restart: what to do after each way a run ends

The rows below that read `out/report.json` are `run`'s: `serve` writes none, so after a `serve` that has exited read its log, and the series Prometheus stored for the figures (`/metrics` is gone with the process).

Stopping: SIGTERM or Ctrl-C asks for a stop; the run keeps applying the shreds of the block pending is in and
fetches sealed blocks until what pending holds is sealed (up to 60 s), then writes the snapshot. A second signal
ends the wait (exit 3). Compose waits 90 s.

| How it ended | Exit | What is on disk | What to do |
|---|---|---|---|
| Clean stop | 0 | final snapshot at the last sealed block | start again |
| Errors were recorded, the run went on past a cause (`--on-error continue`), pending differed from sealed at the end, the stream was lost, fewer than half of the blocks after catch-up sealed from shreds, the run stopped before a block sealed from shreds, or a plugin's output did not reach its consumer (a worker or consumer thread of a plugin ended or panicked, or a write of its output failed) | 1 | final snapshot written, none from the first cause on when `condemned` is set | read `out/report.json` (`condemned`, `stream_closed`, `reducer_errors`, `states_equal`, and for the plugins `monitor.shards_dead`, `monitor.panicked`, `monitor.consumer_gone`, `monitor.consumed.write_errors`); usually start again |
| **Stopped on a cause** (a reducer error on the sealed state, an undecodable log of a contract of ours, a proxy of ours upgraded to an implementation `config/versions.toml` does not list, a market on a grid the order book does not store or could not be read, a mirror rule broken when a periodic snapshot is due (section 2), a block whose parent is not the last one applied, which stops under `--on-error continue` too) | 2 | **no** final snapshot; the last periodic one stands (up to 600 blocks old); `report.stopped_on` names the block and transaction (none for a mirror rule: `tx_index` is 4294967295 and the hash zero) | read the log line `the sealed state cannot be trusted: stopping` and `out/errors.jsonl`. Restarting runs into the same cause, except after a block whose parent is not the last one applied (it was neither applied nor logged, so whether a restart meets it again depends on the chain; `serve` parks on its recorded stop all the same) and after a broken mirror rule (the values it compares are built anew at a start, so `run` by hand may go on without meeting it, and `serve` parks on its recorded stop: import again, as **A rule is broken** in section 2 says): fix the cause first (section 14 for an upgrade) |
| The drain did not finish: blocks pending held had not sealed | 3 | snapshot at the last sealed block | start again; `report.unsealed` says which blocks |
| Process error (an endpoint that answers another chain, a snapshot that does not match the chain, a dead worker of a critical plugin (today the risk plugin's monitor shard), a panic) | 1, with `Error:` on stderr | `report.json` holds `{"error": ...}`; no final snapshot | read the error. The last periodic snapshot stands |
| Killed or crashed | n/a | the last periodic snapshot (up to 600 blocks old) | start again: the run catches up from it. With `--log`, the newer of the snapshot and the log's own history is used |
| **Condemned** (`--on-error continue` went on past a cause; not a block whose parent is not the last one applied, which stops) | `run`: never 0, but 1, or 2 or 3 when the end gives it; `serve` told to stop exits 0 | no snapshot is written from the first cause on (`cleared` stands still); `run`'s `report.condemned` names its block and transaction | the state is not one to start from. Start from the last snapshot before the cause. Alert `RunCondemned` (`run` and `serve` both) |

Compose sets `restart: unless-stopped` for `serve`, which is safe because a stop on a cause parks (section 2) and
does not exit. For `run` by hand a supervisor must not restart on exit 2: a restart loop would hide the cause.

A restart from a snapshot of an old block is not a fault: `/healthz` says `starting` until the first block seals
from shreds.

## 7. Exit codes

`run`'s: 0 clean; 1 errors recorded, the run went on past a cause (`--on-error continue`: `report.condemned`), pending
differed from the sealed state at the end, the run stopped before a block sealed from shreds, fewer than half of the blocks
after catch-up sealed from shreds, the stream was lost, a plugin's output did not reach its consumer (a plugin's worker or
consumer thread ended or panicked, or a write of its output failed: the report's `monitor.shards_dead`, `monitor.panicked`,
`monitor.consumer_gone` and `monitor.consumed.write_errors`), or the run failed to start or ended in an error; 2 stopped on a
cause (a reducer error, an undecodable log of a contract of ours, an upgrade of a proxy of ours to an implementation
`config/versions.toml` does not list, a market on a grid the order book does not store or could not be read, a mirror rule
broken when a periodic snapshot is due, or a block whose parent is not the last one applied, which stops under `--on-error continue` too), no snapshot written; 3 the drain did not
finish (the snapshot is of the last sealed block). `serve` told to stop exits 0 whatever its report says (a stop on a cause
parks it). `follow`, `scan`, `replay`, `backfill` and `index` have their own (see `--help`; `index --once` prints its report and exits 1 when the
inexact pass failed, the newest anchor was damaged or the anchors cannot be listed, which a range set aside is not: section 17; a standing `index` does not exit for a pass that failed, it counts it, section 8); `api` exits 0 when told to stop and 1 on an error.

## 8. The metrics

All `shred_indexer_*`; the list is a table in `bin/risex-indexer/tests/metrics.rs`, and
`scripts/check-metrics.sh` fails when the dashboard or the rules name one that is not there. Figures from the
pending thread (marked *tick*) are copied every 5 s: up to 5 s old.

| Metric | Bad value means |
|---|---|
| `stream_malformed_total`, `stream_rpc_errors_total` | the endpoint sends frames that are not shreds, or rejects the subscription |
| `stream_first_copies_differing_total` | the endpoint sent two different first shreds of one block |
| `stream_missing_state_changes_total` | shreds delivered without the text of their `stateChanges` to a run that settles marks from it (the layout files are given; 0 in a run without them): a frame the endpoint sent without it, or one only the two-pass parse could read. The marks such a shred raised are given up, and counted in the report's `exact_unpatched`. 0 is what a healthy endpoint gives |
| `stream_gaps_total` *(tick)* | the stream skipped or reconnected |
| `stream_connection_bytes` (gauge) | bytes on this connection; resets at every connect, so a gauge |
| `since_shred_seconds`, `since_sealed_seconds` *(tick)* | no shred for that long: the stream is silent, or the chain is; no sealed block for that long while shreds arrive: the sealed node is behind or hung |
| `orderer_*_total` *(tick)* | `rollbacks`: pending differed from a sealed block; `broken_blocks`: a shred was missing; `timestamp_mismatches`; `seals_from_receipts` rising while `seals_from_shreds` is flat: pending is not ahead |
| `blocks_sealed_total` *(tick)*, `pending_tip_block`, `next_sealed_block`, `cleared_block` | the three blocks: pending is at the tip, the sealed side at `next_sealed`, its checks passed `cleared`. `cleared` flat while `next_sealed` moves: the run is condemned |
| `stopped`, `stopped_block`, `condemned`, `condemned_block` | 1: see section 6 |
| `sealed_backlog_messages`, `sealed_backlog_max_messages` *(tick)* | the sealed side is behind; 1,024 is a full queue, which stops pending |
| `pending_errors_total` | transactions in shreds that pending could not apply (they may roll back) |
| `fetch_timeouts_total`, `fetch_errors_total`, `fetch_stalled_max_seconds` | the JSON-RPC endpoint; the stall maximum never falls until restart |
| `log_written_total`, `log_dropped_total`, `log_skipped_known_total`, `log_segments_sealed_total`, `log_gaps_total`, `log_failed` | `dropped`: the writer's queue was full; `failed` 1: the writer hit an I/O error and stopped |
| `monitor_queue_overflows_total{plugin}`, `monitor_shard_overflows_total{plugin}`, `monitor_shard_resets_total{plugin}`, `monitor_suspect_periods_total`, `monitor_dead` | the named plugin dropped messages (its consumer's queue was full) or frames (a worker's queue was full), or rebuilt a worker that fell behind: three series for each plugin that is on, 0 from the start; `monitor_dead` 1 is the critical plugin's (risk's) dead shard and ends the run with an error; at the default of one shard that worker is a direct call, so its death is the pending thread's panic (the run ends with the error `the pending thread panicked`) and `monitor_dead` stays 0. `suspect_periods` has no label and counts the times the state became suspect, once whatever the number of plugins; in a run that went on past a cause (`--on-error continue`) the doubt lasts through rollbacks, so a rollback adds no period and no `{"suspect":null}` line to `--monitor-out` |
| `plugin_dead_total{plugin}` | workers of a plugin that is not critical (`funding`, `limits`, `stale`, `drift`, `delist`, `rules`) that died: the run goes on without them, and the keys they followed are no longer followed (a dead `stale` raises no more alerts). 0 from the start for each plugin that is on, so a first death is an increase. Restart the process: every worker is rebuilt from the state at start. `/healthz` says 503 until then |
| `feed_frames_total`, `feed_words_total`, `feed_lost_total` | the feed's ring (`--feed`): frames and words written (0 without a feed); `lost` above 0: an update did not fit a frame, and every reader stops at its marker (the run goes on) |
| `feed_full_written_total`, `feed_full_skipped_total`, `feed_full_failures_total`, `feed_full_block` | the full set beside the ring (`--feed-full-every`): written, skipped because the write before still ran, failed; and the block of the last one. `block` far behind the sealed block: readers that start late wait (section 15) |
| `snapshot_failures_total` | a periodic snapshot write failed (an error or a panic of the write) |
| `history_snapshot_failures_total` | a history snapshot write (`--history-every`, under `log/snapshots/`) failed (an error or a panic of the write) |
| `importing`, `parked` (gauges), `reimports_total` | `serve`'s phase (section 2): importing the chain's state, parked with a cause, imports made after a stop |
| `history_serving` (gauge), `history_refresh_failures_total`, `history_internal_errors_total` | the account history service's (`API__LISTEN`, section 16), published only by a process that has one (none, with `API__LISTEN` unset): `serving` is 0 while its port answers `503 starting` (waiting for the writer to open the log and for the index to be a store, or an open that keeps failing: the `warn` line `the history service cannot open the log yet` says why; or a refresher that did not start: the `error` line says so) and 1 once it answers; `refresh_failures` counts reopens of what it reads that failed (one every 2 s while a cause stands), which leave it answering from the set of the last good one; `internal_errors` is the number `/v1/status` reports as `errors.internal`, read at each scrape: one figure, counted once in the read layer, of the reads that failed internally (its own failure and not the caller's; the `500 internal` row of section 16 lists the causes). A request answered `500` is also logged at `warn` (`internal error`, with the path and the cause), so the figure rises with the requests that touch the damage; a read that its request gave up on (`504`) and that then fails internally is counted too, with no `500` and no line |
| `index_passes_total`, `index_failures_total`, `index_covered_block` | the index builder's, from whichever process builds: the `index` process's own `/metrics` (`index --metrics`; compose and helm: port 9091, the only `shred_indexer_` series it serves), or the indexer's with `INDEX__ENABLED=true`; the other publishes none, so there is one series of each. Passes done and failed (it retries at the next one; a rising `failures` is in the log as `an index pass failed`, or as `the inexact pass failed`, `the newest anchor cannot be read` (a damaged one) or `the anchors cannot be listed`, a pass whose event index was built and counts as done too; a range set aside is neither, section 17), and the highest block the index covers |
| `markets`, `markets_without_mark` *(tick)* | markets whose feeds are stale: the oracle is down for them; the RISEx glue's gauges, 0 before the first tick |
| `accounts_negative_equity`, `accounts_unknown`, `accounts_checked_block` | **as old as the last periodic snapshot** (up to `--snapshot-every` blocks, 600): accounts whose Cross balance or an Isolated position's balance is below zero (settled collateral alone below zero is normal for an account with open positions), accounts whose risk is unknown, and the block counted at; the first two are the RISEx glue's gauges; all three are 0 before the first snapshot |
| `rules_broken`, `rules_unknown` | as old as the last periodic snapshot too, the RISEx glue's, 0 before the first: how many times a protocol rule that pages is broken, one for each rule and owner (section 2; the log names them), and the answers the state could not give (no mark, a dropped book), of every protocol rule. A negative balance is not in the first: it is `accounts_negative_equity` |
| `shred_to_applied_seconds` *(tick)* | a histogram, bounds 8 µs to 4 s; a bucket that straddles a bound counts above it: never lower than the truth |
| `ticked_age_seconds`, `uptime_seconds`, `build_info` | how stale the *(tick)* figures are; the version and contracts tag |

## 9. `/livez` and `/healthz`

`/livez` is 200 whenever the process answers, in every phase (importing, parked): it is the liveness probe, so a pod that
is importing or parked is not killed. `/healthz` is the readiness probe. In `serve` it says `503 starting: choosing the starting
state`, `503 importing the chain's state` (and, for one that repeats an earlier, in parentheses why: after a stop on a cause, or
the state on disk was written by another reducer or imported under another config), `503 parked: <cause>`, and once a run is going:

`200 ok`, `200 starting: N blocks behind` (catching up: not a fault), or `503` with one reason per line:
the run stopped on a cause; the run is condemned; the event log failed; a critical plugin's worker is dead (today a risk monitor shard; never at the default one shard, where a direct worker's death is the pending thread's panic and ends the run); a plugin's worker is dead (the run goes on without it); the pending
thread has not made its copy for 30 s (stuck, judged only after the first block sealed from shreds); no shred for
`--health-shred-silence` while blocks seal from receipts (judged from the start: shreds arrive during a
catch-up too, so a `--ws` that never delivers is unhealthy at once); the sealed side took no block for 60 s while
shreds arrive (its node is behind or hung). A halted chain, with no shreds and no sealed blocks, is not a fault.

## 10. The alerts (`deploy/prometheus/alerts.yml`)

Each has a `for:` but `ReimportedAfterStop`, a notice that fires on the import (its condition holds for the hour of its window, so a `for:` would filter nothing). A rule over a window keeps firing after the cause is fixed until the window empties of it, which each row says where it is long. What a normal start looks like: the run catches up from its snapshot, receipts are applied while
shreds already arrive (`shred_indexer_since_shred_seconds` is small), the account check shows 0 until the first periodic
snapshot, and `/healthz` says `starting`.

| Alert | First thing to check | On a normal start |
|---|---|---|
| `IndexerDown` (1 m) | `docker compose ps`; the exit code; it also fires for the `index` process's endpoint (`instance` `index:9091`, or the pod's `index-metric` port), which is how a builder that is down is seen | the compose start period is 600 s (an import takes up to four minutes on the public endpoint). `serve` binds the metrics port before the lock, the node and any import, so a slow `serve` start never fires it. `run` binds it after the lock and the node and before any import, and Prometheus scrapes every 5 s, so a `run` start whose lock or node takes longer than a minute fires it: check the snapshot is of this chain |
| `PendingThreadStuck` (1 m) | a stack of the process; CPU | not judged before the first block from shreds |
| `NoShredWhileBlocksSeal` (1 m) | the WebSocket endpoint | none: shreds arrive during catch-up; fires at once for a `--ws` that never delivers |
| `SealedSideStalled` (1 m) | the JSON-RPC endpoint: behind or hung | none |
| `ShredStreamGaps` (5 m) | endpoint and network; it resolves up to 10 m after the last gap | none |
| `Rollbacks` (5 m) | the `rollback:` lines; shred and receipt sources; it resolves up to 10 m after the last one | none |
| `RunStopped`, `RunCondemned` (1 m) | section 6 | none |
| `ServiceParked` (1 m) | `/healthz` says why; section 2 | none: a start that parks is not a normal start |
| `ReimportedAfterStop` | the `error` line `importing the chain's state again`; the cause behind it; it resolves 1 h after the import, with nothing to fix | none; it is a notice, with no `for:` |
| `SealedBacklog` (2 m) | CPU, snapshot writes | the catch-up may fill it briefly: that is why it waits 2 m |
| `SealedFetchErrors` (5 m) | the JSON-RPC endpoint | none |
| `EventLogDropping` (1 m), `EventLogFailed` (1 m) | disk space and speed of `/data`; `EventLogDropping` resolves up to 10 m after the last drop; a run of drops leaves a hole in the log once a later block is taken: no state from it to the next anchor or the head (`404 not_covered`) until `shred-indexer backfill` fills it (sections 19 and 18) | none |
| `SnapshotFailures` (1 m) | disk space; it resolves about 1 h after the last failure, when the window empties, so a clean log with the alert still firing is expected after a fix | none |
| `HistorySnapshotFailures` (1 m) | disk space of `log/snapshots/`; the log line `history snapshot write failed`; it resolves about 3 h after the last failure, when the window empties (the next history snapshot is an hour away, and no metric counts a success), so a clean log with the alert still firing is expected after a fix | none |
| `FeedFullSetFailures` (5 m, after two failures within 10 m: a full set is written every 10 sealed blocks, so one failed write is made up for by the next) | `shred_indexer_feed_full_failures_total` rising; the `error` line `feed full set write failed` (the block and the cause): the feed's volume is full (compose's `feed` tmpfs is 2 GiB, and a ring over 1 GiB needs it larger) or not writable. Free or enlarge it; until a set is written a reader that starts late or is lapped has nothing to join from and `watch` loops on exit 1 (section 15), with `shred_indexer_accounts_negative_equity` as the backstop. It resolves about 10 m after the last failure | none: a write due while the last still runs is skipped, not failed (`shred_indexer_feed_full_skipped_total`). Limit: two transient failures less than 5 m apart page briefly, from 5 m after the second until the first leaves the window; two 5 m or more apart never do |
| `FeedFrameLost` (1 m) | `shred_indexer_feed_lost_total` rising; the `error` line `the feed could not carry a record`, once per run: a frame too large for the ring (an account in more than 256 markets) was replaced by a marker, every reader stops at it and exits 1, and the update is missing from what readers see. The run goes on and its state is right; the cure is in the monitor's input, not a restart. It resolves about 10 m after the last one | none: a run without `--feed` has 0 |
| `IndexFailing` (15 m, after two failures within 2 h; not the 1 m of `HistorySnapshotFailures`: one failed pass never pages, and a lasting failure pages 15 m after its second failed pass, whether a pass takes 1 minute or 30 (one that replays a range first can); the limits are a pass over an hour and two transient failures less than about 105 m apart) | `shred_indexer_index_failures_total` (section 8) rising at every pass: the `index` process's own, at its `--metrics` endpoint (compose and helm: port 9091, scraped beside the indexer's, which publishes none), or the indexer's with `INDEX__ENABLED=true`. The log says why (`docker compose logs index`, or the indexer's), and the effect depends on it: `the inexact pass failed` (a range's replay failed, or an anchor in it is damaged; the error names the block and the cause): `inex` and the history tables stop before it, so a state query past it replays from the nearest anchor, slower, and its `inexact` is null; `the newest anchor cannot be read` (a damaged anchor: replace it, section 17; said at every pass) or `the anchors cannot be listed` (`log/anchors/`: the disk): the timelines of the accounts the newest anchor's registry names are missing, the accounts registered before the log began are not found; `an index pass failed` (the error says) or `the index builder panicked`. It resolves about 2 h after the second-to-last failure, when the window holds one (for a cause that stands, about 2 h after the last), so a clean log with the alert still firing is expected after a fix | none: a rebuild's long inexact pass and a range set aside (section 17) are no failure, and one failed pass does not fire it |
| `IndexStalled` (15 m, after an hour of no pass finished, none failed and no new block covered, while segments are being sealed) | the `index` container is up and makes no pass (`shred_indexer_index_passes_total`, `shred_indexer_index_failures_total` and `shred_indexer_index_covered_block` flat; the `index` panels). Two causes. A pass hangs or its thread is gone, and nothing is in the log, since a hung pass says nothing: take a stack of the process (`docker compose exec index`, or the pod's `index` container), then restart it: the index is derived, and the next start resumes what is missing. Or the builder is waiting for a log the writer never opens: the `info` line `the index builder is waiting for the writer to open the log` (section 11) names its `--log`, which must be the indexer's `DATA__DIR` plus `/log` (compose's `index` command, helm's sidecar `args`); a restart repeats the wait. A builder whose passes fail is not this: it is `IndexFailing`'s, and the log says why. It resolves at the first evaluation after a pass finishes, fails, or the covered block moves | none: a healthy builder finishes a pass every minute. A rebuild finishes none for as long as it takes (the whole log: a builder version change or section 17's procedure; every state range: the drop of the inexact index in section 19), but both its passes move `shred_indexer_index_covered_block`: the event pass after each segment it indexes, the inexact pass (about an hour for each million sealed blocks) by indexing the segments sealed meanwhile (about every 17 m on a live chain), so it does not fire while the log is written. A chain halt or a parked indexer seals no segment and does not fire it. Limits: `index --idle` above about 4,500 s (compose and helm use 60 s) pages a healthy builder; a hang while no segment is sealed is not seen until one is; a builder whose passes fail until it hangs pages 1 h 15 m after its last failure; an event pass over a backfill below the index's coverage moves no gauge, so one that runs over an hour (about 10 million blocks: a builder down for days of a backfill; the stacks run it beside `backfill`) pages with nothing wrong |
| `HistoryNotServing` (15 m) | `shred_indexer_history_serving` (section 8) is 0: the history port answers `503 starting` to every request. The `warn` line `the history service cannot open the log yet; retrying, up to 60 s apart` (`docker compose logs indexer`, or the pod's `serve` container) names the cause: a damaged sealed segment header or open file (repair or replace it), or an `index/` the process may not write to (the volume's owner or mount, section 16). The `error` line `the history service's refresher thread did not start: it stays down` says the log opened and the thread that refreshes it could not start: the port stays `503` and the gauge at 0 until the process restarts. Without either line it is waiting for the writer to open the log (an import, or a start that is parked: `/healthz`) or for the `index` process to make the store (`docker compose ps`). It resolves at the first scrape after the service opens, up to 60 s after a repair, with no window (not after a refresher that did not start: only a restart) | the gauge is 0 from the first scrape of a start until the log is open, through the import (under four minutes on the public endpoint) and the `index` process's first pass, which it makes once the log is open (within its `--idle`, 60 s); 15 m is past both, and a start over a volume that has its log and index opens in seconds. A process with no `API__LISTEN` has no series, so the rule does not fire for it. An import of more than about 14 m pages with nothing wrong |
| `HistoryRefreshFailing` (10 m, after failures that span 5 m) | `shred_indexer_history_refresh_failures_total` rising (about 30 a minute while a cause stands); the `warn` line `the handles could not be reopened; the last set stays in use` has the error (the log directory or `index/` unreadable: the volume). The service answers from the set of the last good refresh, so `/v1/status`'s `head` stops and blocks sealed since are `404 not_covered` (section 16); it takes up the next reopen that succeeds, with no restart. It resolves about 5 m after the last failure, when the window empties | none: nothing is refreshed before the service opens, and one failed reopen or a burst shorter than 5 m does not fire it. A fault of 5 to 10 m pages after it is over |
| `HistoryInternalErrors` (15 m, after errors that span 6 m, none more than 10 m apart) | `shred_indexer_history_internal_errors_total` (section 8) rising: the history service answers `500 internal`, its own failure and not the caller's. The `warn` line `internal error` (`docker compose logs indexer`, or the pod's `serve` container) has the path and the cause (a read that its request gave up on, `504`, and that then failed is counted with no line, as section 8 says). For a sealed segment that does not read (`the checksum does not match`; a byte of its body changed on disk, or a copy of the volume cut it short, after the index was built) every request that reads it fails the same way, for good, while `shred_indexer_history_serving` stays 1 and no refresh fails: write a good copy of the segment's file over the damaged one if there is a copy, and otherwise move the file out of `log/segments/`, which leaves a hole in the log: every state request from it to the next anchor or the head is `404 not_covered`, and the index builder drops its whole inexact index and replays every state range, until a backfill (section 18) fills the range (section 19 says what each does; the `500 internal` row of section 16 has the repair). A read that panicked is in the same line and is a defect: restart the process and keep the log line. It resolves 10 m after the last error, when the window empties | none: a normal start answers no request `500`, and a request the caller got wrong is a `4xx` and is not counted. Limit: a fault that answers `500` to fewer than one request in 10 m never pages (the line and `/v1/status`'s `errors.internal` are still there), and a fault of 6 to 15 m pages after it is over |
| `PluginWorkerDead` (1 m, a page) | `shred_indexer_plugin_dead_total{plugin}` in section 8: which plugin; the log line `a plugin worker died` names the worker | none: a worker dies only while running. It stays firing until a restart, as `/healthz` stays 503 |
| `MonitorOverflows` (5 m), `MonitorDead` (1 m) | risk's: its consumer and shard queues; shard count; `MonitorOverflows` resolves up to 10 m after the last drop. Other plugins' drops are on the dashboard by `plugin`, with no alert | the catch-up does not feed the monitor |
| `PluginAlertPage` (1 m), `PluginAlertWarn` (5 m) | the alert's `name` and `subject` in the annotation; the last line for it in `out/alerts.jsonl`. A name that is a rule's is a protocol rule broken: section 2. `account_spot_not_negative` is an available amount below zero; a stored balance alone may be, while the proceeds of a fill wait for their chunk | none: a plugin raises nothing until its condition holds. The first pages, the second is a warning. With `PARTITION` replicas each raise the same alert; the rules take the maximum per `name`, `subject` and `severity`, so it is one alert |
| `MarketWithoutMark` (1 m) | the oracle publisher for that market | marks are of the snapshot's block time until the first block applies; observed 0 at start |
| `AccountsNegativeEquity` (5 m) | `out/verdicts.jsonl`; bad debt or a state error; the gauge is as old as the last periodic snapshot, so it resolves at the first one taken after the account is above zero again (up to 600 blocks, about 10 m) | 0 until the first check |
| `RulesBroken` (1 m) | the `error` line `a protocol rule is broken` (`rule=`, `count=`, `owners=`); section 2 says how to tell the chain from the indexer; the gauge is as old as the last periodic snapshot, so it resolves at the first one the rule holds in (up to 600 blocks, about 10 m) | 0 until the first check |
| `AccountCheckOld` (5 m) | periodic snapshots: `shred_indexer_snapshot_failures_total`, `--snapshot-every` | needs 30 m of uptime |

## 11. Log lines to search for

`RUST_LOG=info` by default. The reducer and the monitor have targets of their own:
`RUST_LOG=info,risex_dapp=debug` shows every reducer error of the pending state (the first of each block is
at `warn`), `rise_engine=debug` the monitor's host.

A `RUST_LOG` that does not parse, and one that is set and empty, are errors at start for `serve` only. Every other
command (`index`, `scan`, `follow`, `run`, `backfill`, `api`, `replay`) takes `info` for one that does not parse and
says nothing; for an empty one it has no filter, and logs nothing. Under compose and helm the `index` container reads
the same value as `serve`, so a bad value is refused by `serve` there.

| Line | Meaning |
|---|---|
| `the sealed state cannot be trusted: stopping`, and under `serve` `the run stopped on a cause` | a cause, or a block whose parent is not the last one applied (even under `--on-error continue`); stopped: `run` exits 2, `serve` parks after `the run stopped on a cause` |
| `the sealed state cannot be trusted` (`warn`), then `the run goes on past a cause` | a cause under `--on-error continue`; condemned |
| `a protocol rule is broken` | `RulesBroken`: the rule, how many owners break it and the first five, at each periodic snapshot (section 2). `a rule that does not page is broken` (`warn`) is the same of a rule that is only counted (`accounts_negative_equity`) |
| `rollback: pending did not match the sealed block` | pending was wrong for a block and was restored |
| `a plugin worker died` | a worker of a plugin that is not critical ended (`plugin=`, `worker=`), once per death: the run goes on without it; restart |
| `worker N of a critical plugin ended: its output stopped` | a worker thread of a critical plugin died (today only risk's, a monitor shard, is critical); the run ends with an error. Never at one shard (`MONITOR__SHARDS=1`, the default): there a dead risk worker is the pending thread's panic, and the run ends with `the pending thread panicked` |
| `the sealed queue is full: pending waits for the sealed side` | pending is held |
| `no shred arrived while sealed blocks advance`, `pending is not ahead` | the stream is silent or lost |
| `sealed block fetch failed`, `sealed side stalled at block N` | the JSON-RPC endpoint |
| `the index builder is waiting for the writer to open the log`, `the writer has opened the log: the index builder starts` | the index builder's (`info`, once each): it makes no pass until `<log>` holds `segments` or `open.rxl`. The first without the second for long is a `--log` that is no log (the process makes nothing and counts no pass), or a run that has not opened it yet (an import) |
| `snapshot write failed`, `history snapshot write failed` | disk |
| `an index pass failed` (`warn`; `error` for a panic: `the index builder panicked`), `the inexact pass failed`, `the newest anchor cannot be read`, `the anchors cannot be listed` | the index builder's, in the `index` container's log or the indexer's with `INDEX__ENABLED=true`: each is counted in `shred_indexer_index_failures_total` and tried again at the next pass; section 10, `IndexFailing` |
| `feed full set write failed`, `the feed could not carry a record` | the feed's: a full set that could not be written (disk), a frame too large for the ring (once per run); section 10, `FeedFullSetFailures` and `FeedFrameLost` |
| `the history service cannot open the log yet; retrying`, `the handles could not be reopened; the last set stays in use`, `the history service's refresher thread did not start: it stays down` | the history service's open and its refresh (`warn`; the last is `error`, once: the port stays `503` until the process restarts): sections 10 and 16, `HistoryNotServing` and `HistoryRefreshFailing` |
| `internal error` (`warn`, with `path` and `error`) | the history service answered a request `500 internal`, its own failure (the `500 internal` row of section 16 lists the causes). One line for each such request, counted in `shred_indexer_history_internal_errors_total`: sections 10 and 16, `HistoryInternalErrors` |
| `the drain ended with blocks unsealed` | exit 3 |
| `following` | the status line, once a minute: counters, p50 and p99 of shred to applied |

## 12. Disk growth, measured

From the development log (`data/mainnet`, read only): 69 segments of 1,000 blocks take 899 MB, so about
**13 MB per 1,000 blocks** (the segments are 15 to 17 MB each; a ten-minute run of the image wrote 11 of 14 to 16 MB). History snapshots are 2.5 MB each (zstd) every
3,600 blocks, about **0.7 MB per 1,000 blocks**; 17 of them are 41 MB. Anchors are 4.2 MB each (3: 12.7 MB).
The index store, `shred-indexer index`, took 776 MB for 74 segments in `data/index-live`: about **10.5 MB per
1,000 blocks**. At the rate the audits saw (about one block a second) that is roughly 1.1 GB, 60 MB and 0.9 GB a
day; check the real rate before sizing a disk.

What can be removed by hand, with the run stopped: history snapshots older than the oldest block anyone will
ask for state at (`log/snapshots/*.snap.zst`: the history reader replays from the nearest earlier one, so
removing old ones only lengthens a replay, and keep the newest); anchors other than the newest one and the ones
a segment range you keep starts from. **Never** remove segments the index or a query still needs, `open.rxl`,
`state.snap` or `LOCK`. No pruning code exists. A segment restored from a backup must keep the name
`<first>-<last>.rxl`, with no zero padding and no sign, and an anchor `<block>.snap` the same: a file that reads as a
range or a block under another name (`007-010.rxl`, `007.snap`) is not read. Every command that lists the log or its
anchors warns of it once, by path, with the right name and the directory (`segments` or `anchors`). The advice
depends on what is beside it: when the listed segments already cover the range the stray claims (or the anchor of
its block is listed), the stray is not needed and is to be removed; when they do not, what the stray holds is
missing, and renaming it to the right name brings it back. A rename replaces a file of that name, so rename only
after the warning says to.

## 13. Adding an environment

None exists for testnet, staging or shadow: only `config/mainnet.toml` has addresses. A new environment needs,
and `deploy/env/example.env` lists: a config with its chain id and addresses; `versions.toml` entries; roots and a
layout for its contracts version; its own endpoints; its own volume (a snapshot is of one chain: a run refuses
another chain's). Copy `example.env` to `deploy/env/<name>.env` and fill it in.

## 14. A contracts upgrade

A log of a contract of ours that does not decode, or an `Upgraded` log of a proxy of ours to an implementation
`config/versions.toml` does not list for that block (`contracts upgraded at block N: <name> now runs <address>, which
config/versions.toml does not list`; an upgrade that adds no event gives only this one), stops the run on a cause
(exit 2). Ours is a tracked emitter that is not a collateral token of `[tokens]`: a token is its issuer's contract, so
its undecodable logs and its own upgrade stop nothing (`Emitters::ours`). To follow an upgrade:
regenerate the ABI (`scripts/sync-abi.sh`), the layout (`scripts/sync-layout.sh <contracts> ["<tag> (<short hash>)"]`)
and the roots (`scripts/sync-roots.sh`) from the new contracts; add the version, from its first block, to
`config/versions.toml`; update the config's addresses if they moved (a state imported under the old ones is refused, section 2: the
next `serve` start imports again, `run` needs `--import`; the writer refuses `log/open.rxl`, written for the old tracked list: seal or remove it first, section 17); rebuild the image; bootstrap a snapshot at
the upgrade block with the new files; start from it. `docs/audit/2026-11-contract-mirror.md` has the mirror's
procedure. The reducer follows one contracts version at a time (`CONTRACTS_TAG`, shown in `shred_indexer_build_info`).

**The layout names its release.** The first word of `audit/layout/SOURCE` is the release tag (`v0.1.33 (623e454d3)`
at the last release): the script writes the one tag that points at the contracts' HEAD with its short hash, and
refuses (asking for the label) when there are none or several, or when the path is not the top level of a git
checkout; pass the label for a tree that is not one. It never writes a commit hash. An import (`run --import`, `serve`
on an empty volume, `risex-audit bootstrap`) is refused unless the block's `[[version]]` entry has `reducer = true`, a
`layout` equal to that tag, and, for every proxy of ours, the implementation it runs in `[version.implementations]`.
So the new entry is written with `contracts = "<tag>"`, `reducer = true`, `layout = "<the new SOURCE tag>"` and the
implementations read from the proxies' EIP-1967 slots and `Upgraded` logs; a release that changed storage must not name
the old tag. The entry's `contracts` tag also joins `risex_state::REDUCED_TAGS` (oldest first) and becomes
`CONTRACTS_TAG`: `risex-config/tests/versions.rs` fails unless the reducer entries' tags equal `REDUCED_TAGS` and the
newest entry's equals `CONTRACTS_TAG`. `risex-audit bootstrap` reads that file from `--versions` (default
`config/versions.toml` of the working directory).

**Re-label the older entries.** Regenerating the layout leaves every older entry whose `layout` still names the old
tag refusing imports at its blocks, until someone has confirmed that the new layout reads that range and has
changed the entry's `layout` to the new tag (the `v0.1.30` to `v0.1.32` entries name `v0.1.33` because what
changed since was padding, a new namespace or a new mapping). The check, per entry: before regenerating, make a fresh import at a block of the range
with the old files (`risex-audit bootstrap --block <block> --out old.snap`); after regenerating and changing the
entry's `layout`, import the same block again (`--out new.snap`); `risex-audit diff-snapshots old.snap new.snap
--out diff.jsonl` must print `"different": {}`. If it does not, the new layout does not read that range: keep the
entry's `layout` as it is and import there with the old layout files.

## 15. The feed

`--feed <path>` (with `--monitor` or `--plugin risk`) makes the monitor write every update its publisher emits into a ring in a
shared-memory file; another process on the same host reads it with no cost to the indexer beyond one copy of each
update. In the compose file the ring is `/feed/updates.ring` on a tmpfs volume (`<RISEX_VOLUME>-feed`) that the
`watch` service mounts read-only. The format and the rule are in `crates/rise/rise-feed/DESIGN.md`.

- **The writer never waits and cannot fail the run.** The file is created before any thread starts: an error
  creating it ends the start. After that a frame that cannot be written (an account in more than 256 markets) is
  counted (`shred_indexer_feed_lost_total`, logged once, the `FeedFrameLost` alert) and marked in the ring: every reader stops at the marker,
  the run goes on. Without `--feed` nothing changes: the report and the status line do not mention a feed.
- **Counters:** `shred_indexer_feed_frames_total`, `shred_indexer_feed_words_total`, `shred_indexer_feed_lost_total`
  (section 8); the status line adds `feed_frames= feed_words= feed_lost=` when a feed is on.
- **Size:** `--feed-size` (default 64 MiB, rounded up to a power of two). On the mainnet replay the default flush
  (every 32 transactions) wrote 194 KB a second, so 64 MiB holds about six minutes; flushing after every
  transaction is nine times that. A reader that falls that far behind is lapped.
- **A reader may start at any time, and recovers from a lap, without the indexer restarting.** The first frames
  of a run are the opening set, so a reader that starts with the indexer reads them; one that starts later joins:
  the sealed side writes, every `--feed-full-every` sealed blocks (default 10, about ten seconds), every market
  row and every active account's record, as of its own sealed block `B`, to `<ring>.full` beside the ring (a
  temporary file, synced, renamed; one write at a time, a write due while the last still runs is skipped and
  counted; none while the run is condemned). The ring's header holds an index of the blocks the pending side
  started, so the reader loads the file, finds where the pending side started the first block above `B`, and
  follows the ring from there. The pending thread's only part is one entry per block (four word stores); a
  join costs it nothing and costs the sealed side a state clone (under a millisecond on the replay fixture) and
  about 15 ms of a blocking thread (on the replay fixture) every ten blocks. A reader that is lapped rejoins the same way.
  What a joined reader holds: the pending side's records for the accounts it touched since `B`, the sealed side's
  for the rest; they are equal except where the pending side left a mark the sealed side settled from node storage
  (`docs/audit/2026-11-feed-join.md` counts them). A reader that joins while the pending state is suspect starts
  suspect. **When a join cannot succeed:** the sealed side trails the pending one by more than the ring holds (it
  may trail by up to the sealed queue of 1,024 blocks, which at the default size is far more than the ring), so
  every entry above the newest full set's block is already overwritten; or the full set is of another run (the
  indexer restarted), damaged, or absent; or the run is condemned (a cause it went on past), which writes no new
  full set, so once the ring has gone round no reader can join or rejoin and a `watch` service loops on exit 1. The reader then keeps waiting for the next file (`--join-wait-ms`, a
  minute by default) and exits 1 with "nothing to join from"; what the operator sees is
  `shred_indexer_feed_full_block` far behind the sealed block, or `shred_indexer_feed_full_failures_total` rising (the
  `FeedFullSetFailures` alert). The cure is a bigger `--feed-size`, or time, not a restart.
  A reader restarted after the indexer started a new run (`OtherRun`) attaches to the new run's first frames.
  The ring's format version is 3 and the full set's 2 (contracts v0.1.32 added a margin scale to an account's record and
  a trading halt to a market's row); a reader of another version gets `Unsupported`, so a reader outside this
  repository is rebuilt with the indexer. A ring of an older version is replaced when the indexer starts.
- **Do not** truncate or shrink the ring file under a running process (a bus error), run two writers on one path,
  or put it on a network file system. A ring of another size is retired (its readers get `OtherRun`) and replaced;
  a file that is not a ring makes the indexer refuse to start. The file is written whole at start: a volume too
  small for `--feed-size` fails there.

### `feed-watch`

`feed-watch --feed <path> [--spin | --poll-us <n>] [--out <file>] [--until-idle-ms <n>] [--no-rejoin]
[--join-wait-ms <n>]` follows the ring and
prints one JSON line per unit whose verdict changed and one per account whose Cross balance (or an Isolated
position's) goes below zero or comes back, each with `lag_us`: the reader's clock minus the writer's at the commit.
It is the fast signal the gauge `shred_indexer_accounts_negative_equity` (up to 600 blocks old) is the backstop of. `--spin`
uses a core for the lowest lag; `--poll-us` (default 200, at least 1) sleeps between polls. In the compose file the `watch`
service logs the lines (`docker compose logs watch`) and restarts on failure. A watcher that starts late, or that
the writer laps, joins from the full set and, after a lap, writes one line `{"rejoined":{"block","missed_blocks"}}`
(and a below-zero line for each account that crossed in the gap); the below-zero set starts from the joined state, so
an account already below zero is not reported as crossing, and verdict changes in a gap are not reported. The commits it
reads while catching up to the head are not in its lag summary.

| Exit | Meaning |
|---|---|
| 0 | `--until-idle-ms`: the ring was idle that long after at least one frame (the ring has no end marker; a service runs until stopped) |
| 1 | the ring says it cannot go on: lapped with `--no-rejoin`, nothing to join from within `--join-wait-ms`, another run's (the indexer restarted), a lost frame, malformed, not a ring of this version, unreadable. One line on stderr says which; `restart: on-failure` attaches again to a new run |
| 2 | a usage error |

## 16. The account history service

`shred-indexer api --log <dir>` answers, over HTTP and read-only, what an auditor asks about an account: every
transaction it took part in, what a transaction did, and what the account's state was at a sealed block or after a
transaction. It reads the log directory (segments, `index/`, anchors, snapshots) and nothing else: no chain call, and it
writes nothing of the log or the index but the index reader's own `secondary-*` directory, which RocksDB keeps inside
`index/` for its bookkeeping and the service removes when it stops (one a killed service leaves can be removed by hand).
It works with the indexer and the index builder (`shred-indexer index`) running, stopped or killed. The service
cannot start beside an `index/` it may not write to: `shred-indexer api` exits 1 at once and never listens, printing
`While mkdir if missing: …/index/secondary-<pid>-0` and then `Permission denied` for a directory without write permission
(observed with `chmod a-w`) or `Read-only file system` for a read-only mount (observed on a read-only APFS volume), and in
`serve` the history port stays `503 starting`, logging at `warn` `the history service cannot open the log yet; retrying, up to
60 s apart` with that error, once: a try that fails as the last did, but for the number in the name of the store it made
(`secondary-<pid>-<n>`), is not said again. Give it a copy of the log directory. Design: `crates/risex/risex-api/DESIGN.md`.

Inside `serve` the port is bound at the start and answers `503 starting` (any path, `Retry-After: 5`) until the service has
opened the log. That waits for the writer to open it (an import takes up to four minutes on the public endpoint) and for the
index to be a store (the `index` process makes it, at its first pass after the log is open: a standing builder makes nothing before), and an open that fails is tried again up to 60 s apart. `shred_indexer_history_serving`
(section 8) is 0 for all of it and 1 after, and `HistoryNotServing` fires when it is still 0 15 minutes after the start. What
to do: read the `warn` line `the history service cannot open the log yet; retrying` (a damaged sealed segment header or open file, or the
`index/` it may not write to, above) or the `error` line `the history service's refresher thread did not start: it stays down` (restart
the process); without either the service is waiting for the writer or for the `index` process, which
`docker compose ps` and `/healthz` show. Once open, the service reopens what it reads every 2 s. A reopen that fails is logged
at `warn` (`the handles could not be reopened; the last set stays in use`) and counted (`shred_indexer_history_refresh_failures_total`), and
the service answers from the set of the last good one until a reopen succeeds: `head` stops and blocks sealed since are
`not_covered`. `HistoryRefreshFailing` fires when the failures last 5 minutes.

A request the service itself fails is answered `500 internal`, logged at `warn` (`internal error`, with the path and the cause) and counted (`shred_indexer_history_internal_errors_total`). The one the design names is a sealed segment whose body is damaged after the index was built: the open, every refresh and a restart read only the header of a segment, so `shred_indexer_history_serving` stays 1, `/healthz` says 200 and the refresh succeeds, while every request that reads that segment (a page of transactions that reaches into it, a transaction in it, a state replay that crosses it) fails the same way, for good. `HistoryInternalErrors` fires when they keep coming for 15 minutes.

```
shred-indexer api --log /data/log --listen 127.0.0.1:8080
```

It listens on loopback and has no authentication, quotas, TLS or CORS: put a reverse proxy in front of it. The
listener is the metrics listener's code: a request line of at most 4,096 bytes within 2 s, a close after every
answer, at most `--max-connections` (128; 1 to `usize::MAX >> 3`, which is 2^61 - 1 on a 64-bit target) at once,
`GET` only (any other method is `405`, any other path `404`). It stops on SIGTERM or Ctrl-C and exits 0.

| Flag | Default | Meaning |
|---|---|---|
| `--listen` | `127.0.0.1:8080` | where to listen |
| `--page-default`, `--page-max` | 50, 500 | transactions on a page; `--page-default` may not exceed `--page-max` (the start is refused); a larger limit is clamped and the answer says so (`limit_clamped`) |
| `--cold-segments` | 4 | sealed segments one request may decompress that the cache lacks, then it answers with a cursor (`partial: true`) |
| `--cache-mb` | 512 | megabytes of decoded segments kept, at most 2^44 - 1 (the largest count of megabytes whose bytes fit in 64 bits). A decoded segment is about 190 MB on mainnet, so the default holds two: raise it to what the host can spare |
| `--heavy` | 4 | requests decompressing a segment or replaying state at once; a state replay over it is `503` with `Retry-After: 1`, a decompression waits for a permit within the request's time |
| `--timeout-secs` | 10 | a request over it is `504` |
| `--refresh-secs` | 2 | how often the log and the state engine are reopened and the index is caught up with its builder, which opens it again only when the builder's files changed (a refresh lists the log once, the history taking a copy of that listing, and reads the open segment by its record frames: it reads 16 bytes of each record and hashes only the last record, and decodes nothing) |

Resident memory is about the cache, plus `--heavy` times one segment's decompression and decoding (several hundred
MB each), plus the open segment's blocks, decoded when a request first needs them (a page that reaches into the open
segment, an address the index has no registration for, or a hash the sealed segments do not hold) and kept, then read on from
where they stopped when the segment has grown, plus the index reader. Its open, measured as the peak resident set of a
`risex-audit index account` lookup (the whole process, so the reader's share is less), was about 70 MB beside a store the
builder had flushed and up to about 675 MB beside one a pass left half-way (292 to 675 MB over runs stopped at 20, 30 and
45 s, the 675 MB in one that kept 128 MB of log; `docs/audit/2026-11-index-store.md`, section 10); a live reopen's peak was not measured, and
the old and the new reader live together from a reopen until the swap. Size `--heavy` and `--cache-mb` to the host
(`docs/audit/2026-11-account-history.md` has the measured figures).

One request per endpoint (ids are a user id or an address; amounts above 2^53 are decimal strings):

```
curl -s localhost:8080/healthz
curl -s localhost:8080/v1/status
curl -s 'localhost:8080/v1/accounts/1109/txs?limit=50'                          # newest first
curl -s 'localhost:8080/v1/accounts/0xaaaa…/txs?order=asc&cursor=27000000:3'    # oldest first, after a position
curl -s 'localhost:8080/v1/accounts/1109/txs?from_block=27060000&to_block=27061000'
curl -s localhost:8080/v1/txs/0x…                                               # all 32 bytes of the hash
curl -s 'localhost:8080/v1/state/accounts/1109?block=27060000'                  # the end of a block
curl -s 'localhost:8080/v1/state/accounts/1109?block=27060000&tx=40'            # after transaction 40
curl -s localhost:8080/openapi.json
```

A page of an account's transactions carries `as_of.block`, the newest block the log holds (the open segment included),
and lists `covered` (the block ranges it is exact for) and `gaps` (the blocks from the log's first to its head that the
answer does not cover, and transactions in them are missing from the timeline: the index builder is catching up, which
ends by itself, or the log has a hole, section 19). `gaps: []` means `covered` is the whole of that span. A state
answer's `as_of` is the point it is of, `{"block", "tx"}`, with `tx` null for the end of a block: not the head. A
transaction answer (`/v1/txs/<hash>`) has no `as_of`. A state answer's `view.spot` lists the account's spot tokens (`stored`, the ledger's
balance; `balance`, with the maker fills still to be settled; `locked`; `available`), `[]` when it has none, and is `null` when the
state does not follow spot (section 17): not known, not zero. `/v1/status` gives the head as `head`.

What each refusal means (every body is `{"error", "message", …}`):

| Status, `error` | Meaning | What to do |
|---|---|---|
| `400 bad_request` | a malformed id, cursor (`block:tx`), range, limit or order, an unknown or repeated parameter, a missing `block` | fix the request |
| `404 not_covered` (`block`, `covered`) | a cursor, a range or a state point outside what is covered: before the log or an anchor, past the head, in a hole in the log or after one up to the next anchor (section 19), at or after a stop, in the range of an anchor of another state revision (section 17), or a state after a transaction of an anchor's own block (only the state at the end of that block exists) | ask inside `covered`; for state, the ranges are the state ranges that this build reads |
| `404 not_found` for a hash (`covered`) | no such transaction **inside** `covered`; a hash outside cannot be told from one that does not exist | compare the ranges with what you expect the log to hold |
| `404 not_found` for an address (`pending`, `covered`) | no registration of the address has been seen (a log that begins after it, and no anchor holding it); `pending` entries wait under it | the address is not registered in anything the service holds; check it, or backfill an older log (section 18) |
| `404 not_found` for a state | the account is not registered at that point | ask at a later block |
| `503 busy` + `Retry-After` | every permit for state replays is out | retry |
| `500 internal` | the service's own failure, not the request's: the message says what failed. Among the causes, the ones an operator can act on, are a sealed segment that does not read (`the checksum does not match`: its body changed on disk, or a copy of the volume cut it short, after it was indexed), which is the usual one; an index that cannot be read; an anchor that does not read (`snapshot does not match its checksum`, in `log/anchors/`: a state that is replayed from it, with no stored answer and no nearer history snapshot, fails; put it right, section 17); the index and the log disagreeing (`the log has no transaction at ...`, `block N is in no sealed segment`: a segment replaced by one with other contents after it was indexed; rebuild the index, section 17); and a read that panicked, a defect. Others (the index lost ranges while the request ran, which is retried once; a lock poisoned by a panic) leave the same `500` and the same `warn` line | retrying gives the same answer. For a sealed segment: first, if a good copy of the file exists (a backup, another replica's volume), write it over the damaged one: the next refresh (2 s) answers from it again and nothing is lost. Otherwise move the file out of `log/segments/` (keep it: it is the evidence), which stops the failures and leaves a hole in the log (section 19 says what that does, with the code that does it). While the file is only damaged, the states the index's stored changes answer (no replay) answer `200` and one whose replay crosses it answers `500`. The next refresh (2 s) takes its range out of `covered` and lists it in `gaps`, with `partial` `false`; a state from the range's first block to the next anchor or the head is `404 not_covered`; the index builder's next pass drops its whole inexact index and replays every state range, and a state before the hole is a replay with `inexact: null` until that is done. Fill the range again with `shred-indexer backfill` (section 18). Nothing of this repair has run on a live stack (section 19 says what ran). A panic is a defect: keep the `warn` line `internal error` and restart the process |
| `504 timeout` | the request ran past `--timeout-secs` | retry with a narrower page, or raise the limit |

`/v1/status` shows the log, the open segment, the state ranges and stops, each index table's coverage and builder
version, the pending address entries, the cache, the segments decompressed so far, and `requests.<endpoint>` and
`errors.<code>` counts (a read that panicked is in `errors.internal` and not in `requests.<endpoint>`, which counts the
reads that ended). A request slower than a second is logged at `warn` (`slow request`) with its path, the
segments opened and, for a state, the blocks replayed. When the indexer and the builder have stopped, `head` stops
moving and the service goes on answering from what is on disk.

## 17. Moving to a release that tracks more contracts, and scaling out

**The tracked list grew by two**: the spot protocol (`spot_manager`) and its ledger (`token_manager`). The state now holds spot, so the
state revision changed: a snapshot of the old release is kept aside and the chain's state imported again (section 2). An import at a
block of v0.1.32 (30,494,440) or later follows spot; an older one does not, and never starts to while it is replayed. (The release
before grew it by the collateral limit keeper and by USDC.e, tracked for its `Transfer` logs, which are the manager's TVL.)

- **Seal or remove the live log's open segment before the first start** of this release, and of any later one that changes the tracked
  list (a token added or removed, a contract moved). `log/open.rxl` was written for the old tracked list, and the writer refuses it (`LogError::Meta`). Either stop the old release right after it sealed a segment (every 1,000 blocks), or stop it and
  remove `log/open.rxl`: its blocks, at most 1,000, become a hole in the log (section 19) that `shred-indexer backfill`
  fills with the new list (section 18).
- **Logs recorded before this release hold no spot logs.** A state that follows spot stops on them: a spot trade among the blocks is missed, and
  the next balance event does not start from the balance held (`SpotBalance`). The first import of this release is past them; to have spot in
  older blocks, fill the log again from them (section 18) and anchor it at v0.1.32 or later.
- **Logs recorded before the release before hold no keeper or token logs.** A backfill that writes the new list behind an anchor imported
  before it (mixed lists) leaves the manager's balance stale, and a history replay across that boundary fails with
  `ManagerBalanceBelowTransfer` or `LimitsTvl`. Keep a replay range on one side of the boundary: start it at an anchor imported at or
  after the first block of the new list. The start does not mix them for the live run: it refuses an own snapshot of the new config that lies inside
  a range of an anchor of the old one (a `risex-audit bootstrap --block` at or below the log's last block), and `run`'s refusal of the log's state says
  to import after that block.
- **A collateral token listed on chain needs a config release first**: its decimals (`[tokens]`) and balance slot (`[token_balances]`)
  are configuration, and a state follows only the tokens its import was made with. The release makes the next start import again
  under it (after the first step above: the token is a tracked emitter, so the writer refuses the open segment): `serve` finds the state is not
  the config's, keeps it as `state.snap.config-changed-<block>` and imports; `run` needs `--import`. A token listed on chain before the release stops the run with `UnknownTokenDecimals`.
  A token the spot ledger lists is the same, in `[spot_tokens]`; its contract is not tracked, so the open segment stays.

**After a release, history snapshots are stale until `risex-audit history snapshots --log <dir>` rewrites them, with `serve` stopped: it is refused while the live run holds the log directory's lock (`log/LOCK`), and for a `--log` that is no log (it does not exist, or holds neither `segments/` nor `open.rxl`).** A history snapshot
belongs to the reducer build that wrote it, so until then a state query replays from its range's anchor, which is slow: that is a release that leaves the state revision alone, whose anchors the new build still reads (a release that changes the revision is the next paragraph).

**A release that changes the state revision (this one) leaves the anchors in `log/anchors/` of the old revision, which no build of the new
one reads: the range of such an anchor has no state for this build, and is not an error.** A state query in it answers `404 not_covered`
at every point, also at one the index's history tables hold (their values are the old revision's, which this build does not stand
behind), and `covered` and `/v1/status` do not list the range. So after a revision release, history before the release answers `not_covered`
until its range is anchored again and its index rebuilt (below). The index builder, `risex-audit history snapshots` and `backfill --replay` decide it from the
anchor's header, without looking into the range, say it once with one `warn` (`a range whose anchor another reducer wrote is set aside: nothing
is built in it ...`, one text for the three, to which the builder's seed adds what it costs there, that the addresses of that anchor's registry come from
events only; the builder says it once for each anchor while the process runs), go on to the ranges after it and build
those as usual (the first start of the release imports the chain's state, which it registers as an anchor of the new revision, so the
blocks after it have state), and count it as no failure: `shred_indexer_index_failures_total` does not move and `index --once` exits 0 over it. A
damaged anchor is no such range: its range is held, as every range is whose anchor this build reads (it is listed in `covered`, in
`/v1/status` and among `state_ranges`, so that a query in it says what is wrong, though nothing can be read from it until the anchor is put
right), and it is an error, returned after the ranges after it are built (a checked fill, `backfill --replay`,
names the stops it recorded meanwhile in that error), and a damaged newest anchor, whose registry the builder reads, is a failed pass as the
inexact pass's failure is. The audit commands and `replay` ask the same decision: `risex-audit history status` lists such a range under
`set_aside_ranges`, not among `state_ranges`; `index history` draws no point in it and says how many ranges and blocks it set aside
(`set_aside_range_count`, `set_aside_blocks`); `index check` sets a newest anchor of another revision aside as the builder's seed does (it
expects the addresses of events alone, and says so in the report's `set_aside_anchor`: an index that a build which read that anchor seeded
shows the anchor's addresses as "in the index and not in the log" until the index is rebuilt, which the check cannot tell from a real
difference, as it does not decode the anchor; the exit is 1 on any difference, those too, and the line says why), and fails on a
damaged one; `shred-indexer replay` does not list it as a range state is held for. To have state in an old range again, import the
chain's state at the anchor's block with `risex-audit bootstrap --block <N>` (it needs an archive node), move
`log/anchors/<N>.snap` aside with `serve` stopped (`risex-audit history anchor` refuses a second anchor at a block that has one), keep the
new snapshot with `risex-audit history anchor`, run `risex-audit history snapshots`, and, with `serve`, `index` and any standalone
`api` stopped, remove `log/index` and start the builder again: it indexes the log from the start and replays the range's `inex` and
history tables from the new anchor. That last step is needed and has no narrower form in the code: an anchor at the same block moves
no range, so the builder keeps what it built from the old anchor (it drops `inex` and the history tables only when
what they cover is no longer inside the state ranges, which an anchor, a stop, a hole in the log or a segment of another
contracts label inside it causes (section 19), or when the builder version changes), and those tables answer points with the old revision's values; the range is
listed again as soon as the anchor is kept (an `api` left running lists it at its next refresh, 2 s by default (`--refresh-secs`),
and answers points in it from the old revision's tables until the rebuild).
The cost is the whole index again: the audit measured a whole build of 68,369 blocks at 119 s, of which its replay pass (the audit's name for the inexact pass) took 32,367
blocks (`docs/audit/2026-11-state-changes.md`, section 2), and the replay pass alone at 234 to 545 blocks a second, 30 to 70 minutes
for each million blocks it replays; the two are for different mixes of blocks, so plan with the hour for each million sealed blocks.
The history port answers from what is rebuilt by then. Or leave the range as it is, which
costs nothing but its queries, and the history tables and `inex` for its blocks.
`backfill --replay` checks again from the anchor too: its resume marker names the build that wrote it, and another build's is ignored. It stops a range on all four causes the live run stops on (a reducer error, an undecodable log of a contract of ours, an upgrade of a proxy of ours to an implementation `--versions` (default `config/versions.toml`) does not list, a market grid the node does not store), so blocks behind an anchor added by hand stop at the block a live run would have stopped at (a block with several causes records the live run's choice among the undecodable log and the upgrade, the earliest transaction's; a reducer error is recorded before them, the grid after). It takes the live run's lock on the log directory (`log/LOCK`) as the history files are the live run's too, and is refused while a run holds it; it refuses a `--log` that is no log (it does not exist, or holds neither `segments/` nor `open.rxl`) before it takes any lock, as the locks would make the directory; a fetch (`backfill` without `--replay`) writes segments and runs beside the live writer. If the node does not answer while `backfill --replay` confirms a market's grid, the command ends with an error naming the block (and any stop it recorded earlier) and records nothing; run it again once the node answers, and it checks from its last snapshot.

**`--partition K/N` (`PARTITION`)** makes a process own the route keys with `key % N == K` (an account's registry index, a market id),
so more processes share the work that grows with accounts; every process still follows the whole stream. Run one process for each `K`:

- **Each replica needs its own data directory** (its own `state.snap`, `log/` and lock): two processes on one `/data` are refused.
- **Each replica's feed carries only its partition**: a `feed-watch` on one ring sees the accounts of that partition.
- **A plugin with only `Route::All` records runs in full on every replica**: `funding`, `limits`, `delist`, `stale`, `drift` and `rules` raise
  the same intents and alerts in each, so a real executor must deduplicate them across replicas; the monitor's records are the ones
  that are shared out. A change of `N` between restarts needs nothing else: each process starts from the state and follows its share.

## 18. Filling the log: `backfill`

`shred-indexer backfill` fetches the blocks the log lacks from an archive node and writes them as whole sealed segments
(`bin/risex-indexer/src/backfill.rs:1-11`). The alerts and sections 2, 10, 16 and 17 tell the operator to run it; this
is how. In the indexer's image (its entrypoint is `shred-indexer`, and `config/` is in its working directory:
`Dockerfile:31-39`) with the data volume mounted, the same way section 2 runs `risex-audit bootstrap`:

```bash
docker run --rm -v shred-indexer-mainnet:/data shred-indexer:local backfill \
  --config config/mainnet.toml --log /data/log --rpc <an archive node> --once
```

The settings, from `shred-indexer backfill --help` (`bin/risex-indexer/src/backfill_cmd.rs:19-67`). The command refuses
to start without `--config`, `--log` and `--rpc`:

| Flag | Default | Meaning |
|---|---|---|
| `--config` | required | the config file naming the chain and the tracked contracts |
| `--log` | required | the log directory, created if missing |
| `--rpc` | required | the archive node's JSON-RPC endpoint; asked once whether it serves the chain the config is for |
| `--versions` | `config/versions.toml` | from which block which tracked list applies; a block it does not cover is not fetched |
| `--floor`, `--ceiling` | the first entry of the versions file; the last block the log holds (an empty log needs `--ceiling`) | the lowest and the highest block fetched; `--floor` is at most `--ceiling` |
| `--concurrency`, `--segment-blocks` | 32, 1,000 | blocks fetched at once within a segment (at least 1); the most blocks in a segment |
| `--once` | off | one pass over what is missing, then exit; otherwise the log is listed again `--idle` seconds after a pass that wrote nothing, until SIGTERM |
| `--idle` | 60 | seconds a standing backfill waits after a pass that wrote nothing; 1 to 86,400 |
| `--out` | none | also write the JSON report to this file |

`--replay` and `--history-every` make it another command, which replays the log for its history snapshots (sections 2
and 17). This section is about the fetch.

- **What it fetches.** What the log lacks between `--floor` and `--ceiling`, newest gap first, split where the versions
  file changes the tracked list and into pieces of at most `--segment-blocks` (`backfill.rs:84-111`, `:174-224`). The
  defaults reach from the versions file's first block to the log's last, so a log that starts late is also filled
  backwards, which is long: to fill one gap, give `--floor` and `--ceiling` its first and last block.
- **What it writes.** Each piece as one sealed segment, `log/segments/<first>-<last>.rxl`, from a temporary file that is
  synced and renamed, so stopping or killing it leaves no partial segment (`backfill.rs:3-9`, `:270`). A block is
  tried 5 times, waiting 200 ms and then twice as long each time, and one that gives no answer in 60 s counts as a
  failed try (`backfill_cmd.rs:16-17`, `:116`; `backfill.rs:113-145`). A piece with a block that could not be fetched is
  not written (`a block could not be fetched: the segment is left unwritten`, `warn`) and stays missing: it is in
  `remaining_blocks`, and a standing run tries it again after the next segment it writes (`backfill.rs:257-263`,
  `:291-296`). It never writes `log/open.rxl`, which belongs to the live writer.
- **Beside the live run.** It takes `log/backfill.lock`, so one backfill runs at a time per log, and not `log/LOCK`, so
  `serve` goes on writing (`backfill_cmd.rs:80-84`, section 4). It walks the frames of `open.rxl` at each listing: one
  that does not read ends the run with an error naming it (`backfill.rs:3-9`).
- **How to see it done.** It prints the JSON report on standard output (and to `--out`): `segments`, `blocks`, `txs`,
  `logs`, `bytes`, `retries`, `failed_segments`, `seconds` and `remaining_blocks`, the blocks between `--floor` and
  `--ceiling` that the log still lacks when it ends (`backfill.rs:61-82`, `:308`). The exit code is 0 when
  `failed_segments` is 0 and 1 otherwise (`backfill_cmd.rs:135-139`). Each segment is also an `info` line, `segment
  written`, with `first`, `last` and `remaining` (`backfill.rs:281-290`). Without `--once` it lists again after each
  segment and does not exit until SIGTERM, so `--once` is the form to wait for. In the history service the next refresh
  (2 s) lists the new segments, and a page's `gaps` loses their blocks once the index builder has indexed them (its
  next pass, within the builder's `--idle`).

The command's tests run it against a fake node (`bin/risex-indexer/tests/backfill.rs`); the command line above has not
been run against an archive node on a live stack.

## 19. A hole in the log

A **hole** is a run of blocks below the log's newest block that the log does not hold. A page's `gaps` list the holes of
the log, with the blocks the index builder has not indexed yet; `risex-audit log stat` lists the holes alone. Both
are `ranges::span` less what is held (`crates/risex/risex-index/src/ranges.rs:34-68`,
`crates/risex/risex-api/src/source.rs:573-575`, `bin/risex-audit/src/log.rs:153-157`). This is the one section that
says what a hole does; the rows and summaries that send an operator here say only what their reader needs in place.

**How one comes to be.**

- **The writer drops blocks.** The live loop never waits: a block the writer's queue cannot take, or that a stopped
  writer cannot take, is dropped and counted (`crates/rise/rise-log/src/writer.rs:103-124`, `EventLogDropping`). The
  next block taken does not continue the log: the writer says `event log gap`, counts it in `log_gaps_total` and seals
  the open segment there (`writer.rs:248-266`).
- **A block the format cannot hold** is left out, and the block after it is a gap the same way (`writer.rs:273-278`).
- **A re-import after a stop** (section 2): the run goes on from the chain's newest block, so the blocks between the
  stop and the import are a hole, by the same line of the writer (`writer.rs:248`).
- **A segment moved out of `log/segments/`, or misnamed.** The readers list a sealed segment only under the one name
  the writer gives it, `<first>-<last>.rxl`, so a segment under another name, or none, leaves its range a hole
  (`crates/rise/rise-log/src/segment.rs:102-119`, `misnamed.rs:3-7`). Moving a damaged segment out is the repair of
  section 16's `500 internal`; removing `log/open.rxl` does the same for its blocks (section 17).

**What a hole does.** Each effect is read from the code at the line it cites.

1. **A state range ends at the hole.** A range runs from its anchor through the log's consecutive run of blocks that
   holds `anchor + 1`, and is cut before the first stop after the anchor and before the next anchor
   (`crates/rise/rise-history/src/coverage.rs:120-146`, `engine.rs:131-148`). So every state request from the hole's
   first block to the block before the next anchor, or to the head when there is none, is `404 not_covered`
   (`engine.rs:181-226`, `crates/risex/risex-api/src/state.rs:129-133`): `block` is the first block outside, and
   `covered` lists the held ranges as `(anchor, last)` (`state.rs:116-126`). After a writer's drop in a live run the
   refused span grows with every block written. It ends when a backfill fills the hole (section 18), or at the next
   anchor, and only the states before that anchor stay refused. An anchor is made by an import at the log's last
   block (`bin/risex-indexer/src/import.rs:137-140`), by a start whose own snapshot no state range holds, as the start
   after any other import is (`crates/rise/rise-engine/src/start.rs:139-143`, `:361-375`), or by `risex-audit history
   anchor` (`bin/risex-audit/src/history.rs:46-50`).
2. **A page lists it.** The hole is in `gaps` and not in `covered`, and `partial` stays `false`: it is the cold-segment
   cap alone (`crates/risex/risex-api/src/lib.rs:202-210`, `source.rs:311-321`, `:573-588`). A page that walks past the
   hole skips it (`crates/risex/risex-api/tests/source.rs:155`). A cursor in the hole, or a `from_block`..`to_block`
   range that takes in any of it, is `404 not_covered` (`source.rs:512-527`). A hash that is not found answers
   `404 not_found` with a `covered` that leaves the hole out, so the answer does not say the transaction does not exist
   (`source.rs:684-689`). `/v1/status` lists the log's ranges and the state ranges, `log` and `state`
   (`source.rs:405-408`).
3. **The builder drops the inexact index when the hole is inside it.** `inex` covers the sealed blocks the builder has
   replayed, inside the state ranges only (`crates/risex/risex-index/src/build/inexact.rs:76-81`). When it covers blocks
   that no range holds any more, the next pass says so (`what the inexact index covers is no longer inside the state
   ranges ...`), deletes the whole of `inex` and of the history tables built with it (`hacc`, `hleg`, `hmkt`, `hblk`),
   and replays every state range from its anchor, in order: an earlier anchor's whole range, the range that ends at the
   hole up to it, and a later anchor's range at once (`inexact.rs:56-95`, `store.rs:432-440`). The first replay starts
   at the pass after the file is moved out, before any backfill. A hole sets this off when `inex` covers blocks at or
   after its first block, up to the next anchor: a segment moved out or misnamed after the builder indexed it. A
   writer's drop does not, since `inex` never covers what lies past a range's end. An anchor, a stop or a segment of
   another contracts label inside the coverage does the same (section 2, on an import at the log's last block;
   `crates/rise/rise-history/src/engine.rs:128-130` for the label). Two tests hold what follows
   (`crates/risex/risex-index/tests/inexact.rs`: `a_hole_drops_inex_whole_and_replays_an_earlier_anchors_range_too` and
   `a_hole_before_a_later_anchor_replays_its_range_at_once_and_the_second_replay_ends_at_it`), over a small log: an
   anchor at block 100 and a second one, the segments 101-110, 111-120 and 121-125, `inex` built, the file 111-120 moved
   out, and one builder pass, whose report counts the blocks it replayed:
   - second anchor at 105, the hole in the range of 105: 9 blocks, 101-104 (the earlier anchor's range) and 106-110,
     where the range from the anchor to the hole alone is 5;
   - second anchor at 122, the hole in the range of 100: 13 blocks, 101-110 and 123-125 (the later anchor's range, at
     once); then, with the file written back, one pass replayed 11 blocks, 111-121: it ends at the next anchor, not at
     the head (125).
4. **A state before the hole is a replay meanwhile.** From the drop until the replay reaches its block, the history
   tables do not answer it (`crates/risex/risex-api/src/stored.rs:30-47`): it is replayed from the nearest history
   snapshot or the anchor under one of the `--heavy` permits (`state.rs:62-63`; `503 busy` when none is free), and its
   `inexact` is `null` (`state.rs:143-155`). In the probe with one anchor, the state at block 105 was 0 blocks replayed
   with `inexact` present before the move, 5 blocks and `null` after the drop, and 0 and present again once a pass had
   rebuilt it.
5. **A backfill fills it, and the replay follows.** The backfill writes the hole's blocks as whole sealed segments
   (section 18). The service's next refresh (2 s) lists them, and each range through the hole runs again, to the block
   before the next anchor, the next hole or stop, or the log's last block (`coverage.rs:127-146`): the states in it
   answer again, by replay at first. The builder's next pass indexes the segments and replays what `inex` lacks in each
   range, from the hole to the range's end (`inexact.rs:73-95`): the next anchor's block less one, when one ends the
   range, and not the head. A good copy of a segment put back in its place does the same, as the probe's write-back
   shows. Each replay costs what section 17 states, about an hour for each million sealed blocks.

None of this has run on a live stack. What ran are the two tests above and the other committed tests of the read layer
and the builder, over small logs, and a scratch probe of the state before the hole (item 4); the backfill's run, the
replays after it and the time on a real log have not been run.
