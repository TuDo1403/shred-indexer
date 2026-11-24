# risex-api: design

`risex-api` answers three questions about an account from the event log, the index store and the state engine,
exactly or not at all: every transaction the account took part in (`account_txs`), what one transaction did
(`tx`), and the account's state at a sealed block or after a transaction (`account_state`). It has no HTTP in
it: the service in `bin/risex-indexer/src/api.rs` serves its typed answers as JSON. It writes no log, index or
snapshot file and makes no chain call, so it works with the indexer and the index builder running, stopped or
killed. The system around it is in [`docs/architecture.md`](../../../docs/architecture.md), section 6; the plan is
[plan 37](../../../docs/superpowers/plans/2026-11-20-risex-indexer-37-account-history.md).

## Boundaries

- **Depends on** `rise-log` (`Reader`, `LoggedBlock`), `risex-index` (the checked lookups `account_txs_in` and
  `tx_candidates_covered`, `named`, `registers`), `risex-dapp` and `risex-history` (`History::state_at`), `risex-views`
  (`account_view`), `risex-state`, `risex-abi` (`abi_event`, `decode_raw`), `alloy` (primitives, JSON ABI,
  dynamic ABI for the fields of a log), `serde`, `serde_json`, `thiserror`.
- **Used by** `bin/risex-indexer` (the `api` subcommand).
- **Reads only.** The one thing written is the index reader's own bookkeeping, which RocksDB keeps in a
  `secondary-<pid>-<n>` directory inside `index/` and the reader removes when it is dropped
  (`risex-index::Index::open_read_only`).

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | `Limits`, `ApiError`, `AccountId`, `Point`, `PageQuery`, `Page`, `AccountStateOut`, `Status`, the cursor text |
| `src/source.rs` | `Source` (handles swapped on refresh), `View` (one set, the queries), the plan |
| `src/tail.rs` | `Tail`: the open segment read once into blocks, each account's transactions, hashes and unresolved addresses |
| `src/work.rs` | `Work`: what one request has used against its bounds; the permits for heavy work |
| `src/cache.rs` | `SegmentCache`: decoded sealed segments, least recently used out, bounded in bytes |
| `src/json.rs` | `TxOut`, `LogOut` and an account view as JSON; the fields of a log from its ABI definition |
| `src/ranges.rs` | intersect, merge, subtract on inclusive block ranges |

## How it works

**A set and a view.** `Source::refresh` opens the log `Reader`, `History` and the stops again, catches the index
reader up (`Index::refresh`, behind a lock held for that call only; the files are read with no lock held) and swaps the new set in whole. A request
takes one `View` (an `Arc` of the set) and keeps it to the end, so a refresh in the middle never gives it a
mix. The owner of the `Source` calls `refresh` every `Limits::refresh_every`.

**The plan of an account's timeline.** The covered part is the index's `acct` coverage intersected with the
sealed segments the reader lists; the tail is the open segment's blocks; the gaps are the blocks the log holds
that neither covers (the builder is behind). A cursor, or a requested range, that is not inside the covered part
is `NotCovered`; the gaps are named in every answer. A page walks the pieces newest (or oldest) first: the
indexed ranges through `Index::account_txs_in`, the tail through its own list.

**The tail.** The open segment is decoded once per set into its blocks and, with the builder's naming rule
(`named`, registrations first, an address resolved through `addr` or a registration in the tail), each
account's transactions, each hash and each unresolved address's count. It is rebuilt when the open segment
grows or the index covers more. An address registered in a sealed segment the builder has not indexed yet is
unresolved in the tail, which the gaps say.

**Bounds.** A page is at most `page_max`. A request decompresses at most `cold_segments_per_request` sealed
segments that the cache lacks, then returns the page it has with a cursor (`partial`). Work that decompresses
a segment or builds the tail takes one of `heavy_concurrency` permits for the request and waits for one while the
request has time (`Timeout` when it has none): a burst of cold pages queues instead of bouncing. A state replay takes
a permit or is `Busy` at once. The request checks `request_timeout` before each segment it opens.

**State.** `History::state_at` is the engine; the answer is `risex_views::account_view` of the state, with the
account's `inex` marks from the anchor on when that table covers the range, else `inexact: null`. A block with
no state is `NotCovered` naming the block and listing the ranges that have state.

## Failure modes

| What happens | How it shows |
|---|---|
| A question about blocks no source covers | `ApiError::NotCovered { block, covered }` |
| A hash the covered ranges do not hold | `NotFound { covered }`: absence is proven only inside them |
| An address no registration resolves | `NotFound { pending }`: the entries waiting under it |
| Every permit is out | `Busy` for a state replay; a decompression waits, then `Timeout` |
| A request passes its time | `Timeout` (checked before each segment) |
| A file cannot be read | `Internal` |

## Tests and proofs

- `tests/source.rs`: the tail in a page; pages across the tail and the index, also when the segment seals
  between them; a segment sealed and not indexed as a stated gap; strict cursors both ways; cursors and ranges
  outside coverage; clamped limits; an unresolved address; state at a block and inside one; a `tx` past the
  last; state not covered in four ways; the cold-segment cap; the cache's bytes; a hash with a shared prefix;
  an undecodable log; decimal-string amounts; a refresh with a request in flight; the timeout; the permits;
  that no file is written; the counters.
- `tests/cache.rs`: least recently used, oversize, re-insert, the budget under any sequence.

## Known limits

- The tail is decoded whole per refresh that changes it (an open segment is up to 1,000 blocks); its memory is
  not inside the cache's budget.
- A transaction's logs are those the log keeps (the tracked contracts'); the chain's other logs are not here.
- The reader's bookkeeping directory inside `index/` is written (see Boundaries).
