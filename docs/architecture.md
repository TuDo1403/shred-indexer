# Architecture

As built on `main` at `defc17b` (2026-11-17). Each claim of correctness or speed names the document under
`docs/audit/` that holds its proof; nothing here is a new measurement.

## 1. What it is

An event-sourced indexer for the RISEx perps contracts v0.1.30 on RISE mainnet (chain id 4153). It rebuilds
the contracts' stored state from their events alone, bit for bit, and keeps two copies of it:

- the **sealed state**: after the last sealed block, from that block's receipts;
- the **pending state**: the sealed state plus the transactions of blocks that have not sealed yet, taken
  from RISE's shred stream (per-transaction mini-blocks sent before the block seals).

On top of the pending state runs the **liquidatable monitor**, which tells a consumer which accounts are
below their maintenance margin, a few tens of microseconds after the shred that caused it arrives. Beside
the live path, every sealed block is written to an **event log** on disk, from which the state at any past
block can be rebuilt and over which **indexes** answer lookups by account, transaction hash and event kind.

Three properties decide every design choice below:

1. **Exact.** The state equals contract storage; the monitor equals a full pass over every account. Both are
   checked against the chain, not assumed (§8).
2. **Events only.** The one input no event carries is the block timestamp. Anything else the state cannot
   derive is `None` with a reason, never a guess.
3. **The shred path waits for nothing.** No disk write, no chain read and no consumer may delay applying a
   shred or producing its verdicts.

## 2. Layout

```
crates/
  rise/   (the engine)
    rise-source     where blocks come from: recorded files, the archive RPC, the shred stream
    risex-feed      the consumer feed: the monitor's updates as frames in a shared-memory ring, a reader and a mirror
    rise-order      orders shreds and sealed blocks into transactions, seals and rollbacks (pure)
    rise-store      the snapshot file of one state
    rise-log        the event log: every sealed block's logs, append-only
    rise-history   the state at any past block, from anchors and the log
    rise-plugin     the seam: the `Dapp`, `Plugin`, `Worker` and `Codec` traits and the effects a worker raises
    rise-engine     the run loop over any dapp: the follow loop, the pending and sealed sides, the start state, snapshots,
                    status, the service loop, the plugin host (the dapp's side is `Glue`)
  risex/   (the RISEx dapp)
    risex-abi       typed decoding of RISEx and Stork events (bindings generated from the contracts' ABI)
    risex-config    tracked contracts, token decimals, which contracts version applies from which block
    risex-dapp      the apply-and-report step over a state and the exact settling of marks, shared by both binaries
    risex-state     the reducer: events in, contract state out (pure: no I/O, no clock, no floats)
    risex-views     reads over the state: account and market views, risk records, publisher, shards (pure)
  (crates/plugins/risex-risk: the liquidatable monitor as a plugin, `Risk` over the publisher, `RiskWorker` over the shard)
    risex-index     lookups over the log (RocksDB), rebuildable
    risex-api       the read layer of the account history service over the log, the index and the state engine (no HTTP)
    risex-import    the whole state read out of the contracts' raw storage at one block
  dev/   (dev kits)
    risex-testkit   the replay fixture and the builders over it, for tests and benchmarks only
bin/
  risex-indexer   the service binary: the commands, and RISEx's side of the engine (`glue.rs`)
  risex-audit     everything that checks the above against the chain
  risex-watch     feed-watch: the first consumer of the feed, reports health changes and accounts below zero
```

Each crate and binary has a `DESIGN.md` beside its `Cargo.toml`: modules, key types, mechanism, invariants,
decisions, failure modes, tests and known limits.

Dependencies point one way: `abi → state → views → monitor`, `source → order → reducer` (the reducer also reads `state` and `layout`), and the binaries join them
(`risex-audit` links the reducer and not the service). The pure
crates (`order`, `state`, `views`) hold all the logic and none of the I/O, which is what lets every proof in
§8 replay recorded chain data offline. `rise-source` has two features (`rpc`, `shred`) so that the readers
of the log link no HTTP or WebSocket client.

## 3. The live path (`shred-indexer run`)

```mermaid
flowchart LR
  WS[shred stream<br/>WebSocket] --> D
  RPC[sealed receipts<br/>RPC, read ahead] --> D
  subgraph PT[pending thread]
    D[drive + Orderer] -->|tx| PR[pending state<br/>reducer]
    PR -->|touched| PUB[publisher]
  end
  PUB -->|records, market rows| SH[shards]
  SH -->|verdict changes| Q[(bounded queue)] --> C[consumer<br/>JSON lines]
  D -->|sealed block<br/>bounded channel 1,024| SS
  subgraph ST[sealed side]
    SS[sealed state<br/>reducer] --> LOG[(event log)]
    SS --> SNAP[(snapshots)]
    SS --> CHK[stop causes<br/>grid check]
  end
  SS -. copy of the state<br/>on a rollback .-> PR
```

### 3.1 Sources

- **Shreds** (`rise-source/src/shred`): a long-lived WebSocket client that reconnects with backoff and
  reports where the sequence stopped being contiguous. The wire and stream code is kept diffable against
  the risk bot's copy.
- **Sealed blocks** (`RpcSource`, read ahead by `ahead.rs`): the receipts of each block, fetched on the
  main runtime while the current one is applied. Every source yields the same `Block` shape; consumers
  never see where a block came from.

### 3.2 Ordering (`rise-order`)

Shreds arrive early but are not the truth; receipts are the truth but arrive late. `Orderer` is a state
machine with two cursors, `next_sealed` and `pending_tip`, that emits three things:

- `Tx`: a shred's transaction, in chain order;
- `Seal`: a block's receipts arrived and equal what the shreds gave (or the block had no shreds and its
  transactions are emitted from the receipts);
- `Rollback`: the receipts differ from the shreds, so pending must be replaced by sealed.

It is pure (no I/O, no clock), so the same recorded shreds and receipts always give the same stream
(`docs/audit/2026-11-live-ordering.md`, `2026-11-first-shred-and-queue.md`).

### 3.3 Two sides, one channel (`pending.rs`, `sealed.rs`)

- The **pending side** runs on its own OS thread with a current-thread runtime. For a transaction it
  applies the reducer to the pending state and notes what was touched for the monitor. For a seal it only
  moves the pending state's block time and sends the block on.
- The **sealed side** owns the sealed state. For each block it writes the event log, applies the block,
  looks for the causes that make a state untrustworthy, confirms a new market's grid against the order
  book, and writes snapshots.
- They are joined by **one bounded channel** (1,024 messages). A full channel stops the pending side until
  the sealed side takes a block, so the sealed side can lag but never be skipped.
- A **rollback** sends the rejected pending state down the same channel and gets back a copy of the sealed
  state as of exactly the blocks sent before it; the old state is freed on the sealed side, after the
  answer.
- `sealed::Progress` (a block number and a stop position, shared) tells the pending side how far the sealed side's
  checks have come, so the monitor never calls a state settled before the sealed side has passed it.

Moving the sealed work off the shred path took the seal step from 159 to 35 µs at the median
(`docs/audit/2026-11-hot-loop-split.md`).

### 3.4 When a run stops

A state that can no longer be trusted is not followed and not saved. By default the sealed side ends the
run on the first reducer error, on a log of a tracked contract that does not decode (how a contract upgrade
shows), and on a market opened on a grid the order book does not store. `--on-error continue` goes on past
them. A run starts from its own snapshot or from the newest state the event log can reach, whichever is at
the newer block (`start.rs`).

## 4. The reducer (`risex-state`)

`State::apply_tx` takes one transaction's decoded logs and changes the state as the contracts' storage
changed: balances, positions, funding, the oracle, and a mirror of each market's order book with its
settlement queue. It costs 0.5 to 0.8 µs a transaction.

- **Formulas are ports, not reimplementations.** `sol/` holds the contracts' library functions line for
  line, and every module cites the research document and the Solidity lines it follows
  (`docs/research/`). Arithmetic is checked; an overflow is an error, not a wrap.
- **The order book is mirrored**, including what no event states: a settlement walk whose silent steps are
  applied lazily from the counters the events do carry (`book/settle.rs`).
- **Derived values are not state.** Each maker's pending fills and each user's resting totals are built on
  first use, kept right or dropped by the changes that affect them, and never encoded or compared
  (`book/derived.rs`).
- **Reporting what was touched.** While a caller asks for it, the state lists the users and markets whose
  inputs to the margin fold a transaction changed (`touched.rs`). The lists are filled where fields are
  written, not per event kind, so a new event that writes an old field is reported without anyone
  remembering to. Reporting too much costs a wasted check; reporting too little is a missed liquidation.

- **What events do not determine is marked, then set from storage.** A taker through zero in a market without a
  book (`TakerFlip`), an Isolated maker's credit with unknown gaps (`IsolatedMakerCredit`) and a gap write
  that cannot be computed (`RestingGap`) are marked `Inexact`, never guessed. With `--layout` and `--roots`,
  `crates/risex/risex-dapp/src/exact.rs` sets the marked fields from the contracts' storage: the pending side from
  the words of the shred (the stream keeps the text of `stateChanges` and decodes it only when a mark exists;
  a word the shred does not list was not written), the sealed side from the node at the block (`storage.rs`).
  Proof and limits: `docs/audit/2026-11-exact-from-storage.md`. Without the flags the marks stay.

A snapshot (`rise-store`) is one state as of the end of one block, with a checksummed header carrying the
reducer's revision; a snapshot of another revision is refused, not migrated.

## 5. Reads and the liquidatable monitor (`risex-views`)

The views compute from local state what a consumer would read from the contracts: an account's margin,
balances and health, a market's prices, funding and depth. `sweep` is every account's view in one pass and
is the reference the monitor is held to.

The monitor avoids that pass. It splits the work into what depends on an account and what depends on a
market:

```mermaid
flowchart LR
  T[touched users<br/>and markets] --> P[Publisher<br/>reads the state]
  P -->|RiskRecord per account| S1[Shard 0]
  P -->|MarketRow per market| S1
  P --> S2[Shard N]
  S1 --> V[verdict changes]
  S2 --> V
```

- A **risk record** is one account's inputs to the margin fold with the market-wide values left out. A
  **market row** is what one market contributes to every holder (mark, funding, maintenance factor).
  `verdicts` joins the two with the same `risex_state::margin` functions the views call, so there is one
  arithmetic.
- The **publisher** runs on the pending thread, reads the state, and pays only for what a transaction
  touched. Transactions are noted and published in batches (at most 32, and always at the end of a burst
  of shreds, before a seal, before a rollback and before the block's time moves), so an account touched
  ten times in a batch is folded once.
- A **shard** owns the accounts whose user id maps to it. It never reads the state: it is a function of
  the ordered updates it is given, so it can be a call on the pending thread, a thread of its own, or
  later another machine fed the same updates. That is how the monitor scales by width.
- **Two filters decide whom to recheck.** A touched account, or every holder of a market whose shared
  values changed, is rechecked exactly (the *exact recheck*). A pure mark move wakes only the accounts whose remaining
  slack that move has used up (the *wake filter*, `wake.rs`); it is a filter in front of the exact check, never a
  verdict.
- **The consumer is never waited for.** Verdict changes go into a bounded queue; when it is full the
  message is dropped and the next one is the shard's full set.
- **Doubt is explicit.** A reducer error on the pending state, or a stop the sealed side made, is told to
  the consumer as *suspect from this transaction*; a seal the sealed side has passed, or a rollback, ends
  it. After a rollback everything published since the last seal is published again from the restored
  state.

`shred-indexer run --monitor [--shards N] [--monitor-batch N] [--monitor-out FILE]`; off by default.

**The feed (`risex-feed`).** With `--feed FILE` the publisher's emission stream is also written, once and before
routing, into a ring in a file that other processes on the host map (`feed-watch` is the first; the design is
[`2026-11-18-consumer-feed-design.md`](superpowers/specs/2026-11-18-consumer-feed-design.md) §11). The writer is one
copy per update on the pending thread: it never waits for a reader, never allocates, and cannot fail the run once
the file exists. A reader (`Mirror`) feeds the frames to the same `Shard` the monitor runs, so it holds every
account's record in its own memory and computes the same verdicts. A reader that starts late or is lapped joins from
a full set the sealed side writes beside the ring every ten sealed blocks (`F.full`: every market row and every active
account's record of its own sealed state) and the index of block starts the pending thread keeps in the ring's header
(four word stores a block), then follows the ring from the first block above the full set's; one on another run stops
with an error and attaches to the new run. `crates/rise/risex-feed/DESIGN.md` has the format, the rule that
tells a reader it was lapped, and what an operator must not do.

## 6. History (`rise-log`, `rise-history`, `risex-index`)

```mermaid
flowchart LR
  SS[sealed side] --> L[(event log<br/>open.rxl + sealed segments)]
  BF[backfill<br/>archive RPC] --> L
  A[(anchors<br/>states imported from the chain)] --> H
  L --> H[rise-history<br/>state at any block or tx]
  L --> I[(risex-index<br/>RocksDB)]
```

- **The event log** holds every sealed block's logs of the tracked contracts as the chain gave them;
  nothing in it is decoded. The open segment gets one checksummed, synced record per block; every 1,000
  blocks become a sealed zstd segment, written under a temporary name and renamed, never modified. It is
  the ground truth everything else here can be rebuilt from, at about 10 to 18 KB a block
  (`docs/audit/2026-11-event-log.md`).
- **History** gives the state at any sealed block, or after any transaction in one. Events are changes and
  need a starting value, so an *anchor* is a state imported from the chain and kept for good; derived
  snapshots between anchors are rebuilt when the reducer changes; `coverage.json` records where state
  stopped. Which contracts version applies from which block is configuration (`config/versions.toml`)
  (`docs/audit/2026-11-state-engine.md`).
- **Backfill** fills the log backwards from an archive node as whole sealed segments and never touches the
  open one, so it can run beside the live writer and be killed at any moment
  (`docs/audit/2026-11-backfill.md`).
- **Indexes** answer where in the log to find an account's transactions, a transaction by hash and the
  blocks of an event kind. They are derived and can be deleted and rebuilt. A range query by event kind is
  answered only inside the ranges the table's coverage lists, and a range not wholly covered is an error,
  never a short answer; the checked lookups by account (`account_txs_in`) and by hash
  (`tx_candidates_covered`) do the same, and the raw ones the audit tools use do not
  (`docs/audit/2026-11-index-store.md`). The index learns addresses from the registry of the newest anchor
  as well as from registration events.
- **The read layer** (`risex-api`) answers for an account every transaction it took part in, what a
  transaction did, and the account's state at a sealed point, from the three read-only handles above, exactly
  or refused: the open segment's tail is read from the log with the builder's naming rule, a range no source
  covers is `not_covered`, and a part of the log the index has not caught up on is listed as a gap.

## 7. Threads and what may block what

| Thread | Does | May be delayed by |
|---|---|---|
| pending | orders, applies shreds, publishes to the monitor | a full sealed channel; a rollback's copy |
| main runtime | reads the shred socket, fetches receipts, runs the sealed side | the node, the disk |
| log writer | appends and syncs the event log | the disk |
| shard (one each, when more than one) | rechecks accounts, emits verdict changes | nothing upstream waits for it |
| consumer | takes verdict changes, writes JSON lines | nothing upstream waits for it |

Every queue is bounded and every overflow has a defined meaning: the sealed channel applies back-pressure,
a full shard queue marks the shard stale until it is reset and sent its accounts again, a full consumer
queue is answered with a full set.

## 8. How it is known to be right

`risex-audit` holds the checks, and each has a results document:

| Claim | Check | Document |
|---|---|---|
| Every event of the tracked contracts is decoded | scan of mainnet, undecodable logs counted | `event-completeness` |
| The state equals contract storage | storage read at a block, field by field | `reducer-verification`, `contract-mirror` |
| The order book and its queue equal the chain | book and queue imported and compared | `queue-verification` |
| Marks and margins equal the contract's views | view calls at a block | `mark-margin-verification`, `views-verification` |
| Pending equals sealed at every seal and at the end | live runs, digests compared | `live-ordering` |
| A bootstrapped state follows the chain | shadow run against an imported state | `bootstrap-shadow` |
| The monitor equals the full pass | 4.7M mainnet transactions; 12,368 blocks with 247 injected rollbacks, 1 to 4 shards | `liquidatable-monitor`, `monitor-loop-cost`, `hot-loop-split` |
| The log, history and indexes equal chain imports | imports and scans compared | `event-log`, `state-engine`, `index-store` |

CI (`.github/workflows/ci.yml`) runs format, clippy with warnings as errors, the tests, the doc tests, the
benchmarks' compilation, `cargo deny`, `cargo machete`, spelling, commit-message and file-length checks, and the
documentation with warnings as errors.

Three more checks run on pull requests and keep a change from slipping: source lines may not rise against the merge
base without a stated reason (`scripts/check-loc.sh`), a change declared as a move must be only a move
(`scripts/check-move.sh`), and twelve benchmark cases (`crates/dev/risex-gate`) are counted in instructions and allocations
on the merge base and on the head, failing on a rise beyond the measured spread (`scripts/check-gate.sh`). Live
latency cannot be gated in CI and has a protocol of its own (`docs/benchmarking.md`). What each checks and where its
thresholds come from is in `docs/audit/2026-11-gates.md`.
Recorded mainnet data under `fixtures/` and `recordings/` lets the pure crates be replayed and benchmarked
offline.

## 9. Why it scales

The chain is a single ordered sequence, so one thing must be serial: putting transactions in order and
applying them to one state. The design makes that the *only* serial work and keeps it small; everything
else fans out or moves off the path.

| Growth in | What pays for it | Why it does not hit the shred path |
|---|---|---|
| Transactions per second | the reducer, 0.5 to 0.8 µs each on one core | Mainnet ran about 430 a second in the last live run (516,000 in 20 minutes, `2026-11-hot-loop-split.md` §8); one core applies over a million. |
| Accounts | the shards | A transaction costs what it touched, not how many accounts exist. Shards are functions of ordered updates, so more accounts means more shards, on more cores or more machines. |
| Markets | one row per market | A price move wakes only the accounts whose slack it used up (the wake filter), not every holder. |
| Open orders per account | running totals in the book | A market maker's fold reads totals, not its hundreds of orders. |
| History | the event log and the stores built from it | Written on the sealed side behind a bounded channel; the pending thread never touches a disk. |
| Readers | snapshots, the log, a read-only index | Each reader works from files; none holds a lock the live path takes. |
| Consumers | bounded queues | A slow consumer loses messages and gets a full set; it cannot slow detection. |

What follows from this, by Amdahl's argument: the serial part is ordering plus the reducer plus noting what
was touched, and adding cores, shards or replicas speeds up everything else. A full pass over every
account, which is what a sweep-based liquidator does on each price change, grows with accounts on the hot
path (measured 1.2 ms, 5.0 ms and 22 ms at 1, 4 and 16 times today's accounts,
`docs/audit/2026-11-state-update-benchmark.md`); here that growth lands on shards.

This is an argument from the structure and the figures above, not a proof of an optimum. What bounds it:

- One reducer per chain. Past about a million transactions a second the state itself would have to be
  partitioned (per market), which the contracts' cross-margin accounts make hard.
- The publisher's flush is still on the pending thread; its cost is plan 25.
- Shards on other machines are designed for, not built.

## 10. Compared with the other two programs

Two other RISEx services keep a copy of chain state to find liquidatable accounts: `risex-liquidator` (Rust) and the
`liquidation` service of `risex-app-backend` (Go). Read and measured at `345f7307` and `a0889cc6` (2026-11-17).

### State update

| | This indexer | `risex-liquidator` | `risex-app-backend` liquidation |
|---|---|---|---|
| Balances | from events, every token | read by calls; an event marks the user stale | from events, USDC only |
| Positions | from events, pending maker fills projected | read by calls; maker fills replayed into read legs, other changes mark the leg stale | from events: taker VWAP, maker fills from synthetic matches |
| Funding, market configuration | from events | read at start, then events | from events |
| Oracle and marks | feeds mirrored, the mark computed | the mark of each `OracleData` log | the mark of each `OracleData` log |
| Open orders and book | every resting order with its queue position, claimed and claimable steps | the tick queue and the exposure per leg | order manager and order book manager (levels) |
| Settlement queue, resting gaps, fees | mirrored, mirrored, tiers | not mirrored, read per leg, none | not mirrored as such, replayed, not wired |
| Starting state | a snapshot and log replay | `eth_call`s at a block | an S3 snapshot or replay from a start block |

Measured on the 100 recorded blocks (13,023 transactions), one core, medians, 200 rounds, the three interleaved:

| | This indexer | `risex-liquidator` | Go service |
|---|---|---|---|
| All transactions (a round) | 7.3 ms | 23.1 ms | 152 ms |
| Order placed or cancelled (90 % of them) | 0.38 µs | 1.6 µs | 10.2 µs |
| Fill | 1.0 µs | 2.2 µs | 14.3 µs |
| Oracle price update | 7.5 µs | 2.8 µs | 9.5 µs |
| Deposit, withdrawal or account setting | about 1 µs | about 50 µs | about 2 µs |
| Live heap of the state, 1x / 4x / 16x accounts | 15.7 / 19.2 / 44.3 MiB | 3.4 / 9.6 / 34.4 MiB | 59 MiB at 1x |

![Median time to apply one transaction, by kind](img/state-update.png)

This indexer is 3.2 times quicker than the liquidator and 21 times quicker than the Go managers per round, and slower only on
the price update, where it recomputes the mark. The liquidator's figure leaves out its reads from the chain (23 users and 31 legs
stale after the blocks). After the blocks all three hold identical state on every field compared (marks, funding, balances,
positions, resting orders and their exposure), and this indexer's equals the chain at block 26,946,952. The Go start state is
partly seeded (no oracle-mark replay, Stork prices or RLP loss manager). An earlier version of this section reported differences
and a faster liquidator; both were defects of the benchmark harness
(`docs/audit/2026-11-state-drift-of-the-other-two.md`).

### Detection

| | This indexer | `risex-liquidator` | `risex-app-backend` liquidation |
|---|---|---|---|
| Chain input | shreds, checked against sealed receipts | shreds | `eth_subscribe logs` after an `eth_getLogs` catch-up |
| Pending state and rollback | yes, both | not compared | none; a mismatch with a second subscriber 10 blocks behind restarts the pod |
| What triggers a check | every transaction, for what it touched; a mark move, for whom it can have changed | a price change | an `OracleData` event, or a 15 s timer; an account change alone does not |
| Work per trigger | touched accounts, plus accounts whose slack the move used up | every account | every portfolio is walked, even for one market |
| Grows with accounts | on the shards | on the hot path | on the detection goroutine |
| The result is | exact: equal to a full pass, checked on mainnet | a full pass in memory | a candidate set: each is then re-read with three `eth_call`s before acting |
| Margin arithmetic | the contracts' libraries, ported line for line | its own | its own (`shared/margin`), `big.Int` |

Measured, medians, on one population at 1, 4 and 16 times mainnet's accounts, the three programs interleaved
(`docs/audit/2026-11-state-update-benchmark.md`, 2026-11-17):

| | 1x | 4x | 16x |
|---|---|---|---|
| Recorded price transaction (names every market, moves one mark): this indexer, wake filter | 7.1 µs | 8.2 µs | 8.5 µs |
| the same, exact recheck | 38 µs | 124 µs | 445 µs |
| the same, `risex-liquidator` | 1.20 ms | 4.95 ms | 21.4 ms |
| the same, Go service | 6.2 ms | 27.3 ms | 105 ms |
| Largest market down 5 %: wake filter / exact recheck | 0.37 / 0.56 ms | 1.51 / 2.28 ms | 6.4 / 9.3 ms |
| the same, `risex-liquidator` / Go service | 1.24 / 3.56 ms | 5.19 / 12.1 ms | 22.1 / 46.5 ms |
| Full pass: this indexer (`sweep`) | 6.1 ms | 19.3 ms | 77 ms |
| the same, `risex-liquidator` / Go service | 1.21 / 6.6 ms | 5.02 / 23.6 ms | 21.9 / 93 ms |

![Detection time at 1, 4 and 16 times mainnet's accounts](img/detection.png)

All three flag the same units (75 comparisons, none differs; the scenarios flag 46 to 5,776 units). This
indexer's advantage is on a small move; on a real one it is a factor 2 to 3.5, and its full pass is 3.5 to 5.1
times slower than the liquidator's.

What these numbers are not:

- Offline, on one machine that was not idle, from one snapshot and one recorded transaction; 4x and 16x are
  copies of accounts without orders. Run-to-run spread is 7 % at the median, up to 16 % above 1 ms.
- The Go service's `eth_call`s (three per candidate), Redis checks, 15 s timer and `eth_subscribe logs`
  delivery are not included, nor either program's stream latency.
- Detection is not a liquidation. None of these figures includes building or sending a transaction.

The algorithm, its cost model and how other exchanges detect: [health-detection.md](health-detection.md).

## 11. Where it stands

Figures recorded 2026-11-17 on a development machine over the public endpoints; the link dominates the
tail.

| | p50 | p99 |
|---|---|---|
| Shred arrival to applied, no monitor | 29 µs | 287 µs |
| Shred arrival to verdict, one shard (on the pending thread) | 119 µs | 831 µs |
| Shred arrival to verdict, two shards, one sample per flush (the last shard with updates) | 159 µs | about 860 µs |
| Shred arrival to published, two shards (their check comes after this stamp) | 87 µs | 575 µs |

Known limits:

- The two-shard figure stops at the publisher; a stamp at the shard and two cuts of the flush's cost are
  plan 25 (`docs/superpowers/plans/`). One queue message per shard per flush (plan 26) was tried and reverted
  (`docs/audit/2026-11-shard-handover.md`). The two shard verdict figure of plan 25 (55 µs) counted idle shards and is
  superseded by the row above.
- The monitor is off by default and has no consumer yet beyond a JSON-lines file.
- Operations (plan 34, `docs/audit/2026-11-operations.md`, run book `docs/operations.md`): with `--metrics` the run's
  counters are scrapeable and `/healthz` answers; an image, a compose stack, a dashboard and alert rules are under
  `deploy/`. Built and run for ten minutes against mainnet from a snapshot copy; not run: the alerts firing
  under a real fault, a run caught up to the live tip with the stack, JSON logs, pruning, the conservation
  residual, other environments.
- The log on the development machine covers about 69,000 blocks; the full backfill waits for a deployment
  host.
- No query API yet; it is planned over the index store and history.
- One contracts version is reduced (v0.1.30); an upgrade shows as an undecodable log and stops the run.
