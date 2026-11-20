# The consumer feed: one writer, any number of independent readers

A design. Section 11's slice is built (see there); the rest is not built or measured; figures marked "recorded" are from `docs/audit/`.

## 1. What is wanted

Products around the indexer, with different needs:

| Product | Must react | Reads |
|---|---|---|
| Copy trading bot | at the shred | the orders and fills of followed accounts |
| Liquidation bot | at the shred | unhealthy accounts, and their positions to prepare transactions |
| Invariant alerts: equity never below zero, conservation residual, oracle down | within seconds | verdicts, balances, token totals, feed age |
| Market and account statistics, charts | seconds to minutes | sealed state and events over time |
| Order book view (bids and asks) | tens of milliseconds | book levels |
| Account history for audit | on request | every event of an account, sealed |

Conditions: none of them may slow the indexer; they are independent of each other; a new one is added without
touching the others; it is general and fast.

## 2. The idea

The indexer writes **one ordered feed, once**, and never waits for a reader. Every product is a reader of that
feed, in its own process, holding its own state.

This is what the liquidatable monitor already is in small: the publisher emits ordered updates and a shard is a
function of them (`crates/risex-views/src/publish.rs`, `shard.rs`; the design says a shard "can be a call on
the loop's thread, a thread of its own, or later another machine fed the same updates"). The feed makes that
stream a public, versioned interface and widens what it carries.

```mermaid
flowchart LR
  IDX[indexer<br/>pending thread] -->|one write per message| RING[(shared-memory ring<br/>tier 0)]
  RING --> B1[copy trading bot]
  RING --> B2[liquidation bot]
  RING --> RELAY[relay]
  RELAY -->|WebSocket, gRPC<br/>tier 1| A1[alerts]
  RELAY --> A2[order book view]
  IDX -->|sealed side| LOG[(event log, index, history<br/>tier 2)]
  LOG --> API[API: account history]
  LOG --> P1[statistics projector] --> TS[(time-series store)]
  SNAP[snapshot service] -. resync .-> B1
  SNAP -. resync .-> RELAY
```

## 3. The feed

A sequence of messages, each with a sequence number, the block, the transaction index and whether it is of the
pending or the sealed state.

| Message | Carries | Exists today |
|---|---|---|
| `Event` | one decoded event of a transaction, with the accounts and market it names | no (events are decoded, not published) |
| `Record` | one account's risk record after a change | yes |
| `Market` | one market's row (mark, funding, maintenance factor, has a book) | yes |
| `Level` | one book level's new size on one side | no (needs the book to report touched levels, as the state reports touched users) |
| `Verdict` | a unit whose health changed | yes (to the JSON-lines consumer) |
| `Seal`, `Rollback`, `Suspect`, `Settled`, `Commit` | the markers that say what may be trusted | yes, internally |

Rules of the feed:

- **Ordered and gap-detectable.** Sequence numbers are consecutive; a reader that sees a jump has been lapped.
- **Pending and sealed are both there.** A reader chooses: a bot follows pending and honours `Rollback` and
  `Suspect`; an auditor reads sealed only.
- **Each class is a switch.** `Event` and `Level` cost the indexer to produce, so each is off unless a reader
  class needs it, and each has a budget in the speed gate (`crates/risex-gate`).
- **Versioned.** A header names the format version; a reader refuses a version it does not know.

## 4. Three tiers of delivery

| Tier | Transport | Added latency | When the reader is slow | Readers |
|---|---|---|---|---|
| 0. Reflex | a fixed ring in shared memory (a file on a volume both containers mount); one writer, a cursor per reader | about a microsecond with a spinning reader; 10 to 25 µs if it sleeps (recorded for in-process queues; across processes unmeasured) | it is lapped: it sees the gap and resyncs | bots on the same host |
| 1. Live | a relay process reads the ring and serves WebSocket or gRPC, with filters and a snapshot on connect | milliseconds | the relay drops its queue and sends a snapshot | alerts, the order book view, dashboards, readers on other hosts |
| 2. Record | the event log, the index store and history, as files; projectors write their own stores | seconds; any past block | never: it is complete and sealed | the API, account history, statistics, audits |

The indexer's cost is one write per message into the ring, whatever the number of readers. The relay and the
projectors are readers like any other, so tiers 1 and 2 cost the indexer nothing more.

**Resync.** A reader that starts late, was lapped or restarted asks the snapshot service for the state as of a
sequence number, loads it, and continues from the ring. The publisher already does this for a shard that fell
behind (`Publisher::republish`); the service makes it available outside the process, from the indexer's own
snapshots so that the pending thread is not asked.

## 5. The reader library

One crate that every Rust consumer links: it attaches to the ring or the relay, applies messages to a local
mirror (accounts, markets, book levels, as much as the reader asks for), exposes it for reads in memory, and
handles gaps, rollbacks and doubt. A bot then asks its own memory, not a server: no request round trip.

For the liquidation bot the mirror can be the existing `Shard`, so it gets the contracts' own margin arithmetic
and the exactness the monitor is proven to (`docs/audit/2026-11-liquidatable-monitor.md`).

## 6. How each product is built on it

| Product | Tier | Subscribes to | State | Notes |
|---|---|---|---|---|
| Copy trading bot | 0 | `Event` for the followed accounts (placements, fills, cancels) | pending | acts at the shred; needs a rule for a rollback after it acted |
| Liquidation bot | 0 | `Verdict`, `Record`, `Market` | pending | prepares the transaction when a unit nears the line; sends at the verdict |
| Equity never below zero | 1 | `Verdict`, `Record` | pending to warn, sealed to confirm | the closeout verdict and a negative balance |
| Conservation residual | 2 | sealed balance totals; the token's balance held by the contract at that block | sealed | one chain read per check; a projector, not the indexer |
| Oracle down | 1 | `Market` rows with no mark; feed age; the indexer's own stream health | either | also what an operator needs (the metrics endpoint of the convergence program, phase 6) |
| Statistics and charts | 2 | the event log and history | sealed | a projector into a time-series store, an API over it |
| Order book view | 1 | `Level`, and a snapshot of the book on connect | pending | the relay coalesces level changes per frame for a browser |
| Account history | 2 | the event log through the account index | sealed | the API (plan 21); needs the index's coverage check first |

## 7. Why it meets the conditions

- **The indexer is not slowed**: it writes to a ring and never blocks; the gate measures what producing `Event`
  and `Level` costs and holds it to a budget.
- **Independence**: a reader is a process with its own state; its crash, its backlog or its deploy touches no
  other.
- **Scale by adding readers**: on the same host to the ring, elsewhere to the relay; several relays behind a
  load balancer; a heavy analysis as its own projector.
- **General**: a new product is a new reader of an existing message class, or a new class behind a switch.

## 8. What it costs and what can go wrong

- **Producing `Event` and `Level`** is new work on the pending thread. Budget: under a microsecond a
  transaction for both, checked by the gate; if it cannot be met, they are produced by a reader that re-derives
  them from `Record` and the log instead.
- **Tier 0 needs the same host** and a shared volume; a bot elsewhere uses tier 1 and pays the network.
- **Acting on pending state can be undone.** Rollbacks were zero in the recent live runs but are possible by
  design; each bot states what it does when one arrives after it acted.
- **A lapped reader misses messages.** That is the price of never blocking the writer; the mirror is rebuilt
  from a snapshot, so state is not lost, but an event stream reader must take the missed events from tier 2.
- **Exactness is proven for records and verdicts**, not yet for `Event` and `Level` as a stream: they need
  their own equality test (events against the log; levels against the book mirror).

## 9. Order of building

1. The feed format, the ring writer and the reader library, with the liquidation bot's mirror as the first
   reader. Proof: the reader's units equal the in-process monitor's over the mainnet range, and the gate shows
   the writer's cost.
2. The snapshot service and resync.
3. `Event`, then the copy trading reader.
4. The relay, `Level`, the order book view and the alerts.
5. The API, account history and statistics (plan 21 and the index coverage fix).

Each step is its own plan, written against the code as it then stands, and each passes the gates of the
convergence program.

## 10. The owner's answers (2026-11-19)

- **Language:** the bots are in Rust, so the reader library is used directly; no C interface.
- **Host:** a bot that needs the speed runs on the indexer's host and reads the shared-memory ring (tier 0); every
  other consumer uses the relay over WebSocket or gRPC (tier 1). Both tiers are built.
- **Rollback:** a bot acts on pending state and accepts that an action is sometimes wasted. The feed still marks a
  rollback, so a reader's state stays right, but no "undone" protocol is owed to the bots.
- **Statistics:** no store is fixed. The store is chosen per requirement and must scale with it; the feed and the
  event log are the only contract, so a store can be added or replaced without touching the indexer.

## 11. The first slice: decisions (2026-11-20)

The owner chose to publish the monitor's update stream (against verdicts only, which carry no positions, and
against moving the checking out of the indexer, which removes the reference the proof compares with). This
section fixes what section 9 step 1 builds. **Built** (plan 35, `docs/audit/2026-11-feed-ring.md`): the ring
(`crates/risex-feed`), the mirror, the monitor's writer (`--feed`), the gate's two cases, the first consumer
(`bin/risex-watch`, `feed-watch`) and the compose service. Not built: late join and resync, the message classes of
section 3 beyond the monitor's updates, the relay. The live cost of the writer was not measured.

**What is published.** Every update the monitor's publisher emits, in its order: an account's risk record, a
market's row, `Suspect`, `Settled`, `Reset`, `Commit`. No new message class in this slice: `Event`, `Level` and
`Seal` as a message come later. The in-process shards, the JSON-lines consumer and the metrics stay as they are.

**The ring.** A file mapped into memory, one writer, any number of readers, on a path both sides can open (a
shared volume between containers).

- A header: a magic number, the format version, the capacity, a run id chosen at start, and one atomic counter,
  the number of bytes ever written.
- Frames of variable length (a record's size follows its legs): a length, a kind, the payload, little-endian,
  fixed layout written by hand so the format does not depend on a library's encoding.
- The writer copies a frame in and then publishes the counter. It never reads a reader's position, never waits
  and never fails because of a reader.
- A reader keeps its own position in its own memory. It copies a frame out and then checks the counter again: if
  the writer has come within one maximum frame of overwriting what was copied, the copy is discarded and the
  reader is lapped. A reader that finds a run id other than the one it attached to stops.
- A reader chooses how to wait: spin for the lowest latency, or poll with a short sleep. No wake-up call across
  processes in this slice.

**What it needs that the repository has not had.** One new dependency, `memmap2`, to map the file; and one small
module of `unsafe` code, because reading memory another process writes cannot be expressed otherwise. That
module is the only place with `unsafe`, has its own tests (a writer and readers at full speed with checksummed
frames, a reader made slow on purpose, a wrap at every offset), and a model of the lapping rule.

**The reader library.** A crate a Rust consumer links: open the ring, follow it, hand each update to a `Shard`
(the same code the in-process monitor runs), and report being lapped. A consumer reads accounts, positions,
margins and verdicts from its own memory.

**Start and recovery.** A reader attaches when the indexer starts and gets the publisher's opening full set
through the ring like any shard. In this first slice a reader that started late, or was lapped, stopped with an error,
and the documents said the indexer had to be restarted for it; the second slice (section 12) removed that: a late or
lapped reader joins without touching the indexer.

**Rollbacks.** As the owner decided: a consumer acts on pending state and accepts a wasted action. The stream
already republishes what a rollback changed and carries `Suspect` and `Settled`, so a reader's state stays
right; nothing more is owed to a bot.

**The first consumer.** A small program that follows the ring and writes one line per change: a unit that became
liquidatable or closeout, or returned to healthy, and an account whose Cross balance or an Isolated position's
balance is below zero. It replaces the slow gauge of the operations work as the fast signal; the gauge stays as
a backstop.

**Proof.** The reader's units equal the in-process monitor's over the mainnet range at 1, 2 and 4 shards, with
rollbacks; a lapped reader always knows it; the gate shows the writer's cost in instructions and allocations
(expected: no allocation, a copy per update); with the ring off the service is unchanged.

**What cannot be shown on this machine.** The added latency live, ring on against ring off: that needs
`scripts/live-compare.sh` on a quiet host. Until it runs, the cost is known from the gate only.

## 12. The second slice: joining late (decided 2026-11-20)

The owner chose a full set written by the sealed side, plus a block index in the ring, over a rolling full set
written by the pending thread (which would delay every commit for everyone) and over readers rebuilding from the
state snapshots (minutes to join, and a reader would need the whole reducer). **Built** (plan 36,
`docs/audit/2026-11-feed-join.md`): ring format version 2 with the block index (`crates/risex-feed/src/ring.rs`), the
full-set file (`src/full.rs`, written from `bin/risex-indexer/src/sealed/snapshots.rs`, `--feed-full-every`),
`Mirror::join`/`open`/`rejoin`, and `feed-watch` joining and rejoining. Two details differ from the text below: an
entry's block word is stored last (busy first), so a reader needs no sequence word, which makes it four stores a
block, three relaxed and one release; and a rejoin reports the blocks missed, not the commits, since the ring has
no commit counter.

**The full-set file.** Every `--feed-full-every` sealed blocks (default 10, about 10 s at one block a second) the
sealed side clones its state, as it already does for snapshots, and on a blocking thread runs a fresh
`Publisher::start` over the clone: every market row and every active account's record, in the ring's own frame
format. It writes them, with the ring's run id and the block B, to a file beside the ring, atomically (temporary
file, sync, rename). One write at a time; a write still running when the next is due skips that one. No file is
written while the run is condemned.

**The block index.** The ring's header grows (format version 2) by a circular table of recent block starts. When
the pending thread starts applying a block, the writer stores the block number, the ring position at that moment
and the doubt then in force (the `At` of the open `Suspect`, or none). One entry per block, three words, no
allocation. Frames after that position are of that block or later blocks, or are seal and rollback frames
computed from the pending state at the time, so all of them are as new as or newer than block B's sealed state.

**Joining.** A reader that starts late, or is lapped, loads the newest full-set file of the ring's run, finds the
first index entry for a block above B, applies the full set to a fresh shard, applies the doubt recorded with that
entry, and follows the ring from its position. If the position has already been overwritten (the sealed side
trailed the pending side by more than the ring holds), or no entry above B exists yet, it waits for the next file
or the next entry. A reader that is lapped rejoins the same way and reports how many commits it missed.

**What a joined reader holds.** Every record is a whole replacement, so after the replay a joined reader holds
the pending state's records for every account touched since block B, and the sealed state's records for the
rest. Those two are equal except where the pending side left an inexact mark the sealed side settled from node
storage (a block applied from receipts: catch-up, or the block after a rollback). There, the joined reader is the
more exact of the two. The proof measures how many accounts that is.

**Cost.** Nothing new per commit, and one comparison per transaction, on the pending thread: four word stores (three relaxed, one release) per block. On the
sealed side, a state clone every 10 blocks (2 to 8 ms recorded) and the full set computed on a blocking thread.
