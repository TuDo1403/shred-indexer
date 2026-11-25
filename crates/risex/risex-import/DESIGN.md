# risex-import: design

`risex-import` reads the reducer's whole state out of the contracts' raw storage at one block. It was
`bin/risex-audit`'s `import.rs` and the import half of `bootstrap.rs`, and moved here so the indexer can
import a state itself (`risex-audit` already depends on `risex-indexer`, so the indexer could not link it
there). The `bootstrap` command stays in `risex-audit` and is now a thin caller.

## Boundaries

- **Depends on** `alloy` (providers, HTTP, JSON-RPC batches), `eyre`, `futures-util`, `tokio`, `tracing`,
  `url`, `serde` (the report), `risex-config` (`Emitters`), `risex-layout` (where each field lives and how a
  stored struct decodes) and `risex-state` (the state it builds).
- **Used by** `bin/risex-audit` (the `bootstrap`, `replay` and `verify` commands, which re-export
  `import`, `bootstrap::{BootstrapCtx, ImportReport, import_state}` and the namespace constants under their old
  paths) and `bin/risex-indexer` (`run --import`, `import.rs`), which also reads the relayers file through
  `state::read_relayers`.
- **Never traces.** It calls `eth_getStorageAt` and `eth_call` (with a code override) only;
  `debug_traceTransaction` stays in `risex-audit`.
- **Threads.** `RpcStorage::words` is a synchronous trait method that blocks its thread with
  `block_in_place`, so it needs a multi-thread tokio runtime.
- **Features:** none.

## Modules

| File | Responsibility |
|---|---|
| `src/import.rs` | `Storage` (the one trait the importer reads through), `MapStorage`; `import_book`, `import_oracle`, `import_gaps`; re-exports `rpc`'s items under their old paths. |
| `src/rpc.rs` | `RpcStorage` and its `Route` (`Override`, or batches of 100, 32 in flight), the sizing and fallback rules, the words remembered for later calls to be checked against, and `retry`. |
| `src/reader.rs` | The override route: `READER_CODE` (26 bytes, assembly in its doc), the calldata codec, and `read_words`: calls of 50,000 slots, 16 at a time, each retried, timed out and spot-checked. |
| `src/state.rs` | `import_state`: every field of `State` at the storage's block; `ImportReport`; `Patient`, which retries a failed read for up to an hour. |
| `src/ns.rs` | The twelve storage namespace names, `key` and `signed`. |

## Limits

- Relayer fee tiers are keyed by address and storage cannot list them: only the addresses given in
  `BootstrapCtx::relayers` are read.
- A token's balance mapping is in no layout file: `BootstrapCtx::balance_slots` gives its slot (`config/mainnet.toml`
  `[token_balances]`), and a token without one is refused. The manager's balance of it is the TVL the limit keeper
  reads (`ImportReport::manager_tvl`, summed over the tokens the manager lists: the supported set is read as Solady stores it); the
  per-token rate-limit buckets are not imported.
- Positions are found by the second position word of every (market, user): 54 markets by about 25,000 users
  is about 1.35 million reads, and about 13,500 of the import's 30,400 requests (docs/audit/2026-11-bootstrap-shadow.md).
- The batch route takes 115 to 1,308 s measured, set by how fast the archive node answers a batch, and is at
  its ceiling: 32 batches in flight is the knee (more is slower, with multi-second tails).
- The override route takes about 70 s on the archive node (paired with 224 to 240 s by batches at that hour),
  and 230 s on the public endpoint, where the batches did not finish in 540 s (docs/audit/2026-11-override-reader.md).
  About 50 s of the 70 is the 59 order books, read one market after another in dependent rounds.

## The override route

`RpcStorage` reads by default through `eth_call` with a state override: the 26 bytes of `READER_CODE` as the
code of the contract being read, the slots as calldata, the words as the return data. The override sets code
for that one call and leaves storage as it is at the block, so `SLOAD` reads the contract's real storage;
nothing is deployed and no transaction is sent. The reader has no `SSTORE`, no call and no `CREATE`.

- **Sizing.** 50,000 slots a call (a cold `SLOAD` is 2,100 gas, so about 105 million gas a call) and 16 calls in
  flight. A JSON-RPC error answer to a call halves the size for the rest of the run, down to 1,000; an error
  answer at 1,000 turns the route to `Batches` for the rest of the run, with one `WARN`. A lost connection or
  a call with no answer in 60 s is retried (`retry`), and never changes the route.
- **Small reads stay on batches.** A read of fewer than 3,200 slots (100 a batch, 32 batches in flight) is
  one wave of batches, one round trip, which an override call and its spot check (two) cannot beat. The
  import's dependent rounds and `replay`'s small reads are all of this kind.
- **A wrong answer is never used.** The reply must be exactly 32 bytes a slot. After each call the first slot,
  the last slot and the first two whose word is not zero are read again by `eth_getStorageAt` in one request
  and must equal; a mismatch fails the import, naming the contract, the slot and both words. A node that
  ignores the override runs the contract's real code on the slots as calldata and answers with something else.
  A node that runs the reader over empty storage answers zeros, which that check cannot tell from a chunk that
  is truly zero (most of the position scan is): so the first two set words of each contract, from any earlier
  read, ride at the end of every later call and must come back as they were. These failures are `Untrusted`
  errors, which `Patient` returns at once instead of retrying for an hour.
- **Needs of the node.** State overrides in `eth_call` at a historical block, request bodies of about 1.6 MB,
  and a gas cap above what a call of 50,000 reads costs, or the route shrinks its calls. `Route::Batches`
  (`bootstrap --http-batches`) needs none of these and is what the snapshots of the override route are
  compared with.
- **Tests** run no network: a fake node on `127.0.0.1` answers `eth_call` by running the reader's bytes in a
  fourteen-opcode EVM written in the test, and can ignore, reject, cap, stall or shorten its answers.
