# rise-source: design

Where blocks come from. It defines the one shape every consumer sees, a `Block` holding the logs of each
transaction in chain order, and three ways to get it: recorded JSON files, a JSON-RPC node and the live shred
stream. It does not decode a log, order shreds against sealed blocks (`rise-order`), retry, time out or read
ahead (the engine's `drive` and `ahead` do), or detect a reorganisation (the sealed side compares
`Block::parent_hash`, which `RpcSource` fills and the event log and recordings do not).

## Features and files

Features `rpc` (`RpcSource`, HTTP) and `shred` (`run_stream_with_stats`, WebSocket) are off in the workspace
dependency: the readers of the log and the orderer need only the data types and link no network client.

| File | Responsibility |
|---|---|
| `src/lib.rs` | `TxLogs`, `Block`, `SourceError`, the `BlockSource` trait |
| `src/record.rs` | The recording envelope (receipts as the RPC returned them, with number, hash and timestamp beside them) and `txs_from_receipts` |
| `src/file.rs` | `FileSource`: replays `<dir>/<number>.json`; blocking reads on purpose, it is for tests and offline scans |
| `src/rpc.rs` | `RpcSource` and the pure `block_from_rpc` (feature `rpc`) |
| `src/shred/wire.rs`, `stream.rs` | The shred wire format and the long-lived stream client: connect, subscribe, parse, report gaps, reconnect |

## How it works

**Sealed blocks.** `RpcSource` sends `eth_getBlockReceipts` and `eth_getBlockByNumber` together, because the
receipts of a block without logs carry neither hash nor timestamp. `block_from_rpc` returns `NotYetAvailable` on a
`null`, checks the header's number, every receipt's `blockHash` against the header's, and the receipt count against
the header's transaction count; `txs_from_receipts` checks log indexes inside a receipt are consecutive and the
transaction indexes run from 0 without a hole. `FileSource` goes through the same `txs_from_receipts`.

**Shreds.** One task owns the connection: connect within 5 s, subscribe, deadline moved 5 s on at each text frame (a ping is not life);
close, error or 5 s of silence goes to backoff (250 ms doubling to 10 s, reset after a connection that delivered a
shred). A frame is parsed in one pass straight to a `Shred`; one that is not a shred is parsed again only to
classify it (`malformed`, `rpc_errors`, or nothing), and a shred it finds is delivered without its state text. A shred with the key delivered last is dropped; otherwise
`classify` gives a `GapReason` (`Reconnect`, `ShredIdx`, `SkippedBlock`) and a `Gap` is sent before the shred.

## Invariants

- **`Block.txs` has every transaction index from 0 to n-1, in order**; a receipt's log indexes are consecutive.
- **A block built from RPC has the header's number, hash and transaction count**; an envelope for another block
  is rejected; the file and RPC paths share `txs_from_receipts`.
- **Two requests per block, checked against each other**: a reorganisation between the round trips would pair one
  block's receipts with another's header, and contiguous indexes do not catch an answer cut short at the end.
- **A `Gap` precedes the shred after every discontinuity**; an immediate repeat is dropped.
- **A quantity is a non-negative JSON integer or a `0x` hex string**; any other status is not a success.
- **Requests ask for gzip**: a block's receipts are megabytes of JSON, and without it a run stalled (twenty blocks
  took 152 s, then 19 s: `docs/audit/2026-11-hardening.md`, section 6).

## Decisions and limits

- `src/shred/{wire,stream}.rs` began as a copy of the risk bot's replica client; they have diverged and follow
  the workspace lints.
- **One frame is 3.0 µs with `Skip` and 3.1 µs with `Raw`** (the text of `stateChanges`, 50.5 % of the bytes,
  kept and decoded for one contract on demand: for exact marks); the two-pass fallback is 8.9 µs
  (`cargo bench -p rise-source --bench shred_parse`, `one_pass_no_state` is `Skip`). A block's first shred is delivered at once.
- `RpcSource` has no timeout and no retry (`SourceError::Timeout` is built by the caller); the shred stream is not
  compressed (about 3.5 MB/s inbound). With `Skip` or `Raw`, a shred whose `stateChanges` is malformed is
  delivered, not counted. With `Raw` a frame without `stateChanges` is given the text `null` (counted in `missing_state_changes`), so that a consumer reading the words of each shred never takes another shred's for it. A shred's `TxLogs` gets its `first_log_index` from the frame's `startingLogIndex` (0 when the frame lacks it), and a zero sender when the stream gives none.
- **The gap and reconnect paths were not seen on mainnet in the recorded runs**; they rest on unit tests and the
  orderer's (`docs/audit/2026-11-live-ordering.md`, section 5).
