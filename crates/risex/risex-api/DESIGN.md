# risex-api: design

Answers three questions about an account from the event log, the index and the state engine, exactly or
refused: every transaction it took part in (`account_txs`), what one transaction did (`tx`), and its state at
a sealed block or after a transaction (`account_state`). No HTTP: `bin/risex-indexer/src/api.rs` serves its
typed answers as JSON. It writes no log, index or snapshot and makes no chain call, so it works with the
indexer and the index builder running, stopped or killed. The one thing written is the index reader's own
bookkeeping, a `secondary-<pid>-<n>` directory RocksDB keeps in `index/`, which the `Index` removes when it is dropped.

## Files

| File | Responsibility |
|---|---|
| `src/lib.rs` | `Limits`, `ApiError`, `AccountId`, `Point`, `PageQuery`, `Page`, `AccountStateOut`, `Status`, the cursor text |
| `src/source.rs` | `Source` (handles swapped on refresh), `View` (one set, the page and hash queries), the plan |
| `src/set.rs` | `Set`: what one refresh opened (log listing, history, stops, sealed and open ranges, state ranges) |
| `src/state.rs`, `src/stored.rs` | `View`'s account-state query; an account's state read from the index's history tables instead of replayed |
| `src/tail.rs` | `Tail`: the open segment read, and read on as it grows, into blocks, each account's transactions, hashes and unresolved addresses |
| `src/work.rs` | `Work`: what one request has used against its bounds; the permits for heavy work |
| `src/cache.rs` | `SegmentCache`: decoded sealed segments, least recently used out, bounded in bytes |
| `src/json.rs` | `TxOut`, `LogOut` and an account view as JSON; a log's fields from its ABI definition |
| `src/ranges.rs` | the sealed segment that holds a block (the arithmetic on coverage is `risex_index::ranges`) |

## Invariants

- **Exact or refused.** An answer comes only from ranges the log, the index table or the state engine says it covers. A
  range outside them is `NotCovered` with the ranges that are; a block from the log's first to its head that the answer
  does not cover (the builder is behind, or the log lacks it) is listed in the answer as a gap. Every answer says which
  block it is as of.
- **A request sees one set of files; the index is shared.** `Source::refresh` catches the index up: a reader to reopen opens under
  the shared read lock, and the write lock only swaps it in or catches it up in place, all a request waits for (a retried one,
  `Source::retrying`, may run or await a reopen). A read guard holds the reader still (no catch-up, no swap), so `stored::read`
  sees one state. The refresh then swaps in a new log reader, `History` and stops whole; a request keeps its `View`, takes the
  lock per call and may read an index newer than that `View`. The index only grows between refreshes; after a drop, a request
  planned under the old coverage is `Internal` and asked again once on a new set (as is one whose open segment sealed; an error
  neither explains is returned as is, as is a drop under a set loaded with empty `acct` coverage: `Set::behind` sees none lost).
- **Absence is proven only inside coverage.** A hash the covered ranges do not hold is `NotFound { covered }`;
  an address no registration resolves is `NotFound { pending }`.
- **A page repeats nothing and skips nothing**, also from the tail into the index and when the open segment seals between pages.

## Decisions and limits

- **The plan of a timeline.** Covered = the index's `acct` coverage intersected with the sealed segments the
  reader lists; the tail = the open segment; gaps = the blocks from the log's first to its head that neither covers,
  so a hole in the log is a gap as the writer's and `risex-audit log stat`'s gaps are. A page walks the pieces newest (or
  oldest) first, and the gaps say which blocks it skipped.
- **The tail is read from the log with the builder's naming rule** (`risex_index::tx_accounts`, registrations first),
  because the index covers sealed segments only, and when a request needs it: a piece of the timeline in the open
  segment, an address the index lacks, a hash it misses. It is read (up to 1,000 blocks, in no cache), on from where it
  stopped as the segment grows, whole again if the index covers more, or a new block registers an address older logs
  left unresolved, or the index has learned one (a seeded registration changes no coverage); not kept after a drop. One registered in a sealed segment not yet indexed is unresolved: a gap.
- **Bounds.** A page is at most `page_max`. A request decompresses at most `cold_segments_per_request` segments
  the cache lacks, then returns its page with a cursor (`partial`). Decompressing or building the tail takes one
  of `heavy_concurrency` permits and waits for it while the request has time (`Timeout`), so a burst of cold pages
  queues instead of bouncing; a state replay takes a permit or is `Busy` at once.
- **State**: `stored::read` answers from the history tables (a few lookups) where it can, else `range_for` names the range before the permit and
  `state_at_in` replays it under one; the answer is `risex_views::account_view` of the state with the account's `inex` marks from the anchor to the
  point when that table covers the range, else `inexact: null`. The tables cannot say at an anchor block, in the open segment, where a market has no
  book (a view lists every such market as a leg) or where the account has no record (only a replay tells an empty account from an unknown one). A
  block no held range holds is `NotCovered` listing the held ranges (`held_and_set_aside`: ranges whose anchor this build reads).
- A transaction's logs are those the log keeps (the tracked contracts'). Tests: `tests/source.rs`, `tests/tail.rs` (when
  the open segment is read), `tests/requests.rs` (a malformed request is refused before any work) and `tests/cache.rs`.
