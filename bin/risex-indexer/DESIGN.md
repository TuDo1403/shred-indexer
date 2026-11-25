# risex-indexer: design

The `risex-indexer` package builds the service binary, `shred-indexer`. It joins the shred stream, the orderer, the reducer, the liquidatable
monitor, the event log and the snapshots into the commands `run`, `follow`, `backfill`, `index` and `scan`.
It holds no contract logic: formulas, ordering rules, views and file formats live in the library crates, and
this crate decides what runs on which thread, what may wait for what, and when a run must end. It
imports state from the chain only when asked to (`run --import`, below) and then only when nothing is on disk,
does not handle a reorg of a sealed block, does not repair or re-seed a state it stopped trusting, exports no
metrics and serves no query API ([hardening §8](../../docs/audit/2026-11-hardening.md),
[architecture §9](../../docs/architecture.md)).

## Boundaries

**Crates joined** (`Cargo.toml`): `rise-engine`, `risex-abi`, `risex-config`, `rise-source` (features `rpc`, `shred`),
`risex-risk`, `risex-dapp`, `risex-state`, `risex-views`, `rise-store`, `rise-log`, `rise-history`,
`risex-index`. The loop that runs a dapp (both sides, the start, the status, the service loop) is
[`rise-engine`](../../crates/rise/rise-engine/DESIGN.md); this crate is RISEx's side of it (`src/glue.rs`) and the
commands. File names below that begin `rise-engine/src` are in that crate.
The global allocator is mimalloc, set in `src/main.rs` and not in a library.

| Endpoint | Flag | Used by | For |
|---|---|---|---|
| Shred WebSocket | `--ws` | `run`, `follow` | the `shreds` subscription (`main.rs::live`; `StateChanges::Skip`, `Raw` for a `run` with `--layout`) |
| Sealed JSON-RPC | `--rpc` | `run`, `follow`, `scan` | `eth_chainId` once (`provider_of`), blocks with receipts, `eth_blockNumber` (`follow`), `getBookConfig` by block hash (`books.rs`) |
| Archive JSON-RPC | `--rpc` | `backfill` | blocks with receipts; with `--replay`, `getBookConfig` |

| Path | Read by | Written by |
|---|---|---|
| `--config`, `--versions` (default `config/versions.toml`) | `run`, `follow`, `backfill`, `scan` | never |
| `--snapshot` | `run` (`rise-engine/src/start.rs`) | never |
| `--layout`, `--roots`, `--relayers` | `run --import` (`import.rs`) | never |
| `--out-snapshot` | | `run`: every `--snapshot-every` sealed blocks and at the end; with `--import`, first the imported state |
| `--out/errors.jsonl`, `--out/inexact.jsonl` | | `run`, at the end (`rise-engine/src/run.rs::write_outputs`) |
| `--log` directory | `run` (start state), `backfill`, `index` | `run`: segments through `rise-log`'s writer, history snapshots, an anchor, a recorded stop. `backfill`: whole sealed segments, never `open.rxl`; with `--replay`, history snapshots and stops. `index`: `<log>/index` only |
| `--monitor-out` | | `run --monitor`: JSON lines (`rise-engine/src/host/outbox.rs`, `risex-risk/src/worker.rs`) |
| `--record` directory; `--out` file | | `scan --rpc`: `<number>.json` per block; `follow`, `backfill`, `index`: a copy of the report |

| Thread (`run`) | Created in | Runs |
|---|---|---|
| main runtime (`#[tokio::main]`) | `main.rs` | the shred stream task, the signal task, the sealed fetch and `Ahead`'s read-ahead tasks, the sealed side |
| `pending` (8 MiB stack, current-thread runtime) | `rise-engine/src/pending.rs::on_own_thread` | `drive`, the orderer, the pending reducer, the monitor's publisher and a direct shard |
| `risk-worker-N` | `rise-engine/src/host/runner.rs::Slot::start`, when `--shards` is above 1 | one `RiskWorker` each |
| `risk-consumer` | `Slot::start` | `host/outbox.rs::consume` |
| blocking pool | `main.rs`, `sealed/snapshots.rs`, `rise-engine/src/run.rs` | `choose_start`, snapshot writes, `LogHandle::finish`; elsewhere the index build and the replay |
| event log writer | `rise_log::spawn` | appends and syncs (architecture §7) |

`follow` runs on the main runtime only. `RunOptions::pending_thread` is always `true` in the binary; most
tests run the joined mode, both sides as futures on one task
([hot-loop-split §5](../../docs/audit/2026-11-hot-loop-split.md)). Logs go to standard error, reports to
standard output.

## Commands

| Command | What it does | Prints, exit codes |
|---|---|---|
| `scan --config F (--dir D \| --rpc U) --from N --to N [--record D]` | Sorts every log of a block range into decoded, undecodable from a tracked contract, or from an untracked contract. | A text report. 1 if a tracked contract emitted a log that does not decode. Stops early at a block the source lacks. |
| `follow --config F --ws U --rpc U [--seconds N] [--out F]` | Follows the chain with a digest as the state and checks every seal. | JSON `FollowReport`. 1 if pending ever differed from a block at its seal or from sealed at the end; an error if a block did not seal within the drain. |
| `run` (flags below) | The service: catch up, follow shreds, check, log, snapshot. | JSON `RunReport`. 0 when `RunReport::ok`; 2 when the run ended itself on a cause and wrote no state; 3 when the drain ended with blocks unsealed; 1 otherwise (`rise-engine/src/run.rs::exit_code`). |
| `backfill --config F --log D --rpc U [--versions F] [--floor N] [--ceiling N] [--concurrency 32] [--segment-blocks 1000] [--once] [--idle 60] [--out F]` | Fills the log from an archive node, newest gap first, as whole sealed segments. | JSON `BackfillReport`. 1 if a segment could not be fetched. |
| `backfill --replay [--history-every 3600]` | Replays the log from its anchors, writes history snapshots, confirms each opened market's grid. | JSON `ReplayReport`. 1 if a range stopped. |
| `replay --log D --from N --to N --plugin NAME --out D` | Runs plugins over a past range of the log, from the state history holds before `--from`, with no chain; writes only under `--out` (risk's changes: `verdicts.jsonl`). | JSON host report. 1 if an output did not reach its consumer; an error if the range is not wholly covered. |
| `index --log D [--once] [--idle 60] [--out F]` | Keeps `<log>/index` up to date with the sealed segments. | JSON report. An error if the log cannot be read or the store written. |
| `api --log D [--listen 127.0.0.1:8080] [--page-default 50] [--page-max 500] [--cold-segments 4] [--cache-mb 512] [--heavy N] [--timeout-secs 10] [--refresh-secs 2] [--max-connections 128]` | Serves the account history read-only over HTTP (`risex-api`): five `GET` routes and `/openapi.json`. | Says where it listens on stderr; 0 on SIGTERM or Ctrl-C. |

An error returned from `main` ends the process with exit code 1. Flags of `run` (`main.rs::RunArgs`):

- `--snapshot F`, `--log D`: at least one is required; with both, the newer state is taken (`rise-engine/src/start.rs`).
- `--on-error stop|continue` (default `stop`): what a stop cause does.
- `--snapshot-every N` (default 600; 0 writes at the end only); `--history-every N` (default 3,600; needs
  `--log`; 0 writes none); `--log-segment-blocks N` (default 1,000); `--log-queue N` (default 600).
- `--seconds N`: a time limit; it counts as the first stop signal, never as the second (`main.rs::signals`).
- `--plugin NAME` (repeatable; `PLUGINS__ENABLED` for `serve`): `risk` is `--monitor`, and its options stay its flags; a plugin's `key=value`
  options are read by its own row (`src/plugins.rs`: the table, one row each, which also builds the plugin). `PLUGINS__ENABLED` is
  split at the commas that start a plugin, so options keep theirs: `drift:raise_bps=100,clear_bps=50,blocks=5,stale` is `drift` and `stale`. A row marked `replay_only` (`airdrop:token=ADDRESS`) is refused by `run` and `serve` (`plugins::parse_live`) and taken by `replay` (`plugins::parse`). Intents and alerts the plugins raise are written to `intents.jsonl`
  and `alerts.jsonl` under `--out`, each at its first line.
- `--monitor`, with `--shards N` (default 1, at most 256), `--monitor-batch N` (default 32),
  `--monitor-queue N` (default 1,024), `--monitor-out F`, `--monitor-no-wake`, and `--feed F` with `--feed-size N` (default 64 MiB; `--feed` needs `--monitor` or `--plugin risk`, `--feed-size` needs `--feed`) and `--feed-full-every N` (default 10; needs `--feed`; 0 writes none): every update the monitor's publisher emits is also written into a ring in F for readers in other processes, and the sealed side writes every N sealed blocks the full set of its own state beside it, `F.full`, so that a reader can start late or recover from a lap (`crates/rise/rise-feed/DESIGN.md`; `rise-engine/src/sealed/snapshots.rs`).

## Modules

| File | Responsibility |
|---|---|
| `src/main.rs` | The clap surface, the binary's constants (`SEALED_QUEUE` 1,024, `SHARD_QUEUE` 65,536, `CATCH_UP_FETCHES` 16, `SEALED_POLL` 200 ms, `ARCHIVE_TIMEOUT` 60 s), the chain-id check, signals, the shred stream's start and close, exit codes. |
| `src/lib.rs` | The module list. |
| `src/replay_cmd.rs` | The `replay` command: its flags, and the call into `rise-engine/src/replay.rs` with the plugins of `plugins::for_replay`. |
| `src/api.rs` | The `api` command: the routes, query parsing, the error bodies and statuses, the slow-request log, the refresh thread; `src/openapi.json` is the hand-written description it serves. |
| `rise-engine/src/start.rs` | `find_start` and `choose_start`: the own snapshot or the newest state the event log reaches. |
| `src/import.rs` | `run --import`: `start_or_import`, `import_at_tip`, `import_start`, `save_and_start`, `refuse_failed_books`. |
| `rise-engine/src/drive.rs` | The loop shared by `follow` and `run`: shreds and sealed blocks into the `Orderer`, its output to a callback, the stop and the drain; the latency stages and `FollowReport` are in `drive/report.rs` and the sealed fetch in `drive/fetch.rs`. |
| `rise-engine/src/drive/report.rs` | `LatencyReport`, `Stages`, `LeadTimes`, `SlowCall`, `SlowShred`, `FollowReport`: the loop's report and latency bookkeeping. |
| `rise-engine/src/drive/fetch.rs` | The sealed fetch: `fetch`, `block_in_time`, the timeout, back-off and stall accounting (`FetchStats`). |
| `rise-engine/src/latency.rs` | `Histogram`: 256 fixed buckets, eight per power of two from 8 µs, and its `Summary`. |
| `rise-engine/src/ahead.rs` | `Ahead`: a `BlockSource` that fetches up to `depth` consecutive blocks at once while behind. |
| `src/books.rs` | `OrderBook`: `getBookConfig` and `eth_getStorageAt` by block hash, the chain reads besides blocks. |
| `risex-dapp/src/exact.rs` | `Exact`: sets the marks the reducer raised from storage words (`patch`, `at_shred_end`, `wanted`), `shred_words`, the `Words` map. The pending side's `Risex` holds one (`Risex::exact`); the sealed side keeps its own beside its `Risex`. |
| `src/storage.rs` | `read_words`: the slots a block's marks need, read from the node at the block's hash with the grid check's retries. |
| `risex-dapp/src/risex.rs` | `Risex`: a `State` behind `rise_order::Apply` and `rise_plugin::Dapp`, with capped rows of errors, undecodable logs and inexact reports, and the list of opened markets. |
| `rise-engine/src/run.rs` | `run`: checks the start, builds both sides and the channel, joins them, finishes the log, writes the outputs. The options and report types are in `rise-engine/src/options.rs`; `confirm_grid` is in `grid.rs`. |
| `rise-engine/src/options.rs` | `RunPaths` and its lock, `OnError`, `RunOptions`, `RunReport` (generic over the dapp's report and the observer's): the types both sides of a run share. |
| `src/grid.rs` | `confirm_grid` and the `GRID_*` limits: the grid check of a new market, with retries, for the sealed side, the storage read and `backfill`. |
| `rise-engine/src/pending.rs` | `PendingSide`: the callback of `drive` for a run, the rollback's `restore`, the thread, signal forwarding. |
| `rise-engine/src/sealed.rs` | `SealedSide`: applies sealed blocks, pushes them to the log, finds causes, records the stop, starts snapshots. `ToSealed`, `Progress`. |
| `src/glue.rs` | `RisexGlue`, the engine's `Glue` for RISEx: `causes` (what a block did that makes the sealed state untrustworthy), the settling of marks from the node, the status figures, the rows, `RisexReport`; `BookConfigs`, `ExactFiles`. |
| `src/start.rs` | The engine's `find_start` and `choose_start` bound to RISEx's reducer and the labels of its log. |
| `rise-engine/src/sealed/snapshots.rs` | `SealedSide::snapshots` and the snapshot writers (`write_snapshot`, `write_history_snapshot`, `reap`). |
| `src/monitor.rs` | `MonitorOptions` (the monitor's settings) and the plugin and host options they make. |
| `src/plugins.rs` | The table of plugins `--plugin` takes: each row reads its options and builds its plugin; the parser and the builder over it. |
| `rise-engine/src/host/` | `Host`: batching, the doubt, the seal order, `Slot` (a plugin's workers, direct or threads, queues, overflow and rebuild), the outbox and consumer. |
| `risex-risk/src/` | `Risk` (pending half), `RiskWorker` (`RiskOut`, the lines of the output), `Feed` (the ring's sink). |
| `rise-engine/src/follow.rs` | `Digest`, `SealCheck` and the `follow` command's run. |
| `src/backfill.rs` | The fetch pass (`missing`, `run`) and the replay pass (`replay`). |
| `src/scan.rs` | The `scan` command and its report. |

## How it works

### Choosing the start state (`rise-engine/src/start.rs`)

`choose_start` runs on a blocking thread before the shred stream starts. It reads the own snapshot (a
missing file is a first start; one that does not read is set aside with a warning) and opens the history of
the log directory (no `segments/` means a new log). An own snapshot inside a state range is offered to
history as a replay base. The own snapshot is taken when history reaches no later block: it wins a tie
because it costs no replay. Otherwise history's newest state is taken. An own snapshot that no state range
holds is registered as an anchor; failing to register it is logged and does not stop the run. With neither,
`find_start` returns `None`, unless the log is there and cannot be read, which is an error naming why. A run
then fails, naming `risex-audit bootstrap`, or with `--import` imports the chain's state. `rise-engine/src/run.rs::check_start`
then refuses a snapshot of another chain, a sealed queue of 0, and a snapshot whose block hash is not the
endpoint's.

### Starting from the chain (`import.rs`, `run --import`)

Off unless asked: an import is a minute or four of reads (docs/audit/2026-11-override-reader.md), and a mistyped `--log` path must not turn into
one. It happens only when `find_start` found nothing, never over a log that exists and cannot be read (move
the log aside first), and never when any state was found. It needs `--layout` and `--roots`; `--relayers`
gives the relayer fee tier addresses, which storage cannot list, and without it one `WARN` says so.

`import_at_tip` reads the newest block number of `--rpc`, that block's header, and the whole state at it
through `risex-import` (storage reads through `eth_call` with a code override, falling back to
`eth_getStorageAt` batches, so `--rpc` must serve that block's storage: the public endpoint did 50,000
blocks back, a pruning one needs an archive node). A market whose book failed to import refuses the
start (`refuse_failed_books`): nothing is written. Otherwise the state is written to `--out-snapshot` and the
run starts from that file through `find_start`, which with `--log` registers it as an anchor. A crash during
catch-up therefore restarts from that file and does not import again, provided `--snapshot` names the same
path as `--out-snapshot` (with `--log` alone a restart finds the anchor). A crash between writing the file
and registering the anchor, with `--log` alone, imports again: correct, and slow.

Operator notes. (1) The import takes the run's file locks first, before it asks the node anything, so a second
run on the same `--out-snapshot` is refused before it can write it. (2) An own snapshot that exists but cannot
be read (written by another build: `rise-store` reads only the reducer string it is given) counts as nothing on
disk, so with `--import` and no readable log it is replaced by the import, after the usual `WARN` naming it.
That is what makes a deployment self-starting across upgrades, and it costs a re-import per upgrade when
`--log` is not given: keep `--log`, whose anchors any build of the same contracts tag and state revision reads.
`run` without `--import` refuses such a snapshot naming both reducers; `serve` keeps it as `state.snap.written-by-<reducer>`
and imports again, with no budget and whatever `RECOVERY__REIMPORT` says: a state of this build cannot meet the refusal.
(3) Nothing is served during the import: `/healthz` and `/metrics` start with the run, so a liveness probe
must allow the import (25 minutes is more than any measured) or use a separate startup probe. (4) A batch the
node has not answered in 60 s is retried, so a node that accepts connections and answers none cannot hang the
start; after three retries `Patient` waits 30 s and tries again, for an hour, and then the run fails.

### `drive` and the latency stages (`rise-engine/src/drive.rs`)

`drive` owns an `Orderer` starting at the snapshot's block + 1 and one biased `select!`: the stop, the end of
the drain, a shred, a fetched sealed block, a one-minute status line.

- A shred goes to the orderer only if its block lies between the next sealed block and `last_block`
  (unbounded until the stop). An older one is counted in `late_shreds` and, if so, `shreds_after_rollback`.
- The sealed fetch runs as a task on `fetch_on`, the main runtime, so decoding receipts never runs on the
  thread that takes shreds. A request is given up after `FETCH_TIMEOUT` (10 s); failures back off from
  200 ms to 5 s; "not available yet" is asked again every `poll`. `Ahead` fetches 16 blocks at once while
  behind, one at the tip, and 16 again when the chain is `BEHIND` (8) blocks ahead.
- Each `Ordered` item goes to `on_item(item, received, last)`: `received` is when the turn's shred was read
  from the socket, `last` marks the end of a burst. A `Break` from the callback ends the loop at once.

Stages are sampled only after the first block sealed from shreds: `shred_queue` (socket read to the loop
taking the shred), its parts `shred_parse` and `shred_handover`, `shred_queue_first` (index-0 shreds, which
the stream may hold), `shred_to_applied` (socket read to the callback having returned for every transaction
the shred released), `on_tx`, `on_seal`, `on_rollback`, `fetch_poll` and `tail_shred_late`. The report
names the 16 slowest shreds and transactions and the 8 slowest seals.

### Two sides and one channel (`rise-engine/src/pending.rs`, `rise-engine/src/sealed.rs`, `rise-engine/src/run.rs`)

`run` clones the start state into a pending and a sealed `Risex`, and creates one `mpsc` channel of
`sealed_queue` messages (`ToSealed`) and a shared `sealed::Progress`.

**A transaction** (pending side): the monitor publishes notes of an earlier block, the reducer applies the
transaction (`Dapp::apply`, with the shred's words, which settle the marks it raised), the monitor notes what it touched and flushes if the item was the last of its burst. A reducer
error here is counted in `pending_errors` and logged (the first of each block at `warn`, the rest at
`debug`); it never stops the run.

**A seal.** The pending side flushes the monitor, moves its block time (`begin_block`), tells the monitor
the time moved and how far the sealed side has cleared, and sends `ToSealed::Block`; the send waits while the
channel is full. The sealed side (`on_block`) applies the block, pushes it to the event log first, collects
the causes, records the first one in the log directory's coverage whatever `--on-error` says, then either
stops or stores the block number in `Progress::cleared`, notes the end of catch-up at the first block sealed
from shreds, and starts the snapshots that are due.

**A rollback.** The pending side moves its rejected `Risex` into a `ToSealed::Copy`, leaving an empty
stand-in, and waits on a oneshot. The sealed side reaches the request only after every block sent before it,
clones its reducer, gives the copy the old state's reporting setting and settling (`Dapp::copy_for`), answers, and then frees the old state.
The monitor is not flushed before the wait; `rolled_back` republishes from the restored state. If the sealed
side ended meanwhile, `restore` returns `Break` and the stand-in is not pending's state.

**`sealed::Progress`** holds `cleared` (the last block whose causes passed, starting at the snapshot's block)
and `stopped` (block and transaction of the cause the run ended on). The pending side reads `cleared` at each
seal: a suspect period of the monitor ends only when `cleared` has reached the block it began at
(`Monitor::sealed_through`). At the end it reads `stopped` and tells the monitor (`Monitor::stopped`).

### Stop causes and `--on-error` (`glue.rs::RisexGlue::causes`)

Three things make the sealed state untrustworthy: a reducer error on it, a log of a tracked contract that
does not decode, and a market opened on a grid the order book does not store (`rise-engine/src/run.rs::confirm_grid`: up to
5 `getBookConfig` calls at the sealing block's hash, 10 s in all). With `stop` the first cause by
transaction index becomes `RunReport::stopped_on` and the sealed side ends; dropping its receiver ends the
pending side at its next item and ends the drain; no snapshot is written. With `continue` each cause is
logged at `warn` and counted, the run is condemned from the first one (`Progress::condemn`), and `cleared`
stands still from there: nothing after it is checked or saved. If the stop cannot be recorded, the run ends
with that error.

### The monitor (`monitor.rs`)

`Monitor::start` turns touched reporting on in the pending state and publishes everything as one batch per
shard, answered with a full set. Per transaction the loop calls `before_tx` (a batch is never of two
blocks), `note_tx` (publishes at `batch` transactions) and `flush` (end of a burst, before a seal, at the end).

- **Runners.** One shard is called directly on the pending thread (`Runner::Direct`). More are threads,
  each fed by a bounded `sync_channel` of `shard_queue` updates (`Runner::Thread`).
- **Shard queue overflow.** `try_send` never waits. A full queue drops the update, counts `shard_overflows`
  and marks the worker behind; later updates to it are dropped too. `recover`, after each publish, sends a
  `Reset` and the shard's accounts again as one `Batch` when there is room, retrying after 50 ms doubling to
  2 s; the shard then reports a full set.
- **Consumer queue overflow.** Each shard has an `Outbox` on the one bounded queue. A full queue drops the
  message, counts `queue_overflows`, and the next delivery is the shard's full set. At the end an outbox
  that is behind tries its full set at most 200 times, 10 ms apart.
- **Doubt.** A pending reducer error sets `suspect` to that transaction; a rollback clears it; a seal clears
  it once the sealed side has passed its block. Messages carry `suspect`.
- **Consumer** (`consumer.rs`): one line per change (`shard`, `block`, `tx`, `user`, `address`, `market`,
  `verdict`, `balance`, `margin`), one per unit of a full set (`"full": true`), and a `{"suspect": ...}`
  line when the doubt changes. A failed write is counted (`write_errors`) and the first is logged; the loop does not wait for it.

### Signals, the drain and snapshots

`main.rs::signals` counts Ctrl-C, SIGTERM and the expiry of `--seconds`: the first count is `stop`, the
second `hurry`. In the threaded mode both cross to the pending thread over oneshot channels whose senders
`run` keeps until the pending side has ended (`rise-engine/src/pending.rs::forward`). At the stop `drive` fixes `last_block`
at the pending tip, takes shreds of that block and no later one, and keeps fetching until nothing pending is
unsealed. `hurry`, or `DRAIN_TIMEOUT` (60 s), ends the drain where the sealed side stands; `unsealed` then
names the blocks left and the exit code is 3. `follow` has no `hurry` and treats an unfinished drain as an
error.

Every `snapshot_every` sealed blocks the sealed side clones its state (timed as `snapshot_copy`) and a
spawned task writes it on a blocking thread; one write at a time, and a write still running is not waited
for. With a log directory a history snapshot is started at every block whose number is a multiple of
`history_every`, until a cause was recorded. Failed writes are counted and do not end the run. At the end,
after the log writer is finished, `write_outputs` writes the two row files, and the final snapshot unless the
run ended on a cause.

### `backfill` and `index`

The fetch pass lists what the log lacks inside the floor and ceiling (`missing`: newest first, split at
version boundaries and into pieces of at most `segment_blocks`), fetches each piece with `concurrency`
requests at once (5 tries a block, 60 s a request, a block answered for another number refused) and writes
it with `rise_log::write_segment`. A piece with a failed block is not written. A standing run lists the log
again after every segment and idles `--idle` seconds after a pass that wrote nothing. `--replay` runs
`History::fill_snapshots_with` on a blocking thread and calls `confirm_grid` for every `OpenMarket` log of
the perps manager; a stop is a result in the report, not an error. `index` runs
`risex_index::build::build` on a blocking thread and sets its stop flag on the first signal.

## Invariants

1. A sealed block is never skipped by the sealed side: the send waits on a full channel (`rise-engine/src/pending.rs`;
   `tests/split_thread.rs::a_full_queue_makes_a_threaded_pending_side_wait_and_loses_nothing`).
2. A rollback's copy is the sealed state after exactly the blocks sent before the request (`rise-engine/src/sealed.rs`;
   `tests/split.rs::a_rollback_waits_for_the_sealed_side`).
3. A run ends in the state a reference `Follower<Risex>` ends in, joined and threaded
   (`tests/split.rs::the_split_ends_where_the_follower_does`, `tests/split_thread.rs`).
4. After a stop cause nothing is applied or logged and no snapshot is written (`rise-engine/src/run.rs::write_outputs`;
   `tests/split.rs::nothing_after_a_stop_cause_is_applied_or_logged`).
5. A stop is recorded in the log directory before the reports, also with `continue`, and no history
   snapshot follows it (`rise-engine/src/sealed.rs::on_block`;
   `tests/run.rs::the_stop_is_recorded_before_the_reports_are_written`).
6. A snapshot is of the block in its header (`tests/split.rs::a_snapshot_is_of_the_block_it_is_named_for`).
7. A pending-only error does not stop the run (`tests/run.rs::pending_only_error_does_not_stop`).
8. The loop waits for neither the consumer, a shard nor the event log (`tests/monitor.rs`,
   `tests/monitor_shards.rs::the_loop_does_not_wait_for_a_stopped_shard`,
   `tests/run.rs::a_stalled_log_does_not_delay_the_loop`).
9. The monitor's units equal a full pass for any shard count, after a reset and after a rollback
   (`tests/monitor_shards.rs`, `tests/monitor.rs`, `tests/monitor_log.rs`).
10. A monitor batch never spans a block or a change of block time (`monitor.rs::before_tx`;
    `tests/monitor_batch.rs`).
11. The consumer is not told "settled" before the sealed side passed the block that made the state suspect,
    and a run ended on a cause leaves the consumer told the state is suspect (`tests/monitor_split.rs`).
12. Nothing noted is published from the stand-in after a rollback that did not complete
    (`rise-engine/src/pending.rs::finish_monitor` and its unit test).
13. The sealed fetch never runs on the pending thread
    (`tests/split_thread.rs::fetches_do_not_run_on_the_pending_thread`).
14. The backfill never touches `open.rxl` and leaves no partial segment
    (`tests/backfill.rs::open_rxl_is_not_touched`, `stop_mid_segment_leaves_no_file`).
15. Error, undecodable and inexact rows are capped at `ROWS_KEPT` (1,000) while the counts go on
    (`risex.rs`; `tests/run.rs::error_rows_are_capped`).

## Decisions

- **The pending side has its own thread.** Joined, the sealed side's apply ran between two shreds; offline
  the thread took `shred_to_applied` from 103 to 51 µs at p50 and from 447 to 255 µs at p99 (hot-loop-split
  §3). Not done: the shred stream on that thread too. It was built and reverted, because the receive stamp
  would then hide the kernel-buffer wait and parse and apply would share a thread (§6).
- **Periodic snapshots are a clone plus a spawned write.** Writing straight from the sealed state was tried:
  12 to 15 ms a write against a clone of 0.4 to 1.3 ms, no gain for the pending side, a larger sealed
  backlog (hot-loop-split §4).
- **A rollback's old state is freed on the sealed side, after the answer.** `clone_from` into the old state
  was measured and not kept: it drops the old state before answering (hot-loop-split §8).
- **Stop by default.** "A state that can no longer be trusted is not followed further and not saved";
  `continue` is "for a verification run that has to see everything that goes wrong" (`rise-engine/src/run.rs` header). With
  `continue` the first cause condemns the run and `cleared` stands still from there (`Progress::condemn`);
  hot-loop-split §8 first ruled that it advances, and the code does not. The stop is
  recorded either way, because a replay of the log cannot see an unconfirmed grid or an undecodable log
  (`rise-engine/src/sealed.rs::on_block`).
- **The grid is read by block hash**, so it is the grid of the block applied (`books.rs`), and the call is
  bounded because an unanswered one hung the run (hardening §7). The read exists because `OpenMarket` does
  not carry the stored grid (hardening §4).
- **Read-ahead of 16 while behind, 1 at the tip**: one block at a time would barely outrun the chain, and
  polling the tip should cost one request (`rise-engine/src/ahead.rs`).
- **`RunReport::ok` needs at least half of the blocks after catch-up sealed from shreds**: a run whose
  stream was starved for half an hour had reported ok (hardening §2).
- **The monitor's batch is 32, flushed at the end of a burst and not by a timer.** 32 met the 3 µs average
  target in the replay and 8 did not; the `last` parameter was chosen so that a quiet minute never holds a
  verdict back ([monitor-loop-cost §4](../../docs/audit/2026-11-monitor-loop-cost.md)).
- **The wake filter (`wake`) is the default** and `--monitor-no-wake` keeps the exact recheck for comparing; **one shard is a
  direct call**, since a thread costs the loop a hand-over and wins only above a measured per-move cost
  ([liquidatable-monitor §3, §4](../../docs/audit/2026-11-liquidatable-monitor.md)).
- **`follow` checks at every seal and at the end.** The end check alone "would prove little: a rollback
  copies sealed over pending and so hides any difference before it" (`rise-engine/src/follow.rs` header).
- **The backfill writes whole segments from receipts, newest gap first, and relists after every segment.**
  A logs-based fetch moves more data for the same node time; relisting came from a test where a new gap
  waited behind the old range ([backfill §7, §9](../../docs/audit/2026-11-backfill.md)).
- **Reason not recorded:** the values of `SEALED_QUEUE` (1,024), `SHARD_QUEUE` (65,536), `DRAIN_TIMEOUT`
  (60 s) and `STREAM_LOST_AFTER` (60 blocks) are stated in the code without a reason for the number.

## Failure modes

| What goes wrong | How it shows | What the operator does |
|---|---|---|
| A stop cause on the sealed state | `ERROR ... the sealed state cannot be trusted: stopping`; exit 2; `stopped_on`; `errors.jsonl`; the stop in the log directory's coverage | Restart from a fresh `risex-audit bootstrap`; an undecodable log is how a contract upgrade shows (`rise-engine/src/run.rs`) |
| A sealed block whose parent is not the last block applied | `ERROR ... the sealed state cannot be trusted: stopping` with both hashes; exit 2, whatever `--on-error` says; nothing of the block is applied or logged | Find out which fork the endpoint serves, then restart from the snapshot |
| `--on-error continue` past a cause | one `WARN ... no snapshot is written from here`; no periodic or final snapshot, and the monitor is told the state is suspect for good | Restart from the last snapshot (the one before the cause) |
| A monitor shard or consumer thread ends, or a write of the verdicts fails | `shards_dead`, `consumer_gone`, `panicked`, `write_errors` in the monitor report (`ok()` is false); a dead shard ends the run with an error naming it | Restart; the verdicts had stopped |
| Another process holds the log directory or the snapshot path | an error naming the lock file; a backfill takes `backfill.lock` and runs beside a live run | Stop the other process |
| The stop cannot be recorded | `ERROR ... the stop could not be recorded: ending the run`; the run's error | Fix the log directory, then as above |
| Drain not finished | `ERROR ... the drain ended with blocks unsealed`; exit 3; `unsealed` | Restart from the snapshot, which is of the last sealed block |
| Sealed endpoint slow or failing | `WARN sealed block fetch failed`, `sealed side stalled at block N`, later `sealed side advances again`; `fetch_timeouts`, `fetch_errors`, `stalled_seconds_max` | Nothing while it recovers; pending goes on from shreds (hardening §2) |
| Shred stream lost or starved | `WARN shred stream gap`, `shred stream closed`, `no shred arrived while sealed blocks advance`, `pending is not ahead`; exit 1 through `ok()` | Check the link and the WebSocket endpoint; the state stays correct from receipts |
| Rollback | `WARN rollback: pending did not match the sealed block`, with its cause | Nothing; a high rate means the stream arrives late (hardening §2) |
| Sealed side lags | `WARN the sealed queue is full`; `sealed_backlog_max`; `confirming a market's grid held the sealed side` | Find what holds the sealed side |
| A snapshot write fails | `ERROR ... write failed`; `snapshot_failures`, `history_snapshot_failures` | Check the disk; the snapshot before it stays and the next interval tries again |
| The event log cannot take a block | counted in `RunReport::log`; not part of `ok()` | Run a standing `backfill`, which fills the gap (backfill §9) |
| A side panics | error `the sealed side panicked` or `the pending thread panicked` | Restart from the last snapshot |
| Start refused | an error naming the chain, the block hash, or `nothing to start from` | Give the right endpoint or snapshot, or run with `--import` |
| `--import` refused or failed | `the import has no order book for market N: why`, or the storage read error after up to an hour of retries; nothing written | Fix the endpoint (an archive node), or inspect with `risex-audit bootstrap` |
| Consumer or shard too slow | `queue_overflows`, `shard_overflows`, `shard_resets`; full sets in the output | Raise `--monitor-queue` or `--shards` |
| A backfill block cannot be fetched | `WARN ... the segment is left unwritten`; `failed_segments`; exit 1 | Run again; finished segments are not fetched again |
| The replay stops in a range | `stops` in `ReplayReport`; exit 1 | State in that range ends before the stop, which stays in `coverage.json` until removed by hand (backfill §11) |

## Tests and proofs

Unit tests in `src/`: `main.rs` (a SIGTERM stops, a second hurries, the time limit never hurries),
`rise-engine/src/latency.rs` (bucket bounds and quantiles), `rise-engine/src/pending.rs` (invariant 12; a panic on the thread is an error).

| File under `tests/` | Proves |
|---|---|
| `common/mod.rs` | Shared fixtures: shreds and a sealed source built from the same blocks. |
| `follow.rs` | `drive` and `SealCheck`: seals from shreds, a corrupted shred rolled back, catch-up without shreds, the drain, stream gaps, late shreds, fetch counters, each latency stage, a slow or panicking source. |
| `run.rs` | The reducer in the follower; every stop cause with `stop` and `continue`; the start checks; grid calls that differ, fail or hang; `Ahead`; periodic and final snapshots; signals; `ok()`; the event log and history snapshots; a start from history. |
| `sides.rs` | The pending side against a sealed side that takes nothing and an observer cut off by a rollback; the copy a rollback hands pending keeps its switches. |
| `split.rs`, `split_thread.rs` | The two sides against a reference follower, joined and threaded (invariants 1 to 6, 13); signals reaching the thread; a stop cause on a silent chain; a sealed-side panic. |
| `start.rs` | Every branch of `choose_start`, including a damaged log and a stop that is not replayed through; `find_start` with nothing on disk and with a damaged log. |
| `import.rs` | The import on an empty chain written, anchored and read back; a failed book writes nothing; an import is never reached when a state is found. The live import is `docs/audit/2026-11-start-from-scratch.md`. |
| `monitor.rs`, `monitor_batch.rs`, `monitor_shards.rs`, `monitor_split.rs` | The monitor inside a run and alone (invariants 8 to 11). |
| `monitor_log.rs`, `monitor_touched.rs` (ignored, need a log) | The monitor against the full pass over a recorded log, with injected rollbacks; what a stretch touches. |
| `seal_cost.rs` (needs `RISEX_LOG_DIR`) | What a seal costs the loop: the harness of hot-loop-split. |
| `backfill.rs`, `replay.rs` | The fetch pass against a fake node (invariant 14); the checked replay and a grid that stops a range. |
| `books.rs` (ignored), `scan.rs` | `getBookConfig` against mainnet; the three buckets of `scan`. |

Benchmark: `benches/width.rs` (criterion), the monitor on 1, 2, 4 and 8 shards over 16 times the fixture's
accounts. Documents: hot-loop-split (the split, equality over 12,368 mainnet blocks with 247 injected
rollbacks), [latency](../../docs/audit/2026-11-latency.md) (the stages),
[live-ordering](../../docs/audit/2026-11-live-ordering.md) (`follow`), liquidatable-monitor and
monitor-loop-cost (equality with the full pass, batching), hardening (the soak), backfill (byte-identical
segments, kill and resume), [index-store](../../docs/audit/2026-11-index-store.md) (the store `index` builds).

## Known limits

`bin/risex-indexer` has no `// shortcut:` comment; these are from the audit documents and the code.

- **Marks and storage** (`--layout`, `--roots`; `docs/audit/2026-11-exact-from-storage.md`). The pending
  side settles a mark only from the words of the shred that raised it: a mark raised while a block is applied
  from receipts (a catch-up, or the block after a rollback) is left marked in the pending state, and the sealed
  side, which reads the node at every block, settles it. A start with books missing therefore leaves the pending
  state unknown for every account touched before the run follows shreds. A sealed read that fails after its
  retries leaves the marks and counts them. A lost book itself, and history replays (`rise-history` replays the
  log without storage), are not covered.
- The split's live proof is partial: no live run had a rollback, a sealed-side lag or a stop cause, and the
  break-off flush has no deterministic test (hot-loop-split §8). Where the stream task belongs is open (§6).
- Live, a shred carries about 1.5 transactions, so batches are about 1.4 and `--monitor` adds about 150 µs
  at the median of `shred_to_applied`; a flush deferred by a timer is not built (monitor-loop-cost §7).
- The consumer only writes JSON lines; `suspect_periods` is read from the first shard's outbox only
  (`monitor.rs::finish`); `Publisher::start` folds on one thread (monitor-loop-cost §8).
- A sealed-block reorg is a stop only with a source that gives the parent hash (the node does); nothing re-seeds a stopped run; numbers exist only in the log and
  the exit report; a stream gap marks the newest pending block broken whichever block lost shreds
  (hardening §8).
- The backfill has no throttle beyond `--concurrency` and slows a catching-up indexer on the same link;
  the replay does not stop on an undecodable tracked log; the full v0.1.30 range was not fetched
  (backfill §9, §11).
- The index does not cover the open segment (`crates/risex/risex-index/src/build.rs` header); `drive` is over
  the line limit and its split is deferred (`docs/audit/2026-11-refactor.md`).
