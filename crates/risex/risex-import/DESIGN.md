# risex-import: design

Reads the reducer's whole state out of the contracts' raw storage at one block, so the indexer can start from the
chain (`run --import`) and `risex-audit` can check the reducer against it, by `eth_getStorageAt` and `eth_call` with
a code override. `RpcStorage::words` blocks its thread (`block_in_place`): it needs a multi-thread runtime.
Uses `risex-config`, `risex-layout` (where each field lives, how a struct decodes) and `risex-state`.

## Files

| File | Responsibility |
|---|---|
| `src/import.rs` | `Storage` (the one trait the importer reads through), `MapStorage`, `ImportCtx`; the checked reads (`words`, `members`, `narrow`), `user_count`, `import_oracle`, `import_gaps` |
| `src/book.rs` | `book_headers`, `import_books`: every market's order book, one read per round across the markets |
| `src/spot.rs` | `import_spot`: the spot markets, their books, every balance and the fees, from a block whose release follows spot |
| `src/guard.rs` | `check_import_block`: the block's version and layout, then the proxies' implementations; run by `check_and_import_state` before the read |
| `src/rpc.rs`, `src/reader.rs` | `RpcStorage` and its `Route` (the override, or batches of 100, 32 in flight), the sizing rules, `retry`; `READER_CODE` (26 bytes, assembly in the doc), the calldata codec, `read_words` |
| `src/state.rs` | `check_and_import_state` (the guard, then `import_state`, with the context made from the config: the one call both binaries make), `import_state`, a method for each phase; `ImportReport`; `Patient`, which retries a failed read for up to an hour |

## What an import reads, and when it refuses

- **By block hash.** `run --import` and `bootstrap` give `BlockId::hash_canonical`, so every read names the block as
  EIP-1898 asks. "Not canonical" (geth) is `Untrusted` at once; "block not found" (reth, -32001, which a lagging replica
  also says) is asked again for 3 s and then is `Untrusted`, as is -32601/-32602 on a batch (no EIP-1898). `Patient`
  returns `Untrusted` at once, anything else after an hour. The import fails; it never mixes two states.
- **Only a version the layout reads** (`guard.rs`): the block's `versions.toml` entry has a reducer and names the
  layout of `audit/layout/SOURCE`, and every proxy of ours runs an implementation it lists.
- **A layout that does not match the deployment is an error naming what disagrees**, never a skip or a panic: a
  market the perps manager counts with no quote token, a collateral token the manager lists and the config lacks, a
  word too wide for its field (`narrow`), a user counter above `MAX_USERS`, a level longer than the contract
  allows, a dirty heap that disagrees with its count. More than 255 markets is refused (one active-market bitmap
  word covers ids 0 to 255), and so is what the mirror cannot port (an entry without metadata, the sentinel counter).

## The override route

`eth_call` with a state override sets the reader's code for that one call and leaves storage as it is at the block, so
`SLOAD` reads the real storage: nothing is deployed or sent, and the reader has no `SSTORE`, call or `CREATE`.

- **Sizing.** 50,000 slots a call, 16 in flight. A call is about 136 million gas (2,100 a cold `SLOAD`, calldata,
  memory), so a node that caps `eth_call` at 50 million refuses it. A JSON-RPC error is asked once more after 500 ms;
  a second refusal ends the pass and halves the size for the rest of the run, down to 1,000, and a refusal at 1,000
  turns the route to batches, with one `WARN`. The size never grows back: a rate limit that outlasts the pause shrinks
  the calls for good (a 1.36 M-slot read then goes as 850 calls, not 32). A lost connection or no answer in 60 s is
  retried and never changes the route. Under 3,200 slots a read goes by batches: one wave, one round trip, which an
  override call and its spot check (two) cannot beat.
- **A wrong answer is not used.** The reply must be exactly 32 bytes a slot (not retried: it would come again).
  After each call the first slot, the last and the first two non-zero words are read again by `eth_getStorageAt`
  and must equal. A node that runs the reader over empty storage answers zeros, which that check cannot tell from
  a chunk that is truly zero, so the first two set words of each contract ride at the end of every later call, and
  before the first call of a contract with none its EIP-1967 implementation slot is read and kept as one.
- **Needs of the node**: overrides at a historical block, bodies of about 1.6 MB, a gas cap above a call's cost.

## Decisions and limits

- **Relayer fee tiers** are keyed by address, which storage cannot list: only `BootstrapCtx::relayers` are read.
  Positions are found by the second position word of every (market, user): the import's biggest read.
- **A token's balance mapping is in no layout file**: `balance_slots` gives its slot (`[token_balances]`), and a
  token without one is refused. The manager's balance of each token it lists is the TVL the limit keeper reads
  (`manager_tvl`); the per-token buckets are not imported. Stork's values slot is a code constant.
- **Books.** `import_books` reads each round for every market at once. A market whose book fails (`books_failed`) leaves
  the rounds; a storage error fails the import, as does a spot book or a spot token not in `[spot_tokens]`.
