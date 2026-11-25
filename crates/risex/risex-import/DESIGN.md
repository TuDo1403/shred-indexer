# risex-import: design

Reads the reducer's whole state out of the contracts' raw storage at one block, so the indexer can start
from the chain (`run --import`) and `risex-audit` can check the reducer against it. It only calls
`eth_getStorageAt` and `eth_call` with a code override; `debug_traceTransaction` stays in `risex-audit`.
`RpcStorage::words` blocks its thread with `block_in_place`, so it needs a multi-thread tokio runtime.

## Files

| File | Responsibility |
|---|---|
| `src/import.rs` | `Storage` (the one trait the importer reads through), `MapStorage`; `import_book`, `import_oracle`, `import_gaps` |
| `src/rpc.rs` | `RpcStorage` and its `Route` (the override, or batches of 100, 32 in flight), the sizing and fallback rules, the words kept for later checks, `retry` |
| `src/reader.rs` | The override route: `READER_CODE` (26 bytes, its assembly in the doc), the calldata codec, `read_words`: calls of 50,000 slots, 16 at a time, each retried, timed out and spot-checked |
| `src/state.rs` | `import_state`: every field of `State` at the storage's block; `ImportReport`; `Patient`, which retries a failed read for up to an hour |
| `src/ns.rs` | The storage namespace names of the contracts' structs, `key` and `signed` |

Uses `risex-config` (`Emitters`), `risex-layout` (where each field lives, how a stored struct decodes) and
`risex-state` (the state it builds).

## The override route

`eth_call` with a state override sets the reader's code for that one call and leaves storage as it is at the
block, so `SLOAD` reads the contract's real storage: nothing is deployed, no transaction is sent, and the
reader has no `SSTORE`, call or `CREATE`.

- **Sizing.** 50,000 slots a call (a cold `SLOAD` is 2,100 gas: about 105 million gas) and 16 in flight. A JSON-RPC
  error halves the size for the rest of the run, down to 1,000; an error at 1,000 turns the route to batches, with
  one `WARN`. A lost connection or no answer in 60 s is retried and never changes the route.
- **Small reads stay on batches.** Under 3,200 slots is one wave of batches, one round trip, which an override
  call and its spot check (two) cannot beat.
- **A wrong answer is never used.** The reply must be exactly 32 bytes a slot. After each call the first slot, the
  last and the first two non-zero words are read again by `eth_getStorageAt` and must equal. A node that ignores
  the override answers with something else; one that runs the reader over empty storage answers zeros, which
  that check cannot tell from a chunk that is truly zero, so the first two set words of each contract ride at the
  end of every later call and must come back as they were. These are `Untrusted` errors, which `Patient`
  returns at once instead of retrying.
- **Needs of the node**: overrides at a historical block, request bodies of about 1.6 MB, a gas cap above a call's
  cost (or the route shrinks). Batches need none, and are what the override route's snapshots are compared with.
- Tests run no network: a fake node answers `eth_call` by running the reader in a fourteen-opcode EVM written in
  the test, and can ignore, reject, cap, stall or shorten its answers.

## Decisions and limits

- **Relayer fee tiers** are keyed by address and storage cannot list them: only the addresses in
  `BootstrapCtx::relayers` are read.
- **A token's balance mapping is in no layout file**: `balance_slots` gives its slot (`[token_balances]`) and a
  token without one is refused. The manager's balance of each token it lists is the TVL the limit keeper reads
  (`ImportReport::manager_tvl`); the per-token rate-limit buckets are not imported.
- **Positions are found by the second position word of every (market, user)**: 54 markets by about 25,000 users is
  1.35 million reads, 13,500 of the import's 30,400 requests (`docs/audit/2026-11-bootstrap-shadow.md`).
- **Time.** Batches take 115 to 1,308 s, set by the archive node, 32 in flight being the knee. The override route
  takes about 70 s on the archive node and 230 s on the public endpoint, where batches did not finish in 540 s;
  about 50 s of the 70 is the 59 order books, read in dependent rounds (`docs/audit/2026-11-override-reader.md`).
- **What the mirror does not port fails the import** (an order without metadata, the sentinel claimed counter);
  what cannot be read is absent in a way the reducer reports, never filled in.
