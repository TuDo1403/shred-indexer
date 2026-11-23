# History: event log, time travel and query API

Design for the project owner's approval. It extends `2026-11-10-risex-indexer-design.md` and reverses one of its
decisions: section 3 and section 10 there say no event log is kept. This design keeps one.

## 1. Intent

The indexer holds the current state of the RISEx perps contracts in memory. The owner wants the past as well,
for audit and investigation: what an account did and when, and what the state was at any point, down to one
transaction. Examples the owner gave, as illustrations and not as scope: how long an account was liquidatable
before it was liquidated; whether an account's interactions look suspicious.

What is asked for here is the core that such questions sit on, built so that it scales: in data, in the kinds of
question asked, and across contract upgrades. The questions themselves are later work.

## 2. Goals, non-goals, anti-goals

Goals:

- History at transaction granularity, for every sealed block from the day this ships, and backfilled to the
  contracts' first deployment by a job that runs beside the live indexer.
- The smallest store that still answers quickly: one copy of what cannot be derived, and everything else derived.
- An HTTP API for reading it, fit to run as a service.
- A start-up whose cost does not grow with the number of accounts.
- No cost to the live path: the latency from a shred to the pending state stays where it is.

Non-goals (now):

- Any particular analysis: liquidation timing, suspicion rules, reports. Each is a derived table and an endpoint
  added later (section 9).
- Reconstructed state for blocks before the v0.1.30 upgrade (section 7).
- Authentication, quotas and TLS in the API service: a reverse proxy in front does those.
- Pending (unsealed) data in history.

Anti-goals:

- A second source of truth. If a derived table and the log disagree, the table is wrong and is rebuilt.
- A historical query that slows the live indexer.
- A database server to operate.

## 3. Constraints

- The reducer reproduces the contracts at tag `v0.1.30` (upgrade at block 26,616,862) and is proven against that
  version's storage. It is not valid for earlier versions.
- Sealed blocks are treated as final, as in the existing design. A sealed-block reorg is not handled there and is
  not handled here.
- Measured on 200 consecutive mainnet blocks (26,946,853 on): 145 transactions with logs of tracked contracts per
  block, 642 such logs, 120 KB of topics and data per block (192 bytes a log); 14.9 KB per block with zlib level
  9 and 4.9 KB with xz. That is 10.6 GB a day raw, 1.3 GB and 0.43 GB compressed. Transaction hashes are 32
  random bytes each and do not compress: 4.6 KB per block, 0.4 GB a day, on top.
- The reducer applies a transaction in about 0.5 µs (replay of 1,000 blocks, 238,778 transactions, 118 ms). A
  snapshot of the state is about 4.3 MB uncompressed and loads into about 34 MB of memory.
- The chain makes one block a second. Events as old as block 8,549,133 exist, so the backfill spans at least 18
  million blocks.

## 4. Approaches considered

| | A. Event log and snapshots | B. Change sets and a history index | C. Versioned Merkle Patricia tree |
|---|---|---|---|
| What is stored | The raw logs, once; a full state now and then | Every write's old value, and for each key the blocks it changed in | Every version of every tree node on the path of every write |
| Size | Smallest: the logs are the information | Several times A | Largest: each node carries 32-byte hashes, each write rewrites a path |
| State at one point | Load the snapshot before it, replay | Read directly | Read directly |
| A reducer change | Replay | Rebuild everything | Rebuild everything |
| What it adds | Nothing else needed | Direct reads without replay | A root that commits to the state |

**Chosen: A.** The owner asked for the smallest store with fast queries. Replay is fast enough to stand in for
stored state: at 0.5 µs a transaction, an hour of chain is about half a million transactions, a quarter of a
second of reducer time. B buys direct reads at several times the size and needs a rebuild after every reducer
change. C's one benefit, a state root others can verify, has no use here: this state is a derived view whose root
matches nothing on chain, and its only reader is its owner. Tamper evidence, if wanted, is a checksum per segment.

## 5. Architecture

One rule: **the event log, plus one imported anchor state per stretch of history that has state, is the only
source of truth; everything else is derived from them and can be deleted and rebuilt.** An anchor is a full state
read from the chain at one block (6.2). It is the one thing besides the log that cannot be recomputed from the
log, because events are changes and need a starting value.

```
 shreds, sealed blocks ──> live indexer (as today) ──sealed blocks──> ┐
                                                                      ├─> 1. EVENT LOG (immutable segments)
 archive node ──> backfill job ───────────────────────────────────────┘        │
                                                                               ├─> 2. STATE ENGINE (snapshots + replay)
                                                                               ├─> 3. INDEXES and derived tables
                                                             4. QUERY API <────┘   (reads 1, 2, 3; writes nothing)
```

| Part | Holds | Written by | Scales by |
|---|---|---|---|
| 1. Event log | Raw logs of the tracked contracts, in chain order, per block its number, hash and timestamp, per transaction its index and hash | The live indexer (new blocks), the backfill job (old blocks) | Segments are independent immutable files: more disk, colder storage for old ones, stronger compression with age |
| 2. State engine | A full state every so often; the reducer | A replay over the log | Snapshot spacing trades disk for query time; replays are independent and run in parallel |
| 3. Indexes and derived tables | Where things are in the log (by account, by event kind, by transaction hash); any table a question needs | A pass over the log, per index | Each is separate: added, dropped or rebuilt alone |
| 4. Query API | Nothing | — | Stateless: as many copies as wanted |

Processes: the live indexer (existing binary, one new duty), the backfill job, the index builder, the API
service. They share a directory and nothing else. Any of the last three can run on another machine from a copy of
it.

## 6. The parts

### 6.1 Event log

- **Unit:** a segment, covering a run of consecutive blocks, 1,000 by default. Once complete it is compressed,
  given a checksum, renamed into place atomically, and never written again.
- **Content per block:** number, hash, timestamp; per transaction that has a log of a tracked contract: its index
  in the block, its hash, its sender, and its logs in order, each with the contract, the topics, the data and the
  log's index in the block as the chain numbers it. Transactions without such a log are not stored, so a
  reverted attempt leaves no trace here. The reducer's input (`Block`, `TxLogs`) is built from this, so a replay
  from the log runs the code path that already exists for recorded blocks. (My call: the sender and the chain's
  log index are more than the reducer needs. They are stored because segments are immutable and an audit needs
  both: who sent it, and a position that matches a block explorer.)
- **A position** in the log is (block, transaction index, chain log index).
- **Segment header:** format version, chain id, first and last block, the contracts version of the range (6.5),
  the tracked-contract list it was filtered with. A segment whose list lacks a contract that 6.5 names for its
  range counts as a gap and is fetched again: a range filtered with the wrong list must not look complete.
- **The open segment:** the live indexer appends each sealed block as a length-prefixed record with its own
  checksum and syncs it to disk. After a crash the tail is read back record by record and a torn last record is
  cut off. The block it belonged to is fetched again by the normal catch-up.
- **Seams and gaps:** segments name their range explicitly, so a short segment is legal where live started, where
  backfill meets it, and around a gap. A range no segment covers is a gap. Gaps are found by listing, and the
  backfill job fills them.
- **Raw, not decoded.** Logs are stored as the chain gave them. Decoding belongs to readers, so a new ABI or a
  fixed decoder needs no rewrite of the log.

### 6.2 State engine

- **Snapshots:** the existing snapshot format, compressed, written once every 3,600 sealed blocks by default (an
  hour), each named by its block. The live indexer already copies its sealed state off the loop to write one
  every 600 blocks; that file stays the restart point, and every sixth is kept as history.
- **State at a point:** `state_at(block, tx_index)` loads the newest snapshot at or before the point and replays
  the log up to and including that transaction. The worst case is an hour of chain. Results for recent points are
  kept in a small cache.
- **Anchors:** a full state imported from the chain at one block, by the existing import. One is made at the
  first block of each stretch that has state: the start of a contracts version, and the block after any point
  where the sealed state could not be carried on (below). An anchor is kept for good. It is valid for every
  reducer build that reads the same state encoding (`STATE_REVISION`); a build that changes the encoding ships a
  conversion of the anchors or imports them again at their blocks from the archive node.
- **History snapshots** are derived: valid only for the exact reducer build that wrote them. After a reducer
  release they are written again by a replay from the anchor, in the background; until that reaches a point,
  `state_at` for it replays from the nearest valid snapshot or the anchor, which is slower and still correct.
- **Where state stops.** If the live indexer or a replay stops on a reducer error or on a new market whose grid
  the order book does not confirm, state ends at the block before. A replay of the log would stop at the same
  block. State resumes at the next anchor, and the range between has events and no state. A small coverage file
  lists the ranges that have state; the API answers from it and does not guess.
- **Checks made outside the log.** The live indexer and the backfill replay both confirm a new market's grid
  against the chain (the backfill has the archive endpoint). The API process makes no chain call: it replays only
  inside ranges the coverage file lists, which one of those two already checked.
- **Inexact marks.** The reducer reports positions it could not make exact. Those reports are not part of the
  state. They go to a derived table, `inex`: the index builder (plan 18) replays the sealed part of each state range from its
  anchor or the nearest history snapshot and writes them, and an answer about such a position says so.

### 6.3 Indexes and derived tables

- The event log itself is plain files (6.1) and uses no database engine: it is written once, in order, and never
  updated.
- Indexes and derived tables live in an embedded key-value store, in process, with no server. **Decision:
  RocksDB.** It is the one candidate that compresses its data (index entries are repetitive: one account, rising
  positions), an account's timeline is one prefix scan, a transaction hash is one filtered lookup, and a backfill
  of 18 million blocks can be sorted offline and ingested as files. Against it: a C++ dependency and longer
  builds. MDBX reads faster and stores two to three times as much; redb is pure Rust and simplest, and stores
  more and loads slower. Measured on 68,369
  blocks of the v0.1.30 range (`docs/audit/2026-11-index-store.md` section 1): RocksDB's tables are 4.5 times smaller than redb's after
  compaction (197 MB against 891 MB), and redb answers faster, though every query of both takes under a millisecond. redb 4.6 can be followed by a
  second process too, but its reader cannot open the file after the writer was killed until the writer has repaired it.
- The tables (plan 18; numbers are big-endian, a position is block `u32` and transaction index `u16`): `acct` (user, position) with the number
  of the account's logs in that transaction, one entry per account per transaction and not per log; `addr` (address to user id); `txh` (the first
  8 bytes of the hash and the position; the log holds the full hash and the reader compares it); `kind` (the first 4 bytes of topic0 and the block)
  with the number of logs, so events of a version no longer deployed are found too; `inex` (user, position, market, reason); and `pend`
  (address, position) for what names an address whose user id is not known yet. Per block and per transaction, not per log: a cursor that is a
  position in the log is what the API needs, and per-log entries for events that occur in every block would outweigh the log. Sealed segments only:
  the index trails the head by up to one segment, and the API reads the open segment's tail from the log.
- The account index is keyed by the contracts' user id, with `addr` beside it. It is built by decoding alone, so it works wherever the ABI decodes,
  before v0.1.30 too. It lists an event under every account the event names, by address, by user id or inside an order id (one exhaustive `match`
  over the ABI's events decides, so a new event does not compile until someone decides). It does not list a maker under the taker's fill, because
  that event names no maker; the maker's own settlement event does. Attributing the fill to the maker at the moment of the take needs the
  reducer and is the first candidate for a derived table, not part of this index. A segment indexed before the one that registers an account
  (the backfill writes newest first) leaves its address-only entries in `pend`, and they move to the account in the batch that registers it, so
  the finished index equals one built oldest first. (My call.)
- Each index and table records the log range it covers and the version of the code that built it. A builder
  process extends them as segments appear and rebuilds one from scratch on a version change.
- A derived table is how any later analysis is added. It may be filled by the live indexer where the value is
  cheap to observe live, or by a replay; either way it can be rebuilt from the log.

### 6.4 Query API

- A separate, read-only, stateless HTTP service with JSON bodies and a published description of its endpoints.
- Every answer states the block, and where it applies the transaction, it is as of, and which ranges of history
  are present.
- Lists are paged with a cursor that is a position in the log, so paging is stable while the log grows.
- A request for state in a range that has none (6.5) says so; it does not guess.
- The endpoints themselves are not fixed by this design beyond these four needs: an account's events over a
  range; the state of an account or a market at a point; one transaction's events; the service's coverage and
  head.

**As built (plan 37, `shred-indexer api`, `crates/risex-api`).** A read-only HTTP service over the log directory, narrowed
to account history. Five `GET` routes and `/openapi.json`: `/healthz`; `/v1/status` (head, log and state ranges,
stops, each index table's coverage, counters); `/v1/accounts/{id}/txs?cursor&limit&order&from_block&to_block` (an
account's transactions, the open segment's tail included, `covered` and `gaps` stated); `/v1/txs/{hash}` (one
transaction with its logs, fields decoded when today's ABI decodes them, raw topics and data always);
`/v1/state/accounts/{id}?block&tx` (`risex_views::account_view` at a point, with the account's inexact marks from
the index when `inex` covers the range). Cursors are `block:tx`, a position in the log. A question outside coverage is
`404 not_covered` with the ranges that are; there is no endpoint for events of one kind over a range or for market state
(left for a statistics plan). Plan 21, which this supersedes, is on hold.

### 6.5 Contract versions

- A small file lists the boundaries: from which block which contracts version applies, which contract addresses
  are tracked in it, and whether a reducer exists for it. Today: one entry with a reducer, v0.1.30 from block
  26,616,862, with the addresses of `config/mainnet.toml`; everything earlier without. The earlier entries are
  written by the research of section 12, and the backfill does not fetch a range until its entry exists.
- The log covers every version. State exists only where a reducer does.
- A reducer for another version, older or newer, is added behind this boundary without changing the log, the
  indexes or the API.

## 7. Flows

**Live.** The follow loop applies a sealed block as today, then hands the block it already holds to a writer
thread through a bounded queue. The writer appends, syncs, and rolls the segment. Nothing is added between a
shred and the pending state.

**If the writer falls behind.** The queue is bounded. When it is full the loop drops the block from the queue,
not from its state: the indexer goes on, the log gets a gap, the writer closes its segment and starts a new one
after the gap, and a warning says which blocks. The backfill job fills the gap. The live path never waits for
the disk.

**Backfill.** A separate, standing process that works on ranges the log lacks, newest first. It also fills what
the live indexer leaves: a gap from a full queue, and the blocks that pass while the indexer is stopped. So the
log stays complete whether or not the reducer is healthy. (My call: this in place of a second writer that
follows the tip without the reducer.) Two passes:

1. Fetch: logs of the tracked contracts by block range from the archive node, with each block's hash and
   timestamp, written as segments. Resumable, and safe to run twice (a range already present is skipped).
2. Replay: for ranges that have a reducer, starting from the range's anchor (6.2), replay forward, writing the
   hourly snapshots, the coverage file and the inexact marks.
   The end of the replay must equal the live indexer's state at the same block: that is its proof.

Before the v0.1.30 upgrade only pass 1 runs: the events are there, the state is not.

**Start-up.** In order of preference: (1) the indexer's own last snapshot, then catch-up, as today; (2) the
newest history snapshot, then a replay of the log to its end, then catch-up from the chain; (3) the import from
the chain, about 16 minutes, needed only when no anchor or snapshot is usable: the first start for a contracts
version, or a build that changed the state encoding without a conversion. A reducer release that keeps the
encoding uses (2) from the anchor.

**Query.** The API finds positions through an index, reads events from segments, and asks the state engine for
state. It runs replays in its own process.

## 8. What must stay true

- **The live path is not slower.** The proof is the one used for every change so far: the 1,000-block replay
  interleaved before and after, and a mainnet run with every latency stage beside the previous run's, plus a run
  with the disk deliberately stalled that shows the loop did not wait. A regression that repeats blocks the
  change.
- **The log is complete or says where it is not.** Every block is in a segment or in a listed gap.
- **A replay from the log gives the state the live indexer had.** Checked by comparing a replayed state with a
  fresh import from the chain at the same block, as the existing tools do.
- **Readers never block the writer.** They read complete segments and snapshots, and the open segment only up to
  its last synced record.

## 9. How it grows

| Later need | What it costs |
|---|---|
| A new question (liquidation timing, suspicion rules) | A derived table and an endpoint |
| More accounts or markets | Larger snapshots; tune their spacing |
| A higher event rate | Segments fill sooner |
| A contract upgrade | A boundary and a reducer |
| Ad-hoc analysis in SQL | An export of the log to a columnar format: another derived output |
| Another region or reader | A copy of the directory and another API process |
| Less disk for old history | Recompress old segments harder, or move them to colder storage |

Expected size at today's activity: 0.8 to 1.7 GB a day for the log (events plus transaction hashes), about 0.1 GB
a day for hourly snapshots before compression, and the transaction-hash index as the largest index.

## 10. Left to the builder

- The byte layout of a segment and the compressor and level, chosen by measuring size against read speed on
  recorded blocks. The figures in section 3 are zlib and xz, not the final choice.
- How positions are encoded in an index, and the store's tuning.
- Segment length, snapshot spacing, queue length and cache size: the defaults above are starting points to be
  confirmed by measurement.
- How the backfill job paces itself against the archive node, and the size of its fetch ranges.
- The web framework and the exact endpoints.

## 11. Order of work

1. The event log and the live writer, with the proof that the live path is not slower. Measure size and read
   speed here.
2. The state engine: history snapshots, `state_at`, and start-up from the log.
3. The backfill job: first the v0.1.30 range with its replay and proof, then back to the first deployment.
4. The index store and the three indexes.
5. The API service.

Each is a plan of its own and leaves something usable.

## 12. Open items

- ~~The block of the first deployment and the list of contract versions since are not known yet.~~ Found in plan 17
  (`docs/audit/2026-11-backfill.md`, section 2): the first deployment is block 7,345,352 (the authorization proxy; the
  last tracked proxy, the router, 7,345,376), and the v0.1.30 upgrade is block 26,616,862 for all three proxies it changed.
  The proxies were upgraded many times before (the perps manager at least 12), none of them changing which address
  emits, so `config/versions.toml` has two entries, `pre-v0.1.30` and `v0.1.30`.
- ~~How long fetching logs by range from the archive node takes has not been measured.~~ Measured in plan 17 (section 1, 7):
  the node answers a block's receipts in 1.5 to 3.5 s and a thousand blocks of the v0.1.30 range took 62 s at concurrency 32
  in a good hour (16 blocks/s) and 5 to 10 times that in a bad one; receipts are 0.3 to 1.0 MB a block. The v0.1.30
  range (about 436,000 blocks) is 7.6 to 36 hours and about 330 GB; the older range (19.3 million blocks) is 9 to 45 days and
  about 8 TB. `eth_getLogs` plus the full block is not cheaper (10 to 30 % more data), and every block holds a
  tracked log, so skipping empty blocks saves nothing. Whether to fetch the older range is the owner's decision.
- ~~Whether the events of older contract versions decode with today's ABI is not known.~~ On 1,000 blocks at 9,000,000
  (plan 17, section 8): 72.9 % of the tracked logs decode, 27.1 % are one orders-manager event of a version no longer
  deployed (`0xf7b18698…`, and 177 of `0x52a57fd6…`). The log stores them all; the share at other places is not known.
- ~~Which embedded store, and how large the indexes are.~~ Measured in plan 18 (`docs/audit/2026-11-index-store.md`): RocksDB, 3,089 bytes a
  block (267 MB a day) against the log's 13,465, built in 30 s for 68,369 blocks, equal to a scan of the log with 0 differences, queries in
  microseconds.
- **Addresses without a user id.** The log of the v0.1.30 range holds 36 of the registry's events, so 4.6 million `pend` entries wait; 99.87 % are
  transactions the user has anyway, and 2,653 (deposits, withdrawals, margin changes) are not in any timeline. The anchors' registry knows 2,620 of the
  2,629 addresses: seed `addr` from an anchor before the API serves timelines.
- **Inexact marks on real data.** None were found in 37,367 replayed blocks; the table is proven on fixtures only.
- ~~Replay speed including reading and decompressing segments has not been measured.~~ Measured in plan 16
  (`docs/audit/2026-11-state-engine.md`, section 2): a replay of 1,000 mainnet blocks (188,880 stored
  transactions) from the anchor takes 190 ms inside the process (10 ms to load the anchor, about 90 ms of
  reducer, about 90 ms to read and decode the segment) and 226 ms with the process; with a history snapshot
  100 blocks behind it takes 91 to 97 ms, nearly all of it the segment's decompression, because a segment is
  one zstd frame and any read of it decompresses all 1,000 blocks. A start-up from the log or a historical read
  is therefore a fraction of a second, not seconds, and the segment frame, not the reducer, is what a shorter
  read would have to cut.
