# RISEx perps local-state indexer: design

Date: 2026-11-10. Status: draft for approval. Nothing is built yet.

Items marked **(call)** were decided by the author of this document, not by the project owner, and are open to
override. Every latency and memory number is a target or estimate unless it says "measured".

## 1. Intent

Build a Rust service that reconstructs RISEx perps state (order books, accounts, positions, margin inputs) locally
from on-chain events, so that consumers such as the liquidator and risk bot read state in-process, with no `eth_call`
on any runtime path.

Why: `eth_call` is slow and rate-limited, the existing Ponder subgraph is an analytics store and not a low-latency
state machine, and RISE's event volume makes a naive "store every log in Postgres" design too large.

## 2. Goals, non-goals, anti-goals

Goals

- After a one-time state import at a pinned block (section 11a), state is built only from events, plus the
  documented gap workaround in section 11.
- State is exact per transaction index, and matches the contract's **projected** views (stored position plus
  matched-but-unsettled maker fills), not only settled state.
- Reversed by `2026-11-13-history-design.md` (plan 15): an event log of sealed blocks is kept. Snapshots stay
  the restart point; a reducer change still re-bootstraps from chain state (section 11a) until a later plan
  replays the log.
- Read speed is a primary goal: consumers read native Rust structs, not results of a local EVM call.
- A snapshot can be copied to another machine, including another CPU architecture, and continued from there.
- Sized for 1,000+ markets and 100,000+ users on one machine.

Non-goals

- Spot exchange state. Events from the shared `OrdersManager` are filtered to the perps protocol address.
- Analytics, history queries, and dashboards. The Ponder subgraph keeps that job.
- A network query API in the first version (see section 5, read path).
- Changing the deployed contracts. The indexer works with events as deployed.

Anti-goals

- Serving state that has silently diverged from the chain. On any detected divergence the service marks its state
  unverified and alerts; it does not keep answering as if nothing happened.
- A database on the hot path.

## 3. Decisions made by the project owner

- Language and libraries: Rust, alloy, with foundry/anvil for backtesting.
- Projected state is required (not settled-only).
- No event log is kept: **reversed**. The owner approved `2026-11-13-history-design.md`, which keeps an append-only
  log of every sealed block's logs of the tracked contracts (built in plan 15, `docs/audit/2026-11-event-log.md`).
  The rest of this document was written under the first decision and says so where it matters.
- Deployed contracts are fixed. Gaps are reported with a suggested contract fix (section 10).
- No `eth_call` at runtime.
- Replay starts from a state read at a pinned recent block, with a reducer for the current contract version only.
  Historical contract versions are out of scope.
- The first consumer is the Rust risk bot (`risex-risk-bot`, branch `tudo/riskbot-rust`, crate `riskbot`).
- Margin must match the contract's mark price exactly. The owner's position is that the current contracts emit
  enough events to rebuild the mark; the audit confirms it.

## 3a. Prior art to reuse

The Rust risk bot already contains a shred-driven mark-price replica (`riskbot/src/replica/`, about 4,400 lines,
written against the v0.1.29 `RISExOracle`, risex-contracts `82b1a5421`):

- `model.rs`: a pure, bit-exact port of `LibMarkPrice` (premium EMA, median, sampling gate). No I/O.
- `core.rs`: applies shreds, checks each `PerpsPremiumEmaUpdated` against its own computation, and flags any oracle
  storage write in the shred's `stateChanges` that no event announced.
- `stream.rs`: a reconnecting shred WebSocket client that reports sequence gaps.
- `layout.rs`: the oracle's storage layout and address discovery.

It establishes that shreds carry storage diffs, that the Stork event is `ValueUpdate`, and that the mark's inputs
are all announced by events. It still reads chain truth once per block through Multicall3 to reconcile; this design
replaces that with the storage-diff check and moves `eth_call` to setup and verification only. The oracle module of
`risex-state` and the shred source should be extracted from this code, not rewritten.

## 4. Measured facts

Sample: 240 consecutive RISE mainnet blocks (chain id 4153, blocks 26,708,334 to 26,708,573, 1 s block time), fetched
with `eth_getBlockReceipts` from the archive RPC. This was a quiet window with very few fills (332 `OnTakeLevel`
events), so ratios must be re-measured on a busy window before frame sizes are fixed.

- 58,185 txs and 168,280 logs: about 242 tx/s and 700 logs/s.
- Raw log bytes (address + topics + data): 36.5 MB, or 152 KB per block, 13.1 GB per day.
- Logs per tx: mean 2.9, p50 2, p90 3, p99 54, max 108. The tail is oracle push txs (1.6% of txs).
- Byte share: `PlaceOrder` 35.5%, a Stork oracle event (topic0 `0xe24720f4…`, emitter `0xacC0a0cF…`, the `stork`
  address in `risex-contracts/config/mainnet.toml`; not a RISEx contract, so its ABI is not in the forge output) 15.8%,
  `PerpsImpactPricesUpdated` 14.1%, `OrderWithClientId` 11.8%, `OracleData` 10.5%, `CancelOrder` 8.2%.
- Two sampled blocks used 127M and 549M gas of the 2.25B limit.

Compression on 80 held-out blocks (12.19 MB raw):

| Encoding | Size | Ratio |
|---|---|---|
| zstd-3, one block per frame | 1.07 MB | 11× |
| Sign-aware word-trim + event id, zstd-3 + 64 KB dictionary, one block per frame | 593 KB | 20.6× |
| Same trim, zstd-19, 80 blocks per frame | 400 KB | 30.5× |

Rejected after measurement: Solady `cdCompress` stacked on the trim (3–4% worse after zstd), columnar layout
(worse than rows), xz (5% smaller, much slower decode).

Contract facts

- Ids are compact: `marketId` u16, `userId` u32, tick u24, order size in u32 steps.
- Order ids embed the owner and side: `RestingOrderId` is side (1 bit) + `userId` (32) + slot (7, so 128 slots);
  `WideOrderId` (56 bits) adds a resting/ephemeral bit and a 20-bit nonce for ephemeral orders.
- `OnTakeLevel` (taker fill at one tick) names no makers. Makers are settled later by `OnSettleMakerChunk`, which
  names the maker order. Between the two, the contract's views already count the maker as filled.
- Stored position is 64 bytes: `int128 size`, `int128 quoteAmount`, `int128 lastFundingPayment`, leverage, margin
  mode, `uint112 isolatedUsdcBalance`.
- RISE shreds are per-tx mini-blocks delivered over WebSocket in about 3–5 ms. Each carries receipts, a starting
  log index, and the storage slots the tx changed. Shreds are pre-confirmation data until the block seals.

## 5. Architecture

As built (`risex-indexer run`, plan 23):

```
 pending thread (its own current-thread runtime)       main runtime
 ┌──────────────────────────────────────────────────┐
 │ shred WS ─► stream ─► Orderer ◄──────────────────┼─── sealed fetch, read-ahead ◄── receipts (RPC)
 │                         │                        │
 │                         ├─► pending Reducer      │
 │                         │   liquidatable monitor │
 └─────────────────────────┼────────────────────────┘
   seal: the Arc<Block>    │  bounded channel (sealed_queue): pending waits when full
   rollback: copy asked    │  ◄── the copy, of exactly the blocks sent before
                           ▼
   sealed side (the run's task, main runtime):
     sealed Reducer ─► event log writer (own thread)
     stop causes, grid check of a new market
     history and periodic snapshots (copied here, written on another task)
```

- **One writer per state.** The pending side alone writes the pending state and the sealed side alone the sealed
  state, each in chain order. The chain is sequential, per-tx exactness is required, and cross-margin accounts span
  markets, so sharding by market would not be clean. The pending side (the orderer, the pending reducer, the
  liquidatable monitor and the shred stream) runs on an OS thread of its own with a current-thread runtime; a seal
  there only sends the block it already holds. The sealed side applies those blocks and does everything a sealed
  block asks for, on the run's task of the main runtime, where the sealed fetch and its read-ahead run too. A
  rollback asks the sealed side for a copy of its state through the same channel, so the copy is of exactly the
  blocks sent before it. Tests join both sides on one task. The thread is not pinned. Current load uses a small
  fraction of one core at the per-event targets in section 9.
- **No I/O on the reducer thread.** Stages are joined by fixed-size single-producer, single-consumer rings.
  Snapshotting runs on another thread. As built, the pending thread reads the shred socket (its only I/O); stages
  are joined by bounded channels.
- **No disk write on the hot path.** The chain is the source of truth; anything after the last snapshot is
  refetched from receipts.
- **Scaling.** Writes scale vertically. Reads scale by running more replicas, each booted from a snapshot.
  Backfill parallelises decode and compression across blocks; apply stays sequential.
- **Read path.** First version: the Rust risk bot links the library and reads the delta ring in-process. Today it
  reads positions, open-order totals, account health, and mark price through Multicall3; those reads are what
  `risex-views` must replace first. A network API is a later, separate component **(call)**. If it is built, it keeps its own copy of state fed by deltas, so readers
  never block the writer.

## 6. Components

| Crate | Job | Rule |
|---|---|---|
| `risex-abi` | alloy `sol!` bindings generated from forge ABIs; registry mapping `(emitter, topic0)` to a u16 event id | Versioned; the registry is stored in snapshots |
| `risex-source` | `LogSource` trait; shred WebSocket, `eth_getBlockReceipts`, and file-replay implementations | The only crate with network I/O |
| `risex-order` | Merges shreds and sealed blocks into one stream of `Tx`, `Seal`, `Rollback`; detects and refetches gaps in shred indexes | Owns all pending-versus-sealed logic |
| `risex-state` | The reducer: `apply(&mut State, &Event, Pos { block, tx_idx, log_idx, timestamp })` | Pure. No I/O, async, clocks, floats, or iteration-order-dependent results |
| `risex-store` | Snapshots and their manifest | Never on the hot path |
| `risex-views` | Read functions over `&State`, computed on demand: one account's margin, balances and health, a sweep of every account, a market's prices, funding and depth. Not kept incrementally from deltas: a sweep of all 13,800 non-empty accounts takes about 45 ms (`docs/audit/2026-11-views-verification.md`) | Pure; never writes state. A number that depends on something the state does not know is `None` with a reason |
| `bin/risex-indexer` | Wiring, config, metrics | |
| `bin/risex-bootstrap` | One-time state import at a pinned sealed block (section 11a) | Setup only; never runs beside the reducer |
| `bin/risex-verify` | Differential and shadow checks (section 12) | With `risex-bootstrap`, the only places `eth_call` is allowed |

Modules inside `risex-state` map one-to-one to Solidity libraries (book, settlement, position, funding, oracle, fee,
collateral, risk), each with a doc comment linking the source file it mirrors.

Conventions follow `risex-backbone`: Rust 2024, alloy 1.8.x, tokio at the edges only, opentelemetry metrics, the same
workspace lints.

## 7. State model

Dense indexes replace hash maps wherever the contract's ids allow it.

- **Markets:** `Vec<Market>` by `marketId`. Holds config, funding accumulator, oracle inputs (index, mark inputs,
  impact prices, premium EMA), and the book.
- **Accounts:** `Vec<Account>` by `userId`. The address-to-`userId` map is used only when decoding events that carry
  an address.
- **Positions:** 64-byte records mirroring the contract struct. Each account keeps a small sorted list of
  `(marketId, position)`.
- **Orders:** one slab of roughly 40-byte records with u32 handles and a free list. Lookup is by
  `(marketId, userId, slot)` derived from the order id, with no hash.
- **Book level:** per side, a sorted map from tick to level with best bid and ask cached. A level holds the FIFO of
  order handles (including tombstones, as the contract keeps them), cumulative claimable steps, and its pending
  fill segments (`sizeSteps`, `matchSeq`, funding snapshot, taker fee).
- **Numbers:** `i128`/`u64`/`u32` where the contract uses them; 256-bit only for intermediate multiply-divide. All
  rounding matches the Solidity source.

Two layers per account, because projected state is required:

- **Stored:** changes only when a settlement event arrives (`OnSettleMakerChunk`, taker settlement, risk actions).
- **Pending:** chunks the reducer computes itself when `OnTakeLevel` arrives, by intersecting the fill with the
  level's FIFO, exactly as the contract's projection libraries do.
- **Projected = stored + replayed pending chunks**, using the same ordered transition as the contract.

Every `OnSettleMakerChunk` is a checkpoint: the reducer has already predicted that chunk (maker, size, tick). A
mismatch is a divergence (section 11).

The queue mirror must reproduce: FIFO order and tombstones, cancels that retain unclaimed fills, reduce-only
shrinks (`ReduceOnlyOrderAdjusted`), expiry by TTL against block timestamp, chunk boundaries (rounding is per
chunk), and per-segment funding and fee snapshots.

## 8. Ordering, versioning, rollback

- Every delta carries `(block, tx_idx)`. State is defined after each tx, not only after each block.
- Shreds are applied as they arrive, to a pending state. Decided in plan 6
  (`docs/audit/2026-11-live-ordering.md`), replacing the undo journal and the receipts-root comparison first
  written here:
  - **Two states, no undo journal.** The follower keeps a sealed copy and a pending copy of the state. A
    rollback is `pending = sealed.clone()`. State memory doubles and every transaction is applied twice; no
    mutation needs an inverse. Measured rollback rate on mainnet: 1 in 601 blocks, in each of two 600-second
    runs.
  - **The seal check compares with fetched receipts**, one `eth_getBlockReceipts` per block, which also feeds
    the sealed state. No receipts root is recomputed.
  - **A block matches when its log-bearing `(tx_hash, logs)` sequence and its timestamp match.** Transactions
    without logs change no reducer state. Measured: shreds carry every transaction of the block, but the hash
    they give the system deposit transaction at position 0 usually differs from the sealed one, so log-less
    transactions cannot be part of the rule. On a match the block is sealed from shreds. Otherwise pending is
    rolled back, when it holds anything at or after that block, and the block is applied from its receipts.
  - **An incomplete block is completed, not rolled back** (plan 12, `docs/audit/2026-11-tail.md`). When the
    receipts arrive before the block's last shreds, and pending is still in that block, at the block's
    timestamp, holding a clean prefix of its log-bearing transactions, pending is given the block's
    transactions after the last log-bearing one it holds (a log-less one among them may be one it was
    already given; it changes no state), and nothing is undone. The block counts as applied
    from its receipts and in `completed_blocks`; its later shreds are dropped as late. Pending in a later
    block, or a prefix applied at another timestamp, still rolls back. So a rollback means pending held
    something the chain does not, or held it in the wrong block or at the wrong time. One half hour on
    mainnet: 55 completions, no rollback (42 rollbacks in the run before, all of this kind).
  - Both rollbacks seen were a sealed block fetched before the block's last shreds arrived. No shred log and
    no shred timestamp differed from the sealed block in 1,194 blocks.
  - Shreds are buffered for at most 64 blocks past the sealed tip; a block further ahead is applied from its
    receipts.
- Snapshots are taken only at sealed blocks, so they never contain state that can roll back.
- **Stop policy (plan 9, `docs/audit/2026-11-hardening.md`).** `run` ends itself, with exit code 2 and without
  writing the state, on the first of: a reducer error applied to the sealed copy; a log of a tracked contract
  in a sealed block that does not decode (how a contract upgrade shows); a market opened on a grid the order
  book does not store. The log line names the block, the transaction and the cause. Errors on the pending copy
  alone are counted and do not stop it: a rollback takes them back. Re-seeding is a fresh bootstrap by whoever
  supervises the process; `--on-error continue` keeps record-and-continue for verification runs.
- **Start-up checks.** Before anything is applied, the endpoint's chain id must be the snapshot's and its hash of
  the snapshot's block must be the snapshot's.
- **Block time.** Every sealed block sets the block time on both copies, also one without a log.
- **A market opened after the bootstrap** is created from its `OpenMarket` event with an empty book on the
  event's grid. The contract stores the grid from another argument that no event carries, so `run` confirms it
  with one `getBookConfig` call at the sealing block's hash and stops if it differs.
- **The sealed fetch** gives a request up after 10 s, backs off from 200 ms to 5 s on failures, logs a block that
  has not arrived for 30 s, and returns to 16 fetches at once whenever shreds show the chain 8 blocks ahead.
  It runs on its own task (plan 11), which the follow loop aborts when it ends. A panic on that task ends
  the run with an error: that covers `follow`'s source. `run`'s source reads ahead on tasks of its own,
  turns a panic there into a transport error and retries, and its requests in flight live up to 10 s past
  the run; neither was changed.
- **The shred stream** (plan 11, `docs/audit/2026-11-first-shred-and-queue.md`) parses a frame in one pass,
  and for `run` and `follow` without its `stateChanges`, which they do not read. It delivers a block's
  first shred at once: the hold that waited up to 100 ms for a second copy of it is off by default
  (`StreamConfig::dup_hold`), because no copy came in 4,550 mainnet blocks. `tail` keeps the hold: no
  sealed block corrects it. If a differing copy ever
  comes, pending applied the first one and the seal check rolls it back. The stream counts such copies.
- **No reorg handling.** Sealed blocks are treated as final (section 15).
- **Contract upgrades (call):** the reducer has versions keyed by activation block. If a proxy `Upgraded` event
  points at an implementation the binary does not know, the service marks state unverified and alerts.

## 9. Performance and memory targets

Targets, to be enforced by a replay benchmark over real logs in CI:

- Per event: decode 50–100 ns, apply 100–300 ns, journal plus delta publish about 40 ns.
- Per tx: about 1 µs for a typical 3-log tx; about 30 µs for a 100-log oracle push.
- End to end is dominated by shred delivery (3–5 ms). Sub-millisecond is the in-process figure.
- No allocation per event on the reducer thread; slabs and rings are preallocated.

Memory estimate for 1,000 markets and 100,000 users:

| Item | Assumption | Size |
|---|---|---|
| Accounts | 100k × ~256 B | 26 MB |
| Positions | 10 active markets per user | 64 MB |
| Orders | 2M live × 40 B | 80 MB |
| Book levels | 2,000 active levels per market | ~130 MB |
| Undo journal | Unsealed txs only | a few MB |
| Total | | ~300 MB |

The assumptions (markets per user, live orders, levels per market) are guesses to be replaced with mainnet counts.

As built and measured (plan 10, `docs/audit/2026-11-latency.md`). `run` times the live path all the time and
puts the figures in its report, as count, p50, p90, p99, p99.9 and maximum in microseconds. Under `latency`,
for shreds taken after catch-up: `shred_queue` (socket read to the loop taking the shred: parse, the hold of
a block's first shred, the channel), `shred_queue_first` (the same for index-0 shreds), `shred_to_applied`
(socket read to the pending state holding the shred's transactions), `shreds_untimed` (shreds that released
no transaction) and `slowest` (the 16 slowest shreds). For the whole run: `on_tx`, `on_seal` and
`on_rollback` (one consumer call each). Beside it, `snapshot_copy` (the copy of the sealed state for a
periodic snapshot). The `following` line carries the p50 and p99 of `shred_to_applied` so far. Plan 11
added, under `latency`: `shred_parse` (socket read to the frame being a shred), `shred_handover` (from
there to the loop taking it, shreds with an index other than 0), `fetch_poll` and `fetch_poll_total_us`
(each poll of the sealed fetch by the loop, and their sum); and beside it `first_copies` and
`first_copies_differing` (a block's first shred seen again, and seen again with other content). A stream
disconnect is logged with the bytes and seconds of the connection that ended.

One half hour on mainnet at 257 transactions per second: `shred_to_applied` 47 µs at p50 and 639 µs at p99;
a block's first shred waits 9.2 ms at p50 and 100 ms at p99 in the stream's hold; one transaction applies
in 2 µs at p50, a seal in 0.7 ms, a rollback in 3.3 ms. A full sweep of the views is 43 ms. The replay
benchmark in CI and the per-event targets above are still not built.

Plan 12 added, under `latency`: `slowest_tx` and `slowest_seal` (the 16 and 8 slowest consumer calls, each
with its block, transaction, size, time and wall-clock start) and `tail_shred_late` (for a block applied
from its receipts after catch-up, from the end of its fetch to each shred of it that came afterwards); and
`completed_blocks` among the orderer's counters. `risex-audit shadow` reports `apply_micros_total` and
`slowest_txs`, so a call that was slow live can be replayed offline. Measured (`docs/audit/2026-11-tail.md`):
the receipts beat those shreds by 262 ms at the median and 1.2 s at most; the three slowest live calls (9 to
16 ms) each take under 28 µs in the reducer offline, so the loop's rare stalls of 50 to 70 ms are not the
cost of applying those transactions; by the plan's rule the thread was not running, and why is not known.

After plan 11 (one half hour at 222 transactions per second): `shred_to_applied` 39 µs at p50, 383 µs at
p99 and 1.7 ms at p99.9 (it was 29 to 37 ms); a block's first shred waits 35 µs at p50 and 255 µs at p99;
the parse is 8 µs at p50. The slowest shreds are now those that wait behind one slow apply in the loop.

After plan 23 (`docs/audit/2026-11-hot-loop-split.md`), `on_seal` is the pending side's part of a seal only (the
block time, the monitor's calls and the send to the sealed side); the sealed apply, the event log, the stop
causes, the grid check and `snapshot_copy` are the sealed side's, off the pending thread, and not in any
per-shred figure. Measured offline only, by `tests/seal_cost.rs` replaying 12,368 mainnet blocks (2.67 million
transactions) through `run`, the pending side on its thread against `main`: `on_seal` 0 µs at p50, 2 µs at p99
and 27 µs at most (87, 383 and 3,526 µs on `main`); a shred to applied 111 µs at p50 and 319 µs at p99 against
207 and 639 µs with both sides on one thread (harness burst timings: only the difference between the two
means something); a rollback 575 µs at p50 and 1.0 to 1.2 ms at p99 (one of 741 took
13.6 ms); `snapshot_copy` 0.4 ms at p50 and up to 1.4 ms. The live figures of plan 23 (`shred_handover`,
`shred_to_applied` against `main`, the stalls) are not measured: the link was degraded.

## 10. Storage and snapshots

The first version stored no event log (owner decision), and that decision is reversed: from plan 15 the live indexer
also writes an append-only, compressed log of sealed blocks (`risex-indexer run --log <dir>`; format, size and
proof in `docs/audit/2026-11-event-log.md`, design in `2026-11-13-history-design.md`). The log is written beside the
snapshots and nothing in the follow loop waits for it. Disk therefore grows with chain activity: about 1.1 to 2.3
GB a day at level 9 (1.6 on average) (the compression measurements in section 4 were of zlib and xz and are superseded by those).
Snapshots remain the restart point, and from plan 16 the log is a second one: with `--log`, `risex-indexer run`
may start without `--snapshot` (or with one older than the log's reach) from the newest state `risex-history` can
give, the nearest anchor or history snapshot with the log replayed to its end, and `--history-every` (3,600
blocks by default) writes a history snapshot of the sealed state into the log directory off the loop
(`docs/audit/2026-11-state-engine.md`). What that changes below:

- Restart and new machines: the indexer's own snapshot or the log, whichever reaches the later block, then catch
  up from `eth_getBlockReceipts`, one call per block since. The log's reach is what the writer kept; a block the
  indexer was down for is fetched from the chain either way.
- Reducer bug fix or version change: a history snapshot written by another reducer build is not read; the engine
  replays from an older snapshot or the anchor, so a release that keeps `STATE_REVISION` needs no import. A
  release that changes it still re-bootstraps from chain state (section 11a), and the new import is registered
  as an anchor.
- Test fixtures: `risex-source`'s file replay reads receipt recordings captured on demand, not a permanent log.

Snapshots

- Taken at sealed blocks every K blocks; K is left to the builder. As built (plan 9): `run --snapshot-every`,
  600 blocks by default, written off the reducer's thread to one path (temporary file, then rename), one write
  at a time; and once more at the end. SIGTERM and Ctrl-C stop the run and wait for the blocks pending holds to
  seal; if they do not within 60 s, or a second signal comes, the sealed state is written where it stands and
  the exit code is 3. A run that stopped itself (section 8) writes nothing: the last periodic snapshot stays.
- **Format (call):** a plain serialized format (bincode), not a zero-copy layout, so a snapshot loads on a
  different CPU architecture. Built in plan 7 (`crates/risex-store`): bincode 2 in serde mode, **not compressed
  yet**. The mainnet state (24,948 users, 54 markets with their books) is 4.26 MB; zstd would make it 2.5 MB and
  is added when a snapshot is large enough to matter.
- Header as built (schema 2, whose checksum also covers the header): schema version, reducer version, chain id, block number, hash and timestamp, keccak of the
  body. A snapshot is always as of the end of a block, so there is no transaction or log index. A state hash
  that is equal across machines is not built: the body's bytes depend on hash-map order.
- A binary with a different reducer version refuses the snapshot and re-bootstraps. The reducer version is the
  `risex-state` crate version, the contracts tag and `STATE_REVISION`, a number bumped by hand when the state's
  encoding or meaning changes; a test pins the encoding of a fixed state to it.
- Moving machines: copy the snapshot, start the binary; it catches up from the chain.

## 11. Event-completeness audit and gap policy

The audit is the first deliverable. For every storage field the reducer needs, it records one of:

- **Emitted:** an event carries the new value.
- **Derivable:** events carry the inputs and the reducer redoes the contract's math.
- **Gap:** neither.

Method: run the reducer beside the shred stream and flag any changed storage slot the reducer did not predict,
using forge's storage layout to map slots to fields.

Candidates to check first (not confirmed gaps): collateral balance changes from realized PnL and fees; the transfer
price in `Takeover` (the event has no sizes or prices); orders skipped by matching after TTL expiry but before any
`CancelOrder`.

For each confirmed gap, the report contains:

1. The missing field, the function that changes it, and an example tx.
2. The interim workaround: on the live path the reducer reads the value from the shred's storage diff for that tx.
   This is not an `eth_call`.
3. The suggested contract fix (an event to add or extend), for the owner to schedule.

When a fix ships, the reducer switches from the workaround to the event at the upgrade's activation block.

Receipts carry no storage diffs, but the archive node's `debug_traceTransaction` with the prestate tracer in diff
mode returns them per transaction (verified in plan 2). After downtime, or when shreds were missed, catch-up from
receipts is exact for every field events cover, and any field patched from storage is read from that trace. It is
not an `eth_call`.

Audit result (plan 2, `docs/audit/2026-11-event-completeness.md`, contracts v0.1.30): no strict gap was found in
241 sampled transactions. Three contract events are recommended to replace exact re-derivations with readable
values: collateral balance changes during settlement, isolated-margin credits during settlement and takeover, and
resting gaps at placement. The audit also lists what it did not exercise.

## 11a. Bootstrap from a pinned block

- `risex-audit bootstrap` (plan 7; a command of the audit tool, not a binary of its own, because the storage
  layout, the roots and the book importer live there) reads the full perps state at one sealed block and writes
  it as a snapshot in the normal format. The reducer then starts from that snapshot like any other restart.
  Reads are pinned by block number, not hash, on the standing assumption that sealed blocks are final; the
  snapshot records the block's hash.
- Measured on mainnet: 30,581 requests of 100 `eth_getStorageAt` each, 25 minutes with 32 requests in flight
  (the archive node answers one in about two seconds whatever the load).
- Positions are enumerated by reading the second position word of every (market, user), 1.35 million words:
  leverage and margin mode outlive a flat position and live there. A position whose second word is zero is
  found through the account's active-market bitmaps. The first word and the resting gaps are read only for
  accounts found either way. Relayer fee tiers, keyed by address, are read for the relayers the subgraph's
  event history names.
- The reducer implements only the contract version live at that block. The builder must confirm which
  risex-contracts commit matches the deployed implementations at the pinned block, from chain state and not from
  checked-in artifacts.
- The import must cover queue internals the reducer mirrors: per-level FIFO order with tombstones, fill segments,
  claimed steps, and the settlement scheduler. Where the contract's views do not expose a field, the import reads
  raw storage slots using the forge storage layout. `docs/audit/bootstrap-fields.md` lists every field, its storage
  path and how its keys are enumerated; raw reads cover all of them.
- The import is validated by running shadow mode (section 12) from the pinned block forward before any consumer
  uses the state.

## 12. Verification

- **Differential fuzz:** generated action sequences run against the real bytecode (in-process revm or anvil). After
  every tx the reducer's projected position and margin are compared with the contract's projection views. Focus:
  cancels with unclaimed fills, reduce-only shrinks, expiry, makers spanning several fills, liquidation, ADL,
  takeover.
- **Chunk checkpoints:** every `OnSettleMakerChunk` must match the reducer's prediction.
- **Shadow mode on mainnet:** reducer output is compared with shred storage diffs continuously, and with pinned
  archive reads periodically.
- **Cross-machine state hash:** two replicas at the same sealed block must produce the same hash.
- **Invariants in debug builds:** for example, open interest equals the sum of positions per market.
- **On divergence:** mark state unverified, alert, keep ingesting, stop serving as verified. As built (plan 9)
  the live run does the stricter thing: it stops (section 8). What stops the process: a sealed-side reducer
  error (a book error, a failed mark checkpoint, an unknown account or market, arithmetic the contract would
  have reverted on), an undecodable log of a tracked contract, an unconfirmed grid of a new market, a snapshot
  of another chain or of a block hash the endpoint does not have. What does not: an error on the pending copy,
  a rollback, a stream gap, a lost stream (logged, and the run is reported not ok), a failed periodic snapshot
  write (logged and counted), a failing or silent endpoint (retried for ever, logged as a stall).
- **The contract mirror and its drift check (plan 14):** the formulas the reducer and the views reproduce are read against the
  Solidity they came from. `risex_state::sol` has one module per Solidity library and one function per Solidity function, with
  the Solidity name and argument order; functions that stay where they are cite what they cover. Every such item carries a
  machine-readable line `@sol <file>:<line> <name>` (the line of the declaration at the pinned tag `v0.1.30`; a deliberate
  difference is a `Diverges:` line). `risex-audit mirror --contracts <checkout>` extracts each cited item, fingerprints it
  without comments and whitespace and compares it with `audit/mirror.lock`: at the pin it proves every citation points at what
  it names; with `--rev` it lists what moved, changed or disappeared, with the Rust item to read again. Run it by hand before
  and after every contract upgrade and after any change to a `@sol` line (there is no CI). It checks that the Solidity is what
  the citation says, not that the Rust still computes it: the replay and the verifiers do that. See
  `docs/audit/2026-11-contract-mirror.md`.
- **Why not a local EVM for reads:** mirroring contract storage from shred diffs and running the contract's view
  bytecode in revm would be exact by construction, but each read is an interpreted call, orders of magnitude slower
  than a struct read. Storage diffs are used here for verification and gap patching only.

Metrics: lag in blocks and milliseconds, events per second, apply-time histogram, journal depth, divergence count,
snapshot age, segment bytes written.

## 13. Build order

1. `risex-abi` and `risex-source` (receipts and file): ingest and decode.
2. Event-completeness audit, with the gap report.
3. Settled-state reducer and the differential harness. The oracle module is extracted from the risk bot's replica.
4. Queue mirror and projection, gated by chunk checkpoints and differential tests.
5. Shred source (extracted from the risk bot's stream client), orderer, undo journal, seal check.
6. Snapshots, `risex-bootstrap`, and cross-machine restore.
7. `risex-views` for the Rust risk bot, replacing its Multicall3 reads.

## 14. Left to the builder

- Snapshot interval, how many snapshots to keep, ring sizes.
- State-hash function and whether it is incremental.
- The tick-to-level map structure, chosen by benchmark.
- revm versus anvil for the differential harness (revm for volume, anvil for end-to-end is the suggested split).

## 15. Open items and risks

- After plan 4 (`docs/audit/2026-11-queue-verification.md`: six books mirrored over 240 mainnet blocks, 243
  chunk checkpoints, 121 settlement calls, no book error, no field differing from storage at the end, 5,847
  settled values compared with no mismatch) the queue mirror and the projection exist and this is closed:
  - A taker placement that takes the position through zero is settled exactly in a market with a book (5 on
    mainnet, both directions). Without a book it is still reported and not applied.
  - Expiry needs no clock: an expired order reaches the mirror as `CancelOrder`, and matching never reads a
    timestamp.
- After plan 5 (`docs/audit/2026-11-mark-margin-verification.md`: the same window with the oracle of all 54
  markets and the gaps of six mirrored; 25,920 `OracleData` checkpoints, 54 marks equal to `getPerpsPrices`,
  5,519 gap writes equal to storage, 882 margin numbers of 126 accounts equal to the views) this is closed:
  - The mark price is rebuilt from events and the block timestamp, starting from one storage read.
  - The Isolated maker credit to `isolatedUsdcBalance` is exact, in settlement and in projection, for an
    account whose resting gaps are known: seeded from storage, then recomputed at each resting placement in a
    market with a book.
  - Margin is computed by pure functions (`risex_state::margin`). Folding an account from live state is the
    views plan.
- After plan 7 (`docs/audit/2026-11-bootstrap-shadow.md`: the whole state imported at one block, 54 books
  included, and carried by the reducer over 240 recorded blocks and then over 2,820 live blocks through 32
  rollbacks; no reducer error, no inexact report, and no field differing from a fresh import at the end of
  either window) this is closed:
  - The reducer runs from a full start state end to end, not only per transaction, and live inside the
    follower. `risex-indexer run` is that.
  - Fee tiers are compared with storage.
  - No market holds a legacy queue entry: all 54 books import.
  - A market's step size and step price are read by the bootstrap; a book on another grid than its market's
    config is not imported.
- After plan 8 (`docs/audit/2026-11-views-verification.md`: the views of every registered account and of
  all 54 markets computed from a fresh import, from a state carried over the 240 recorded blocks and from a
  state followed live for 2,217 blocks; about 200,000 account numbers and 648 market numbers in each, none
  differing from the contract's views at the same block; a control 27 blocks off differs in 10,930) this is
  closed:
  - Margin, balances and Cross health are folded from mirrored inputs for every account, not from
    chain-read positions for a sample.
  - `getActiveMarkets` is pruned to the markets active after projected fills; it equals the view's legs
    with a size or open resting size for every account.
  - Best prices and depth to a price come from the mirrored book and equal `getBestPrice` and
    `getTotalSizeUntilPrice`.
  - A full sweep per block is affordable (about 45 ms); incremental views are not needed for it.
  Not exercised there, resting on unit tests: pending maker chunks at the compared block, a stale mark, a
  market without a book (then a leg of every account, whose Cross numbers are `None`), an unhealthy Isolated
  position. How a consumer reaches the live state is its own piece of work.
- After plan 9 (`docs/audit/2026-11-hardening.md`: two one-hour live runs, 8,339 blocks, with a SIGTERM
  restart between them and the sealed endpoint held for 60 seconds; no reducer error, no field differing
  from a fresh import and none of about 200,000 view numbers differing at the end) this is closed:
  - `run` stops on the first sealed-side reducer error or undecodable tracked log and does not save that
    state (`--on-error continue` keeps the old behaviour for verification).
  - Snapshots are written every `--snapshot-every` blocks and at SIGTERM, and a run restarts from one.
  - A sealed fetch is bounded (10 s), retried with backoff, and a stall is logged every 30 s.
  - A market opened after the bootstrap is built from `OpenMarket`, and `run` confirms its grid with one
    `getBookConfig` call at the sealing block. No market was opened on mainnet since v0.1.30, so this rests
    on unit tests.
  - Fee tiers are checked per transaction for `UpdateFeeTier`. The other four events of the family have not
    fired since v0.1.30.
  - The bootstrap's position scan was checked for every (market, user) pair at one block.
  - Book indexes are not needed at mainnet's size (worst level: 18 leading tombstones; largest book: 505
    levels).
  - A stream gap, a reconnect and a sealed-side stall were met on mainnet (8 reconnects, the 60-second
    stall, and a 319-second one in the aborted first attempt).
- Still inexact or unproven, each detected and reported, never guessed:
  - A resting placement's gap write, and every later credit of that account, when the mark, the stored gaps
    or the book is missing, or when the account's own order was cancelled earlier in the same transaction
    and left a side with a gap empty.
  - Oracle paths the window did not contain rest on unit tests: a fallback price served, a halted or
    fallback-only feed, a stale feed, a Stork update and an oracle read in one transaction, a post-only
    batch, `RestingGapsBackfilled`, the liquidation predicates on an unhealthy account.
  - An `OracleData` that disagrees with the mirrored mark means the mirror diverged; like a book error, the
    consumer stops and re-seeds. Owner: the live pipeline plan.
  - A liquidation whose taker level flips: applied, and reported, because the raw-surcharge refund is unconfirmed.
  - Paths the replayed window did not contain rest on unit tests: reduce-only adjustments, a settlement call
    stopped by its budget, liquidations in a mirrored market, compaction. The projection with pending chunks
    was compared with the views for one user only. Owner: the differential fuzz of section 12, not yet built.
  - Legacy queue entries fail the book import by decision, and the market is then imported without a book;
    none exists in any of the 54 books, so that path rests on unit tests.
  - No live window produced a reducer error: stopping on one rests on unit tests. Plan 9's first run
    produced six inexact reports; those pairs equalled storage two hours later, compared without exclusion.
    What the comparison excludes for an inexact report still rests on unit tests.
  - A book error cannot come from the chain: the contract reverts every case it names. It means the mirror
    diverged (missed or reordered input, a bad seed, or a contract path the model lacks). Decided 2026-11-12:
    the reducer keeps dropping that market's book without applying the failing event, and the consumer must
    stop, log the market and event, and re-seed that market from chain. Owner: the live pipeline plan.
- `OpenMarket` does not carry the book's stored step size and step price, and `setBookConfig` emits nothing.
  The reducer takes the grid from the event's `perpsConfig` and `run` confirms it by a chain read, stopping
  if it differs. Asked of the contracts team: emit the stored grid.
- Relayer fee tiers are keyed by address: the bootstrap reads them for the relayers the subgraph's event
  history names (13, none holding a tier now). A relayer missing there has no tier in the snapshot.
- After a stop the operator re-seeds with a fresh bootstrap (17 to 25 minutes). Re-seeding one market,
  repairing half-applied state and a cross-machine state hash are not built.
- The live run rolled back 32 times in 1,648 blocks (1.9 %), all but one because sealed receipts arrived
  before a block's last shreds; plan 6 saw 1 in 601. Each costs a clone of the whole state. Why the stream
  ran late that often was not investigated.
- Margin depends on state plus block timestamp, because a Stork feed can go stale with no event. The reducer
  takes it per block (`State::begin_block`). A transaction inside an unsealed shred is applied
  with the shred's `blockTimestamp`, which equalled the sealed timestamp in all 1,194 blocks of plan 6's runs.
- Events with no mainnet transaction since the v0.1.30 upgrade are unaudited: ADL, collateral transfer, market
  config and market fee-tier changes, market lock, failed batch items, and others listed in the audit.
- Mainnet runs contracts v0.1.30 (active from block 26,616,862). Layouts and roots are built from that tag; the
  event ABI was built from a local forge output and should be rebuilt from the deployed tag.
- A peak window was met in plan 9: 1.4 to 2.5 MB of receipts per block (97 to 162 KB gzip, which the
  sealed fetch now asks for) and 3.4 MB/s of shreds, uncompressed. A consumer whose link cannot carry the
  stream is dropped by the endpoint and follows on receipts; the report counts those blocks and is not ok when
  they are more than half of the run after catch-up. Storage volume and compression at peak are still to be measured.
- The 128-slot order bitmap is per user per market book (the order registry lives inside each market book).
- Whether a missed shred can be refetched. The risk bot's stream client only reports the gap today.
- Shreds were never replaced at seal time in plan 6's runs (1,194 blocks). The only rollbacks, 1 in 601
  blocks, were sealed receipts arriving before a block's last shreds. Plan 9's soak rolled back 505 times in
  8,339 blocks, 504 for that reason and about one block in ten while the stream kept up; link or stream was
  not separated.
- Sealed-block reorgs are not handled: `run` checks the snapshot's block hash against the chain at start
  only, sealed blocks are then treated as final, and `Block` carries no parent hash to detect one.
- The hash a shred gives the system deposit transaction (position 0, no logs) is usually the previous block's.
  Nothing may key on the hash of a log-less shred transaction. Cause not found; a node-side question.
- The live paths the runs did not contain rest on unit and property tests: a sealed-side stall past the
  64-block buffer cap while the stream is live, the stream and the sealed endpoint failing together, a
  failed periodic snapshot write.
- Largest risk: porting the deferred-settlement queue and projection math exactly. Mitigated so far by chunk
  checkpoints and the mainnet replay of plan 4; differential fuzzing and shred storage diffs are still to come.
- Second risk: gaps that make historical replay impossible without traces (section 11).
