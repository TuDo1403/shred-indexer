# risex-api: design

Answers three questions about an account from the event log, the index and the state engine, exactly or
refused: every transaction it took part in (`account_txs`), what one transaction did (`tx`), and its state at
a sealed block or after a transaction (`account_state`). No HTTP: `bin/risex-indexer/src/api.rs` serves its
typed answers as JSON. It writes no log, index or snapshot and makes no chain call, so it works with the
indexer and the index builder running, stopped or killed. The one thing written is the index reader's own
bookkeeping, a `secondary-<pid>-<n>` directory RocksDB keeps in `index/` and removes on drop.

## Files

| File | Responsibility |
|---|---|
| `src/lib.rs` | `Limits`, `ApiError`, `AccountId`, `Point`, `PageQuery`, `Page`, `AccountStateOut`, `Status`, the cursor text |
| `src/source.rs` | `Source` (handles swapped on refresh), `View` (one set, the queries), the plan |
| `src/set.rs` | `Set`: what one refresh opened (log listing, history, stops, sealed and open ranges, state ranges) |
| `src/stored.rs` | An account's state read from the index's history tables instead of replayed |
| `src/tail.rs` | `Tail`: the open segment read once into blocks, each account's transactions, hashes and unresolved addresses |
| `src/work.rs` | `Work`: what one request has used against its bounds; the permits for heavy work |
| `src/cache.rs` | `SegmentCache`: decoded sealed segments, least recently used out, bounded in bytes |
| `src/json.rs` | `TxOut`, `LogOut` and an account view as JSON; a log's fields from its ABI definition |
| `src/ranges.rs` | the sealed segment that holds a block (the arithmetic on coverage is `risex_index::ranges`) |

## Invariants

- **Exact or refused.** An answer comes only from ranges the log, the index table or the state engine says it
  covers. A range outside them is `NotCovered` with the ranges that are; a part of the log neither the index
  nor the open segment answers for (the builder is behind) is listed in the answer as a gap. Every answer says
  which block it is as of.
- **A request sees one set.** `Source::refresh` reopens the log reader, `History` and the stops, catches the
  index reader up (under a lock held for that call only) and swaps the new set in whole; a request keeps its
  `View` to the end, so a refresh never gives it a mix. The owner calls `refresh` every `Limits::refresh_every`.
- **Absence is proven only inside coverage.** A hash the covered ranges do not hold is `NotFound { covered }`;
  an address no registration resolves is `NotFound { pending }`.
- **A page repeats nothing and skips nothing**, also when it goes from the tail into the index and when the open
  segment seals between two pages.

## Decisions and limits

- **The plan of a timeline.** Covered = the index's `acct` coverage intersected with the sealed segments the
  reader lists; the tail = the open segment; gaps = blocks the log holds that neither covers. A page walks the
  pieces newest (or oldest) first.
- **The tail is read from the log with the builder's naming rule** (`named`, registrations first), because the
  index covers sealed segments only. It is rebuilt when the open segment grows or the index covers more; an
  address registered in a sealed segment the builder has not indexed is unresolved in it, which the gaps say.
  It is decoded whole per refresh that changes it (up to 1,000 blocks), outside the cache's byte budget.
- **Bounds.** A page is at most `page_max`. A request decompresses at most `cold_segments_per_request` segments
  the cache lacks, then returns its page with a cursor (`partial`). Decompressing or building the tail takes one
  of `heavy_concurrency` permits and waits for it while the request has time (`Timeout`), so a burst of cold pages
  queues instead of bouncing; a state replay takes a permit or is `Busy` at once.
- **State**: `stored::read` answers from the history tables (a few lookups) where it can, else `History::state_at`
  replays under a permit; the answer is `risex_views::account_view` of the state with the account's `inex`
  marks from the anchor up to the point when that table covers the range, else `inexact: null`. The tables cannot say at an
  anchor block, in the open segment, where a market has no book (a view lists every such market as a leg) or
  where the account has no record (only a replay tells an empty account from an unknown one). A block with no
  state is `NotCovered` listing the ranges that have state.
- A transaction's logs are those the log keeps (the tracked contracts'); the chain's other logs are not here.
- Tests: `tests/source.rs` (tail, cursors, coverage, gaps, state four ways, caps, refresh in flight, timeout,
  permits, no file written) and `tests/cache.rs`.
