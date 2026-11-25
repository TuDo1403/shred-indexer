# risex-abi: design

`risex-abi` turns one EVM log (its topics and its data) into a typed event of the RISEx contracts or of the
Stork oracle, or into an error that says why it could not. It deliberately does not look at the log's
emitter: whether the address is a contract the indexer trusts is the caller's check (`src/lib.rs`, module
header), made with `risex-config`'s `Emitters`. It also holds no state, reads no file at run time and
interprets no event; what an event means is `risex-state`'s concern.

## Boundaries

- **Depends on** `alloy` (the `sol!` macro, `SolEvent`, `SolEventInterface`, the JSON ABI types),
  `serde_json`, `thiserror` and `foldhash` (`Cargo.toml`). No workspace crate at run time; `rise-source` is
  a dev-dependency only, to read the fixture block in the test and the benchmark.
- **Used by** `risex-state`, `risex-views`, `risex-index`, `risex-dapp` (tests only) and both binaries (their
  `Cargo.toml` files).
- **Features:** none.
- **Pure.** No I/O, no clock, no async. `abi/risex_events.json` is embedded at compile time, by the `sol!`
  macro and by `include_str!`. The global state is the name table `NAMES` and, for readers that show a log's fields without a generated
  type, the definition table `DEFINITIONS` behind `abi_event(topic0)`: both `LazyLock`s built on first use, the
  second only by a caller of `abi_event`.

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | The generated bindings, the hand-written Stork and ERC-20 `Transfer` events, `Event`, `DecodeError`, `decode`, `decode_raw`, `event_name`, `abi_event` |
| `abi/risex_events.json` | The ABI the bindings are generated from: one entry per distinct event signature |
| `abi/SOURCE` | The commit of the contracts repository the JSON was built from |
| `tests/decode.rs` | Decoding against one recorded mainnet block, and the three error cases |
| `benches/decode.rs` | Decode cost over the same block |

`abi/risex_events.json` is not edited by hand. `scripts/sync-abi.sh` (repository root) rebuilds it from the
forge artifacts of the contracts repository and writes `abi/SOURCE`.

## Key types and functions

- `RisexEvents` and `RisexEventsEvents`: the bindings `alloy::sol!` generates from the JSON, and the enum
  over all of its events. Each event derives `Debug`, `Default`, `PartialEq`, `Eq`.
- `ValueUpdate`: Stork's `ValueUpdate(bytes32 indexed id, uint64 timestampNs, int192 quantizedValue)`,
  declared by hand.
- `Transfer`: ERC-20's `Transfer(address indexed from, address indexed to, uint256 value)`, declared by hand: no
  contract of the repository declares it, and a collateral token's transfers to and from the collateral manager
  are the TVL the limit keeper reads. Only the shape of an ERC-20 transfer (three topics, one
  word of data) is tried: an ERC-721's is `UnknownTopic`, which allocates nothing.
- `Event`: `Risex(RisexEventsEvents)`, `Stork(ValueUpdate)` or `Transfer(Transfer)`. A name the contracts overload (the perps and
  spot `OnTakeLevel`, for example) appears as numbered variants of the generated enum.
- `decode(&Log) -> Result<Event, DecodeError>`: decodes an `alloy` log. It calls `decode_raw`.
- `decode_raw(topics, data)`: the same for a caller that holds the log in another representation and would
  otherwise copy it into a `Log` first. `risex-index/src/build.rs` and `risex-audit/src/index.rs` call it
  on logged records.
- `event_name(&B256) -> Option<&'static str>`: the name for a topic0. It is `None` exactly when `decode`
  would return `UnknownTopic`: both read the same table.
- `DecodeError`: `NoTopics`, `UnknownTopic(topic0)`, `Malformed { topic0, reason }`.

## How it works

1. At compile time `sol!` reads `abi/risex_events.json` and generates one struct per event and the
   `RisexEventsEvents` enum. The same bytes are embedded as `RISEX_EVENTS_JSON`.
2. On first use `NAMES` parses the embedded JSON into `topic0 -> name` and adds `ValueUpdate`.
3. `decode_raw` takes `topics[0]`. No topic is `NoTopics`.
4. If it is `ValueUpdate`'s signature hash, the Stork decoder runs and its result is `Event::Stork` or
   `Malformed`.
5. Otherwise the topic is looked up in `NAMES`. A miss is `Transfer`'s signature hash, decoded as `Event::Transfer`
   (after the table, so that an event of ours pays no compare for it), or `UnknownTopic`.
6. Otherwise the generated decoder runs: `Event::Risex`, or `Malformed` carrying the decoder's message.

## Invariants

- **A log never panics the decoder.** Truncated data and a missing indexed topic are `Malformed`
  (`tests/decode.rs`: `truncated_data_is_malformed_not_a_panic`,
  `missing_indexed_topic_is_malformed_not_a_panic`).
- **"Unknown event" and "known event, bad payload" are distinct.** The table is checked before the generated
  decoder is called, so the distinction does not depend on which error that decoder returns for an
  unmatched selector (`src/lib.rs`, comment in `decode_raw`; tests `unknown_topic`, `no_topics`).
- **The name table and the bindings describe the same events.** Both are built from the same embedded file;
  a parse failure of it is a build defect and panics with `expect` on first use (`src/lib.rs`, `NAMES`).
- **One entry per signature, and no two entries with one topic0.** `scripts/sync-abi.sh` keys entries by
  signature plus indexed flags and fails when one signature appears with different indexed flags.
- **Every log of the fixture block decodes**, with the per-event counts the test lists
  (`tests/decode.rs`: `every_fixture_log_decodes_with_expected_counts`).

## Decisions

- **Bindings are generated from the contracts' ABI, not written by hand.** The JSON is the union of every
  event the contracts repository declares under `src/` (`src/lib.rs` header; `scripts/sync-abi.sh` filters
  on the compilation target and keeps test and mock events out). Not done: hand-written declarations, except
  for Stork.
- **Stork's event is declared by hand** because Stork is a third-party oracle whose feed updates the RISEx
  mark price depends on, so it is not in the contracts' ABI (`src/lib.rs` header).
- **The emitter is not checked here.** The same topic0 from an unrelated contract decodes just as well, so
  the check belongs to the caller (`src/lib.rs` header).
- **`Event` is not boxed.** The large variant is the common one, and a box would cost an allocation per
  event on the hot path to save stack space in the rare Stork-only case (`src/lib.rs`, comment on `Event`).
- **The topic0 table hashes with `foldhash`,** which is already in the dependency tree through `alloy`
  (`Cargo.toml`). The change is fix 5.3a of [`2026-11-refactor.md`](../../../docs/audit/2026-11-refactor.md):
  `decode/fixture_block` went from 8.2 to 6.8 µs in an interleaved A/B.
- **`decode_raw` exists beside `decode`** so that a caller holding a log in another form does not copy it
  into a `Log` (`src/lib.rs`, doc comment).

## Failure modes

| What | How it shows | What the caller does |
|---|---|---|
| A log with no topics | `DecodeError::NoTopics` | Caller's choice; the crate neither logs nor exits |
| A topic0 that is in neither the ABI nor Stork's event | `DecodeError::UnknownTopic` | For a tracked contract this is how a contract upgrade shows, and by default it stops a run (`docs/architecture.md`, section 3.4) |
| A known topic0 whose topics or data do not fit | `DecodeError::Malformed` with the decoder's reason | The same |
| The embedded JSON does not parse | panic on the first `decode` or `event_name` | A build defect; cannot happen with a file `sol!` accepted |

## Tests and proofs

- `tests/decode.rs`: one recorded mainnet block (`fixtures/26708390.json`) decodes in full with fixed counts
  per event name; a Stork log decodes to `Event::Stork`; the three error variants; no panic on cut input.
- `benches/decode.rs`: `decode/fixture_block`, the time to decode that block's 294 logs (the count is in the
  bench's header and in `rise-source/tests/file_source.rs`).
- [`2026-11-event-completeness.md`](../../../docs/audit/2026-11-event-completeness.md): which events the
  reducer needs and what the sample of mainnet transactions did not exercise.
- [`2026-11-build-and-profile.md`](../../../docs/audit/2026-11-build-and-profile.md), section 3: decoding's
  share of the live process (`risex_abi::decode` 2.3 %).
- [`2026-11-backfill.md`](../../../docs/audit/2026-11-backfill.md), section 8: a scan of 1,000 blocks from
  before v0.1.30 with today's ABI.

## Known limits

There is no `shortcut:` or `Diverges:` comment in this crate.

- **One ABI, one contracts commit** (`abi/SOURCE`). An event added by a later contracts version is an
  `UnknownTopic` until `scripts/sync-abi.sh` is run again; `DelistedPositionSettled` is named as such a case
  in `2026-11-event-completeness.md`, section 4.
- **Older blocks are read only in part.** In blocks 9,000,000 to 9,000,999, 27.1 % of the tracked logs have
  a topic0 this ABI does not know, all from the orders manager; reading them needs the older ABI
  (`2026-11-backfill.md`, section 8).
- **Events outside `src/` are not included** unless their artifact is named in the `EXTRA` list of
  `scripts/sync-abi.sh`, which is empty.
