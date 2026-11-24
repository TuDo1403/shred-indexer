# rise-source: design

`rise-source` is where blocks come from. It defines the one shape every consumer sees, a `Block` holding
the logs of each transaction in chain order, and three ways to get it: recorded JSON files, a JSON-RPC
node, and the live shred stream (`src/lib.rs`, module header). It deliberately does not decode a log,
does not order shreds against sealed blocks (that is `rise-order`), does not retry, time out or read
ahead (the binary's `ahead.rs` and `drive.rs` do), and does not detect a reorganisation of a sealed block.

## Boundaries

- **Depends on** `alloy` (primitives, and with the `rpc` feature the HTTP provider), `serde`, `serde_json`,
  `thiserror`; optionally `tokio`, `url`, `reqwest`, `futures-util`, `tokio-tungstenite` (`Cargo.toml`). No
  workspace crate.
- **Used by** every other crate that touches a block: `rise-order`, `risex-state`, `risex-views`,
  `rise-log`, `rise-history`, `risex-index`, both binaries, and `risex-abi` as a dev-dependency.
- **Features** (`Cargo.toml`), both on by default for a build of this crate alone, both off in the
  workspace dependency (`Cargo.toml` at the root, `default-features = false`):
  - `rpc`: `RpcSource` and `block_from_rpc`, with the HTTP client.
  - `shred`: `shred::run_stream_with_stats`, with the WebSocket client. The shred wire types do not need it.
  - They exist because the readers of the log (`rise-log`, `-history`, `-index`) and the orderer need only
    the data types, so they link no HTTP or WebSocket client. Only the two binaries turn both on.
- **Pure:** `parse_envelope`, `write_envelope`, `block_from_rpc`, the wire types and their deserializers.
- **I/O:** `FileSource` (blocking file reads), `RpcSource` (HTTP), `run_stream_with_stats` (WebSocket,
  timers, a `tokio` channel).

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | `TxLogs`, `Block`, `SourceError`, the `BlockSource` trait |
| `src/record.rs` | The recording envelope (one block as a JSON file) and `txs_from_receipts`, shared by the file and RPC paths |
| `src/file.rs` | `FileSource`: replays `<dir>/<number>.json` |
| `src/rpc.rs` | `RpcSource` and the pure `block_from_rpc` (feature `rpc`) |
| `src/shred/mod.rs` | Declares the two copied modules, relaxes the lints for them, re-exports |
| `src/shred/wire.rs` | The shred wire format: `Shred`, `ShredTx`, `Tx`, `Receipt`, `Log`, `AccountChange` |
| `src/shred/stream.rs` | The long-lived stream client: connect, subscribe, parse, report gaps, reconnect (feature `shred`) |
| `benches/shred_parse.rs`, `benches/frames/frames.jsonl` | Parse cost of one frame, three ways, over 200 recorded mainnet frames |

`src/shred/wire.rs` and `src/shred/stream.rs` are copied from the Rust risk bot
(`riskbot/src/replica/{wire,stream}.rs` at commit `f151414`) with their imports changed and, in `stream`,
the hold of a first shred for its later copy removed. They are kept so that the two copies can still be
diffed against each other; the workspace's stricter lints are relaxed for them for that reason, and they
must not be restyled here (`src/shred/mod.rs`, module header).

## Key types and functions

- `TxLogs { tx_index, tx_hash, from, first_log_index, logs }`: one transaction's logs in emission order.
  `logs[i]` has chain log index `first_log_index + i`. `from` and `first_log_index` are zero when the source
  does not carry them, and neither is part of what the orderer compares.
- `Block { number, hash, timestamp, txs }`: every transaction of the block, ordered by `tx_index`,
  including those without logs.
- `BlockSource::block(number)`: the block, or a `SourceError`. `chain_tip(newest)` tells a source that
  reads ahead how far the chain is; it does nothing by default and nothing in this crate overrides it.
- `SourceError`: `NotYetAvailable(block)` (retrying later can succeed), `Malformed { block, reason }`,
  `Transport(String)`, `Timeout { block, seconds }`. This crate never constructs `Timeout`; the binary does
  (`crates/rise/rise-engine/src/drive.rs`, `bin/risex-indexer/src/main.rs`).
- `parse_envelope(number, json)` and `write_envelope(number, hash, timestamp, receipts)`: the recording
  format. Parsing what was written gives an equal `Block`.
- `block_from_rpc(number, receipts, header)`: builds a block from the two raw JSON-RPC results, with every
  consistency check below, without any network.
- `RpcSource::block_and_receipts(number)`: the block and the raw receipts it was built from, so that a
  caller can record them.
- `shred::run_stream_with_stats(cfg, out, stop, stats)`: runs until `stop` turns true, its sender is
  dropped, or the consumer drops `out`. It sends `StreamItem`s: `Connected`, `Shred { shred, recv, parsed }`,
  `Gap { after, next, reason }` (always before the shred that follows the discontinuity), `Disconnected`.
- `shred::StreamConfig { ws_url, state_changes: StateChanges }` (`Skip`, `Raw`, `Parsed`), `shred::StreamStats` (atomic counters: `malformed`,
  `rpc_errors`, `first_copies`, `first_copies_differing`, `connection_bytes`), `shred::GapReason`
  (`ShredIdx`, `SkippedBlock`, `Reconnect`).
- `shred::ShredTx::ok()`: true only when the receipt status is the quantity 1.

## How it works

**Sealed blocks.** `RpcSource` sends `eth_getBlockReceipts` and `eth_getBlockByNumber` together
(`tokio::join!`), because receipts of a block without logs carry neither hash nor timestamp
(`src/rpc.rs`). `block_from_rpc` then: returns `NotYetAvailable` if either result is `null`; checks the
header's number; checks every receipt's `blockHash` against the header's hash; calls `txs_from_receipts`;
checks the receipt count against the header's transaction count. `txs_from_receipts` checks that log
indexes inside one receipt are consecutive, sorts by `transactionIndex`, and checks that the indexes run
from 0 without a hole. `FileSource` reads an envelope and goes through the same `txs_from_receipts`; a
missing file is `NotYetAvailable`.

**Shreds.** One task owns the connection:

```mermaid
stateDiagram-v2
  [*] --> Connecting
  Connecting --> Subscribed: connected within 5 s, subscribe sent
  Connecting --> Backoff: failed or stalled
  Subscribed --> Subscribed: text frame (deadline moved 5 s on)
  Subscribed --> Backoff: close, error, or 5 s of silence
  Backoff --> Connecting: 250 ms, doubling to 10 s
```

The constants are `HEARTBEAT_TIMEOUT`, `BACKOFF_MIN` and `BACKOFF_MAX` in `src/shred/stream.rs`. The
backoff returns to its minimum after a connection that delivered at least one shred. For each text frame
(`Feed::on_text`, `Feed::deliver`):

1. The bytes are counted, then the frame is parsed in one pass straight to a `Shred` (or to a
   `ShredNoState` for `Skip` and `Raw`, which pass over `stateChanges` without building it; `Raw` also keeps its text as `StreamItem::Shred::storage`, a `RawStorage` that decodes one contract's words on demand).
2. A frame that is not a shred in that pass is parsed again in two passes, only to classify it: not JSON or
   a payload that is not a shred counts as `malformed`, a frame with an `error` member as `rpc_errors`, the
   subscribe acknowledgement and other frames without a payload as nothing.
3. A `(block, 0)` shred equal in key to the one delivered last is counted in `first_copies`, and in
   `first_copies_differing` when its content differs.
4. A shred with the key delivered last is dropped. Otherwise, if it is the first of a resumed connection
   the reason is `Reconnect`; else `classify` compares keys: a skipped or repeated index inside a block, or
   a new block not starting at 0, is `ShredIdx`; a block number that is not the next is `SkippedBlock`. A
   `Gap` is sent first when there is a reason, then the `Shred`.

`recv` is taken as the frame is read and `parsed` when it has become a `Shred`.

## Invariants

- **`Block.txs` has every transaction index from 0 to n-1, in order.** `src/record.rs`; test
  `skipped_transaction_index_is_malformed` (`tests/file_source.rs`).
- **A receipt's log indexes are consecutive.** `src/record.rs`; test
  `a_receipt_whose_logs_are_not_consecutive_is_malformed` (`tests/rpc_source.rs`).
- **A block built from RPC has the header's number, hash and transaction count.** `src/rpc.rs`; tests
  `header_for_another_block_is_malformed`, `receipts_from_another_block_hash_are_malformed`,
  `fewer_receipts_than_header_transactions_is_malformed`, `header_without_transactions_is_malformed`.
- **The file and RPC paths build transactions with the same code.** Both call `txs_from_receipts`
  (`src/record.rs`); the ignored test `live_block_matches_fixture` compares them on one block.
- **An envelope for another block is rejected.** `parse_envelope`; test `number_mismatch_is_malformed`.
- **Requests ask for a compressed answer.** Test `requests_ask_for_a_compressed_answer`
  (`tests/rpc_source.rs`) reads the `accept-encoding` header a local server receives.
- **A quantity is a non-negative JSON integer or a `0x` hex string, and nothing else.** `src/shred/wire.rs`;
  test `a_quantity_is_a_non_negative_integer_or_a_hex_string` (`tests/shred_wire.rs`).
- **A receipt status that is not a quantity is not a success.** Test
  `a_status_that_is_not_a_quantity_is_not_a_success`.
- **A `Gap` precedes the shred after every discontinuity, and an immediate repeat is dropped.** Unit tests
  in `src/shred/stream.rs` (`a_repeated_first_shred_is_counted_and_dropped`,
  `a_first_shred_repeated_after_shred_one_is_still_a_gap`).
- **The single pass classifies frames as the two passes did,** except positional `params`, which it takes
  as a shred. Unit test `frames_are_classified_as_before_the_single_pass`.

## Decisions

- **One `Block` shape for every source,** so consumers never see where a block came from (`src/lib.rs`).
- **The envelope keeps receipts exactly as the RPC returned them, with number, hash and timestamp beside
  them,** because a block whose transactions emitted no logs carries those nowhere in its receipts
  (`src/record.rs`, module header).
- **Two requests per block, checked against each other.** They are separate round trips; a reorganisation
  between them would pair one block's receipts with another's header, and contiguous indexes do not catch a
  response cut short at the end (`src/rpc.rs`, comments).
- **The HTTP client asks for gzip.** `reqwest` is named in `Cargo.toml` only to turn it on. A block's
  receipts are megabytes of JSON at peak. [`2026-11-hardening.md`](../../../docs/audit/2026-11-hardening.md),
  section 6, records the run that stalled without it and twenty blocks fetched in 152 s before and 19 s
  after.
- **`FileSource` reads with blocking calls on purpose:** it exists for tests and offline scans, never the
  live path (`src/file.rs`).
- **The shred code is a diffable copy, not a rewrite** (`src/shred/mod.rs`). Why a copy rather than a
  shared crate is not recorded.
- **A frame is parsed in one pass, and `stateChanges` can be skipped.**
  [`2026-11-first-shred-and-queue.md`](../../../docs/audit/2026-11-first-shred-and-queue.md), section 2: 13.7
  to 7.7 µs per frame for the single pass (rule R1), and 3.4 µs without state changes (R2), which are
  50.5 % of the recorded bytes. `bin/risex-indexer/src/main.rs` sets `StateChanges::Skip`, and `Raw` for a `run` that has `--layout` and `--roots` (the text is copied once per shred: 1.4 % over `Skip` in `shred_parse`).
- **A block's first shred is delivered at once.** The same document (rule R4) measured that the hold for a
  later copy replaced nothing; the hold is no longer in this copy of `stream.rs`.
- **Not done:** a visitor for quantities in `wire.rs` (measured, no gain, not committed) and a digest in
  place of the clone of each block's first shred ([`2026-11-refactor.md`](../../../docs/audit/2026-11-refactor.md),
  fixes 5.4a and 5.4b, and section 7).

## Failure modes

| What | How it shows | What the caller does |
|---|---|---|
| The node does not have the block yet; a recording file is missing | `SourceError::NotYetAvailable` | Waits and asks again (`crates/rise/rise-engine/src/drive/fetch.rs`, `ahead.rs`) |
| A response that does not parse, is for another block, is cut short, or mixes two blocks | `SourceError::Malformed` with the reason and field | The crate does not retry; the caller decides |
| The HTTP request fails; a file cannot be read for another reason | `SourceError::Transport` | The same |
| The connection fails, closes, errors, stalls on connect or is silent for 5 s | `StreamItem::Disconnected { bytes, seconds, reason }`, then `Connected` after the backoff; the reason has no credentials of the URL | `drive.rs` logs it at `warn` and goes on |
| Shreds were missed | `StreamItem::Gap` before the next shred | `drive.rs` calls `Orderer::on_gap` |
| A frame is not a shred | `StreamStats::malformed` or `rpc_errors`; nothing is sent | Reads the counters |
| The consumer is slow | The task waits on `out.send`, so `recv` of later shreds is taken late | Sizes the channel generously (`stream.rs`, doc of `run_stream_with_stats`) |
| The consumer drops `out`, or `stop` turns true | The task ends | — |

## Tests and proofs

- `tests/file_source.rs`: the fixture block (`fixtures/26708390.json`: 39 transactions, 294 logs, 16
  without logs), a missing file, an empty block, the envelope round trip, a removed receipt.
- `tests/rpc_source.rs`: `block_from_rpc` against the fixture and each consistency check; the sender and
  first log index; the gzip request header; one ignored network test against the archive RPC.
- `tests/shred_wire.rs`: quantities in both forms, defaults for missing lists, failed and odd statuses.
- Unit tests in `src/shred/stream.rs`: copies of a first shred, frame classification, skipped state
  changes, the two timestamps and the byte count. `record_frames` (ignored) records the bench input.
- `benches/shred_parse.rs`: `two_pass`, `one_pass`, `one_pass_no_state`, each the time for all 200 frames.
- Audit documents: [`2026-11-first-shred-and-queue.md`](../../../docs/audit/2026-11-first-shred-and-queue.md)
  (the parse and the first shred), [`2026-11-hardening.md`](../../../docs/audit/2026-11-hardening.md) (gzip),
  [`2026-11-live-ordering.md`](../../../docs/audit/2026-11-live-ordering.md) (shred logs equal receipt logs in
  1,194 blocks; no gap, reconnect or malformed frame in those runs),
  [`2026-11-build-and-profile.md`](../../../docs/audit/2026-11-build-and-profile.md) (where parse time goes).
- `tests/damaged.rs`: the envelope and the three readings of a shred frame on arbitrary and damaged bytes; the readings agree on what they all read. [`2026-11-types-and-proofs.md`](../../../docs/audit/2026-11-types-and-proofs.md).

## Known limits

There is no `shortcut:` or `Diverges:` comment in this crate.

- **A reorganisation is seen only with a source that knows the parent hash:** `Block::parent_hash` is `Some` from `RpcSource` and `None` from the event log and recordings (`crates/rise/rise-engine/src/sealed.rs` compares it).
  (`2026-11-live-ordering.md`, section 5).
- **The gap and reconnect paths were not seen on mainnet** in the recorded runs; they rest on the unit
  tests here and on the orderer's tests (`2026-11-live-ordering.md`, section 5).
- **The shred stream is not compressed;** a consumer needed about 3.5 MB/s inbound at the activity of
  `2026-11-hardening.md`, section 6.
- **`RpcSource` has no timeout and no retry.** Both are the caller's.
- **`parse_envelope` goes through a `serde_json::Value`,** which was 77 % of the sampled CPU time of the
  offline replay (`2026-11-build-and-profile.md`, section 5).
- **With `Skip` or `Raw`, a shred whose `stateChanges` is not well formed is delivered,** not counted
  malformed (`src/shred/stream.rs`, doc of `StreamConfig`).
- **Positional `params` is accepted as a shred** though the node does not send it (`stream.rs`, `Frame`).
- **Shred transactions carry no log index,** and a sender only when the stream gives one, so `TxLogs` built
  from them has zeros there (`src/lib.rs`).
