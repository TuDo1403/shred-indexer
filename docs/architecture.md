# Architecture

An event-sourced indexer for the RISEx perps contracts on RISE mainnet (chain id 4153). It rebuilds the contracts' state from
their events alone, bit for bit, and keeps two copies: the **sealed state**, after the last sealed block and from its receipts,
and the **pending state**, the sealed state plus the transactions of blocks not yet sealed, from RISE's shred stream. On the
pending state run **plugins**: the liquidatable monitor (which accounts are below their maintenance margin, tens of microseconds
after the shred that caused it), keepers that want transactions sent, and alerts. Every sealed block also goes to an **event log**,
from which any past state is rebuilt and over which indexes answer lookups. Three properties decide every choice:
1. **Exact.** The state equals contract storage and the monitor a full pass over every account, checked against the chain
   (section 10). What events do not determine is `None` or `Inexact` with a reason, never a guess.
2. **The shred path waits for nothing but the sealed side.** No disk write, chain read, consumer or plugin may delay applying a shred; pending waits only for a full sealed channel (a second signal ends that wait) and for a rollback's copy (section 3).
3. **Everything off that path is rebuildable** from the event log, a snapshot or a `full` set.

## 1. Layers

```
crates/rise/     rise-source rise-order rise-log rise-store rise-history rise-feed rise-plugin rise-engine     the engine
crates/risex/    risex-abi risex-config risex-state risex-layout risex-import risex-dapp risex-views risex-index risex-api
crates/plugins/  risex-risk risex-funding risex-limits risex-stale risex-drift risex-delist risex-airdrop     the plugins
crates/dev/      risex-testkit risex-gate                                       test kit, speed gate
bin/             risex-indexer (shred-indexer)   risex-audit   risex-watch (feed-watch)
```

**The layer rule** (`scripts/check-layers.sh`, in CI): `crates/rise` never depends on `crates/risex` or `crates/plugins`, and a
plugin never depends on `rise-engine`. `rise-order`, `rise-plugin`, `risex-state`, `risex-views` and every plugin's extract half
are **pure** (no file, thread, socket or clock), so every proof in section 10 replays recorded chain data offline. Every crate
and binary has a `DESIGN.md`.

## 2. A shred to a verdict (`shred-indexer run`)

```
shreds, receipts -> Orderer -> Dapp::apply -> plugins: note, extract -> frames -> a bounded queue per worker -> workers -> effects
                       \-> sealed block, by a bounded channel -> sealed side: state, log, snapshots, checks (a rollback is answered with its state)
```

- **Order** (`rise-order`). Shreds arrive early and are not the truth; receipts are the truth and arrive late. `Orderer` is a
  pure state machine with two cursors that emits `Tx` (a shred's transaction, in chain order), `Seal` (the receipts equal what
  the shreds gave, or the block had none) and `Rollback` (they differ: pending is replaced by sealed). A block seen only in
  part is completed from its receipts rather than rolled back; a shred gap breaks the newest buffer.
- **Apply.** The pending thread applies each transaction with the dapp's reducer (`Dapp::apply`; RISEx: `risex-state`, 0.5 to
  0.8 µs a transaction). While asked, the reducer lists the users and markets whose margin inputs a transaction changed, from
  the setters every write goes through: over-reporting costs a wasted check, under-reporting a missed liquidation.
- **Note, flush, extract.** The host notes each transaction to every plugin and flushes (at most 32 transactions, at the end of
  a burst, before a seal, a rollback's republish and a time move: a batch never spans a block). At a flush each plugin
  `extract`s records from the state, and the host routes them as frames to the plugin's workers.
- **Workers** keep what they can rebuild and raise effects (section 5). Each is a thread behind a bounded queue the pending
  thread never waits on, so a panic cannot stop it (a critical plugin's only worker is a direct call: a hand-off costs 10 to 25 us
  a verdict and its death ends the run either way). A full queue drops the frame and marks the worker behind; with room it is sent `Reset` and its keys again, ending equal to a fresh start. A replay waits instead of dropping.
- **Doubt is explicit.** A reducer error on pending, or a cause the sealed side stopped on, tells every worker the state is
  suspect (`Suspect`); a seal the sealed side has passed, or a rollback, ends it (`Settled`), and a rollback republishes
  everything since the last seal from the restored state.

## 3. The pending and the sealed side (`rise-engine`)

- The **pending side** has its own OS thread: it orders, applies, notes and extracts; at a seal it moves the block time, which also makes every plugin that wants the time extract (and a critical plugin's direct worker check) on that thread.
- The **sealed side** owns the sealed state. Per block it writes the event log, applies the block, looks for the **causes** that
  make a state untrustworthy (a reducer error, a log of a contract of ours (tracked, not a collateral token) that does not decode, a proxy of ours upgraded to
  an unlisted implementation, a market opened on a grid the order book does not store), settles RISEx's marks from the node's
  storage, and writes snapshots. A cause ends the run (exit 2) and no state is saved; `--on-error continue`, for verification
  only, goes on with the run condemned.
- They are joined by **one bounded channel** (1,024 blocks): a full channel stops the pending side, so the sealed side can lag
  but never be skipped. A **rollback** sends the rejected pending state down the same channel and waits for a copy of the sealed state as of
  exactly the blocks sent before it: the sealed side applies those first (at most the channel's 1,024, and a block's marks can be read from
  the node), so pending applies no shred meanwhile. `Progress` tells the pending side how far the sealed checks have come, so a doubt is never settled before the sealed side has passed it.
- The run (`Phase`, exit codes 0 to 3), `Trust`, a worker's `Health` and an intent's state each have one transition function.
  The dapp reaches the engine through `Glue` (`bin/risex-indexer/src/glue.rs` for RISEx); `serve` wraps the run (`docs/operations.md`).

## 4. The plugin seam (`rise-plugin`)

Traits and plain data, no I/O. `Dapp` is a reducer (`State`, `Touched`, `apply`, `begin_block`, copies for the two sides). A
`Plugin<D>` has a pending-thread half that only reads the state (`note` a transaction, `time`, `extract` records at a flush,
`full` the records for the whole state a worker owns, `route` each record `To(key)` or `All`) and a `Worker` (`on` a `Frame`:
`Record`, `Suspect`, `Settled`, `Reset`, `Commit`, `Time`; `full_output`; `finish` at the end of a replay). A dead worker of a
critical plugin (risk) ends the run; any other is reported dead and the run goes on. A fact a plugin needs that the mirror lacks
is added to the dapp's reducer, never kept as plugin memory a restart would lose. `bin/risex-indexer/src/plugins.rs` has one row
per plugin (`--plugin name:key=value`): `risex-risk` (the monitor: records of what a transaction touched, a worker per shard of
accounts computing verdicts with the contracts' own margin arithmetic); the dry-run keepers `risex-funding` (settle a market's
funding once its hour has passed), `risex-limits` (sync the collateral limits once the TVL has moved) and `risex-delist` (settle
the positions left in a delisted market); the alerts `risex-stale` (a Stork feed older than a set age) and `risex-drift` (a
market's impact mid far from its index); and `risex-airdrop`, for replay only.

## 5. Effects

A worker raises rows (risk: one JSON line per verdict change to `--monitor-out`), **intents** and **alerts**. An `Intent { key, to,
data, deadline_block, priority }` is a wish to send a transaction. One executor, shared by every plugin, dedups: a key in flight is
dropped until its deadline passes (new, in flight, expired). It is dry-run: "sent" is a line in `intents.jsonl`; a signer, nonces and
confirmation from receipts come with the first plugin that acts. An `Alert { name, subject, active, severity, value }` is a condition
on or off; one sink writes a transition only to `alerts.jsonl` and keeps the gauge `shred_indexer_alert{name,subject,severity}` the Prometheus
rules page on. Alerts are judged at block time, so they replay.

## 6. The feed (`rise-feed`)

With `--feed F` the host also writes, once and before routing, each frame of the risk plugin into a ring in a file that other
processes on the host map: one copy per frame on the pending thread, which never waits for a reader, never allocates and cannot
fail the run once the file exists. A `Mirror` in another process feeds the frames to the same worker code, so it computes the same
verdicts (`feed-watch`). A reader that starts late or is lapped joins from the full set the sealed side writes
beside the ring every `--feed-full-every` sealed blocks (`docs/audit/2026-11-feed-join.md`); the format, the lapped rule and what an
operator must not do are in `crates/rise/rise-feed/DESIGN.md`.

## 7. Replay and partitions

`shred-indexer replay --log D --from a --to b --plugin NAME[:opts] --out DIR` drives the same host and plugins from the event log:
the state at `a - 1` from history, then each sealed block in the order the live pending side drives it (no shreds, rollback, sealed
side or feed), `Time` frames from block timestamps, and `finish` on every worker at `b`. It only reads the log, runs only over a
range the log wholly covers, and writes intents, alerts and each worker's `finish` output (`risex-airdrop`: `root.json`,
`proofs.jsonl`) under `DIR`. Every plugin proof runs in it.

The serial floor is ordering, the reducer and `note`, about 0.7 µs a transaction, so every replica follows the whole stream and
the work that grows with accounts is the workers': more shards on more cores, and `--partition K/N` (`PARTITION` for `serve`) makes
a process own the route keys with `key % N == K` (keys are dense ids, so no hash), a worker `(key / N) % workers` within it. A
`Route::All` record goes to every worker, so a plugin with only those (`funding`, `limits`, `delist`, the alerts) runs in full on every
replica. Each replica has its own data directory, and its feed carries only its partition.

## 8. History (`rise-log`, `rise-history`, `risex-index`, `risex-api`)

The **event log** holds every sealed block's logs of the tracked contracts as the chain gave them, nothing decoded: an open segment
with one checksummed, synced record per block, and every 1,000 blocks a zstd segment written under a temporary name and renamed,
never modified. **History** gives the state at any sealed block or after any transaction: an *anchor* (a state imported from the
chain, or the run's own start snapshot when no state range holds its block; kept for good) plus a replay, with derived snapshots rebuilt when the reducer changes and `coverage.json` recording where
state stopped. **Backfill** fills the log backwards from an archive node as whole sealed segments, never touching the open one. **Indexes** (RocksDB, rebuildable) answer an account's
transactions, a transaction by hash and the positions the reducer could not make exact, and keep stored history tables so an account's state at a
point is read, not replayed (`docs/audit/2026-11-state-changes.md`); the builder's inexact pass gives way to newly sealed segments
(`docs/audit/2026-11-rebuild-without-lag.md`). A range not wholly covered is an error, never a short answer. **`shred-indexer api`** serves
these over HTTP through `risex-api`, exact or refused.

## 9. Where state lives

| State | Lives in | Lost on a restart? |
|---|---|---|
| Sealed state | the sealed side; `state.snap` every 600 blocks and at the end of a run that ended normally, not on a cause and not condemned (exits 0, 1 and 3; a process error writes none) | no: the snapshot or the log's history restores it |
| Pending state, what a plugin noted; what a worker holds, the executor's in-flight keys, the alert sink | the pending thread, workers, consumers | yes: the sealed state again, then the shreds; workers rebuild from `full` and the frames |
| Event log, anchors, history snapshots, stops; the derived index | `log/` on the data volume | no |
| Feed ring and its full set | files on a memory volume | no; the next run replaces them |

## 10. How it is known to be right

`risex-audit` holds the checks against the chain, each with a results document under `docs/audit/`: every tracked event decodes
(`2026-11-event-completeness`); the state equals contract storage (`2026-11-reducer-verification`, `2026-11-contract-mirror`), the
order book (`2026-11-queue-verification`), marks and margins (`2026-11-mark-margin-verification`, `2026-11-views-verification`); a
bootstrapped state follows the chain (`2026-11-bootstrap-shadow`); pending equals sealed at every seal (`2026-11-live-ordering`);
the monitor equals the full pass over 4.7M mainnet transactions and 12,368 blocks with 247 injected rollbacks
(`2026-11-liquidatable-monitor`, `-monitor-loop-cost`, `-hot-loop-split`); the log, history and indexes equal chain imports
(`2026-11-event-log`, `2026-11-state-engine`, `2026-11-index-store`).

CI runs format, clippy with warnings as errors, the tests and the doc tests, a `cargo check` of each library crate
alone, `cargo deny`, `cargo machete`, spelling, and commit-message, file-length, metric-name, alert-rule (their syntax,
the config that loads them and their scenarios) and crate-layer checks (each script after its own self-test), builds the
documentation with warnings as errors, and compiles the benchmarks. On pull requests source lines may not rise without a
stated reason, a declared move must be only a move, and eighteen cases (`crates/dev/risex-gate`) are counted in
instructions and allocations on the merge base and on the head (`docs/audit/2026-11-gates.md`). Live latency has its own
protocol (`docs/benchmarking.md`); the detection algorithm is in `docs/health-detection.md`, the comparison with the
other two RISEx programs in `README.md`. Not built: a signer, shards on other machines, a second pending side; an
upgrade of the contracts stops the run.
