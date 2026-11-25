# risex-audit: design

`risex-audit` holds every check of the indexer against the chain: it imports state from raw storage, traces
single transactions, replays recorded windows, compares snapshots and views, checks the Solidity citations,
and inspects the event log, the history and the index store. Each command prints a report and exits 1 when
its check did not pass. It deliberately is not part of the service: `src/lib.rs` says it "calls the node's
trace API and must never be linked into the indexer", and the indexer does not depend on it. It follows
nothing live, repairs nothing, and never fills in a value it could not read.

## Boundaries

**Crates joined** (`Cargo.toml`): `risex-abi`, `risex-config`, `rise-source` (`rpc`, `shred`),
`risex-state`, `risex-views`, `rise-store`, `rise-log`, `rise-history`, `risex-index`, and
`risex-dapp` (`write_jsonl`, `ErrorRow`, `InexactRow`, `Risex`, `Exact`). It does not link `risex-indexer`. The allocator is mimalloc (`src/main.rs`).

**Network.** One JSON-RPC endpoint (`--rpc`) that serves historical state and, where a command traces,
`debug_traceTransaction` (`ctx.rs::ChainArgs`):

| Call | Used by | Source |
|---|---|---|
| `eth_call` with the 26-byte slot reader as a code override, 50,000 slots a call, 16 calls in flight (falls back to the next row) | `bootstrap`, `replay` | `risex-import`, `reader.rs` |
| `eth_getStorageAt` at one block number, batches of 100, 32 batches in flight | `bootstrap --http-batches`, the fallback | `risex-import`, `import.rs::RpcStorage` |
| `debug_traceTransaction`: `prestateTracer` (pre-state), the same with `diffMode` (writes), a struct-log trace without memory | `collect`, `verify`, `replay` | `collect.rs::fetch`, `verify.rs::fetch_states` |
| `eth_getTransactionReceipt`, `eth_getBlockByNumber` | `collect`, `verify`, `bootstrap` (header) | `collect.rs`, `verify.rs::fetch` |
| `eth_call` at a block number, alone or through Multicall3 `aggregate3` (250 calls a request, 16 in flight) | `replay`, `views` | `chain.rs`, `views.rs` |

`mirror` uses no network: it runs `git show` in a contracts checkout. `shadow`, `diff-snapshots`, `log`,
`history` and `index` read local files only.

**Files read:** `--config`, `--roots` (`audit/roots.toml`), `--layout` (`audit/layout/layout.json`),
`audit/mirror.lock`, recorded blocks (`<number>.json`), snapshots, an event log directory, a relayers file.
**Written:** what `--out`, `--out-snapshot` or `--log` names; the lock (`mirror --write`); anchors (`history`).

**Threads.** One multi-thread tokio runtime (`#[tokio::main]`). `RpcStorage::words` is a synchronous trait
method that blocks its thread with `block_in_place`, so it needs that runtime (`import.rs`). No command
starts a thread of its own; `mirror` starts `git` processes.

## Commands

A command that returns an error ends with Rust's failure code 1; the last column says when a command that
ran to its end exits 1 (`main.rs`). The chain commands share `--config --roots --layout --rpc`.

| Command | What it does | Prints, and when it exits 1 |
|---|---|---|
| `collect --dir D --from N --to N [--per-class 3] [--tx H]... --out F` | Samples transactions by event class; one row per storage slot each wrote. | One summary line. Never. |
| `verify [--tx H]... [--from-rows F] --out F` | Runs the reducer over single transactions and compares with the storage each wrote. | One summary line; verdicts as JSON lines. A mismatch, an error or an uncovered write. |
| `bootstrap --block N [--relayers F] [--http-batches] --out F` | Imports the whole state from storage at one block; writes a snapshot. | JSON `ImportReport`. A book failed to import. |
| `shreds record --ws U --seconds N --out D` | Writes the shred stream's text frames in arrival order. | JSON counts and the first whole block. |
| `shreds check ... --frames D --out D [--patch] [--out-snapshot F [--out-hash H]]` | Applies recorded shreds to a snapshot and compares the fields their events name with the words each shred lists. | JSON `CheckReport`, `diff.jsonl`. A word differs, or a changed field is not listed. |
| `drop-books --snapshot F --largest N --out F` | A snapshot without the books of the N markets with the most open interest. | The market ids. |
| `whois --snapshot F [--market M] USER...` | The account of each user id, and its gaps in M. | JSON. |
| `diff-snapshots LEFT RIGHT [--inexact F] --out F` | Compares two snapshots of one block field by field. | JSON summary; differences as JSON lines. Anything differs. |
| `shadow --snapshot F (--dir D \| --log D) --from N --to N --out-snapshot F --out D` | Applies recorded blocks to a snapshot, with no network. | JSON `ShadowReport`. A reducer error. |
| `replay --dir D --from N --to N --market M... --out D` | Replays a window against the book mirror, the oracle, the gaps and the margin. | Totals as text; nine JSON-lines files. Anything differs, or a listed book was not held to the end. |
| `views --config F --snapshot F --rpc U --out D [--block N]` | Compares local views with the contract's views. | JSON `ViewsReport`. A number differs, one was skipped as unknown, a swept account has no address, or nothing was compared. |
| `mirror --contracts D [--rev R] [--write] [--root .]` | Checks the `@sol` citations against a contracts checkout. | One row per finding. At the pin: a citation does not hold. Elsewhere: an item changed or is gone. |
| `log pack`, `log stat` | Packs recorded blocks into a log; reports what a log holds. | JSON. Never. |
| `history anchor`, `snapshots [--every 3600]`, `state-at --block N [--tx I]`, `status` | Keeps an anchor, fills history snapshots, writes the state at a block, reports coverage. | JSON. Never. |
| `index stat`, `account`, `tx`, `check [--accounts 200] [--hashes 2000] [--misses 100] [--seed 1]` | Reads the index store; `check` compares it with a scan of the log. | JSON. `check`: any difference. |

## Modules

| File | Responsibility |
|---|---|
| `src/main.rs` | The clap surface and the pass/fail exit. |
| `src/lib.rs` | The module list and the rule that this crate is verification tooling only. |
| `src/ctx.rs` | `ChainArgs`, `VerifyCtx`; re-exports the storage namespace names and signed-member decoding from `risex-import`. |
| `src/chain.rs` | `eth_call` at a block (`view`, `view_or_revert`); re-exports `retry` from `risex-import`. |
| `src/trace.rs` | `Preimages`: hash inputs rebuilt from the `MSTORE` steps of a trace, each checked against its hash. |
| `src/resolve.rs` | `resolve`: a written slot unwound to its ERC-7201 root; re-exports `risex-layout`'s `Roots` and path types. |
| (`risex-layout`) | `layout`, `locate`, `decode`, `roots`, `fields`: naming a slot, the forward walk from a field to its slot, the decoders of the stored structs, and `Slots`. `lib.rs` re-exports `layout`, `locate` and `decode` under their old paths. |
| `src/shreds/` | `mod.rs` (the command), `recording.rs` and `checking.rs`: `shreds record` and `shreds check`: raw frames in arrival order, and the reducer (with `--patch`, the indexer's settling too) over them against the words each shred lists. |
| `src/dropbooks.rs` | `drop-books`: a snapshot without the books of the busiest markets, to make marks on purpose. |
| `src/whois.rs` | `whois`: the accounts of user ids, and their gaps in a market, from a snapshot. |
| `src/collect.rs` | The `collect` command, `SlotRow`, `class_of`, `PrestateDiff`. |
| `src/verify.rs` | `verify_tx`, the `verify` command, `Carried`, the in-scope rule for written slots. |
| `src/verify/seed.rs` | `Entities` (what a transaction's events name) and `Seeder` (the state seeded from a pre-state, one `Check` per field). |
| `src/verify/limits.rs` | The manager's limits: its balance of each token a transaction moves (read from the token's own storage), the keeper's policy and the global bucket a sync configures; fixtures `limits_sync`, `token_deposit`, `token_withdrawal`. |
| (`risex-import`) | `import` (`Storage`, `RpcStorage`, `MapStorage`; `import_book`, `import_oracle`, `import_gaps`), `state` (`import_state`, `ImportReport`, `Patient`) and `ns`. `lib.rs` re-exports `import` under its old path. |
| `src/bootstrap.rs` | The `bootstrap` command; re-exports `BootstrapCtx`, `ImportReport` and `import_state`. |
| `src/diff.rs` | `diff_books`, `diff_gaps`, `diff_oracle`. |
| `src/statediff.rs` | `diff_states` and the `diff-snapshots` command. |
| `src/shadow.rs` | The `shadow` command. |
| `src/replay.rs` | The `replay` command: carried books, oracle and gaps; projection, marks and margin against views. |
| `src/replay/rows.rs` | The replay's row types and `ReplayTotals`. |
| `src/replay/projection.rs` | The projection comparison and the book-event helpers. |
| `src/replay/margin.rs` | The margin comparison and the storage reads under it. |
| `src/views.rs` | The `views` command, the report, the multicall; `compare_account` and `compare_market` are in `views/compare.rs`. |
| `src/views/compare.rs` | The pure half of `views`: the chain's answer types and the comparison of an account and of a market. |
| `src/mirror.rs` | The `mirror` command: citations, extraction, fingerprints, the lock. |
| `src/log.rs`, `src/history.rs`, `src/index.rs` | The `log`, `history` and `index` command groups; `index` is split into `src/index/{stat,account,tx,check}.rs`. |

## How it works

**Shared machinery.** Two walks over one layout. Backward (`collect`): a trace gives hash preimages
(`trace.rs`), a written slot is unwound to a namespace root (`resolve.rs`), and the path is named
(`layout.rs`). Forward (`verify`, `bootstrap`, `replay`): `locate` turns a namespace and a path into a slot
and a byte range, and `decode.rs` turns words into reducer types. Importers read through the `Storage` trait.

**`collect`** reads, per sampled transaction, the storage diff and an opcode trace. Samples are the first
`--per-class` transactions of each event class in the recorded range, plus any `--tx`; all traces are
gathered before attribution, since preimages of one transaction resolve slots of another. It compares nothing:
each written slot of a tracked contract becomes a `SlotRow`. A row with no `path` means a hash input was
never seen; with no `field`, the path has no layout. The rows are the evidence of
[event-completeness](../../docs/audit/2026-11-event-completeness.md) and feed `verify --from-rows`.

**`verify`** reads a transaction's receipt, its block's timestamp, its pre-state and its diff.
`Entities::collect` lists what its events name; `seed` builds a state with exactly those entities from the
pre-state; the events are applied in log order; every seeded field is compared with what the transaction
left in storage (`word_after`). A *mismatch* is a formula, or the seeding, that disagrees with the contract.
An *error* is a reducer error or a required slot the transaction never touched. An *uncovered* write is a
slot of state the reducer holds (`in_scope`) that no check covers; it needs the rows of `collect`. Positions
the reducer reports *inexact* are listed and the fields they spoil (`Scope::spoiled_by`) are left out
([reducer-verification](../../docs/audit/2026-11-reducer-verification.md)).

**`bootstrap`** reads every field of `State` from storage at one block, in the order of `import_state`: the
registry, the markets with funding and the book's grid, positions and gaps, balances, fee tiers, the oracle,
then each book ([bootstrap-fields](../../docs/audit/bootstrap-fields.md)). It compares only internally: a
book whose grid is not the market config's, or whose import meets what the mirror does not port (a legacy
entry, the sentinel claimed counter, a `dirtyLevelCount` that does not match), leaves the market without a
book, is listed in `books_failed` and makes the exit code 1. A node failure is an error, not a failed book.

**`shadow` and `diff-snapshots`.** `shadow` reads no chain: it applies recorded blocks, or the blocks of an
event log, to one state carried from a snapshot of block `from - 1`, records reducer errors and inexact
reports, continues, and writes the end state. `diff-snapshots` compares that state (left) with a fresh
import at the same block (right) by area: registry, market, position, balance, fee, book, gaps, oracle. With
`--inexact` it excludes what each report spoils and counts it. A difference means the reducer did not carry
the state the chain holds ([bootstrap-shadow](../../docs/audit/2026-11-bootstrap-shadow.md)).

**`replay`** imports, at the block before the window, the books and gaps of the listed markets and the
oracle of every market. Each recorded transaction is applied in order with its block's timestamp; books,
oracle and gaps are carried (`Carried`); a transaction is traced, and verified as in `verify`, when it names
settled state or rests an order in a listed market
([queue-verification](../../docs/audit/2026-11-queue-verification.md),
[mark-margin-verification](../../docs/audit/2026-11-mark-margin-verification.md)).

| Compared | With | A difference means |
|---|---|---|
| Each event against the mirror's prediction | the carried book | the book is dropped and listed in `book-errors.jsonl` |
| `OracleData` mark and index | the mirrored oracle at that log | a wrong mark (`mark-errors.jsonl`); the other events are still applied |
| A carried gap | the transaction's pre-state | the mirror drifted before that transaction |
| Books, gaps, oracle at the end | a second import | `book-diff.jsonl`, `gaps-diff.jsonl`, `oracle-diff.jsonl` |
| Projected chunks and position, at both ends | `getProjectedFillChunksV2`, `getPosition` | `projection.jsonl` |
| Every market's prices at the end | `getPerpsPrices`; a revert must match "no mark" | `marks.jsonl` |
| Margin numbers of up to 200 accounts | seven margin views | `margin.jsonl` |

**`views`** loads a snapshot, sets its block time to the header's timestamp, runs `sweep` and adds every
registered account the sweep did not find. At the snapshot's block it reads six views per account, then
`getCrossMarginBalance`, and seven per market. A number the local view does not know is not compared and the
account is counted by its reason; a number it knows where the chain reverts is a difference; a call that
fails inside a batch is asked again alone before it counts as a revert. `--block` is the control: views of
another block must differ ([views-verification](../../docs/audit/2026-11-views-verification.md)).

**`mirror`** reads every `@sol` line under `crates/risex/risex-state/src` and `crates/risex/risex-views/src`, extracts
the Solidity item declared at the cited line, and fingerprints it (16 hex digits of the Keccak-256 of the
text without comments, whitespace collapsed). At the pinned commit every citation must extract and equal
`audit/mirror.lock`, and the lock may hold nothing uncited (`bad`, `unlocked`, `stale`). At another revision
each locked item is `moved` (not a failure), `changed` or `missing`, with the Rust item to read again
([contract-mirror](../../docs/audit/2026-11-contract-mirror.md)).

**`log`, `history`, `index`.** `log pack` writes recorded blocks through the `OpenSegment` the live writer
uses; `log stat` reads every block, which verifies every sealed segment's checksum. `history` wraps
`rise-history`. `index check` scans the covered ranges without the builder, compares the tables `acct`,
`addr`, `pend`, `txh` and `kind` entry by entry, and samples the queries (accounts, hashes, event kinds).

## Invariants

1. Every read of an import is at the one block its `Storage` is bound to (`import.rs::RpcStorage`).
2. What cannot be read is left absent, never filled in: a failed book leaves the market without one
   (`bootstrap.rs`; `tests/bootstrap.rs::market_with_a_failing_book_is_imported_without_one`).
3. The verifier and the bootstrap decode a stored struct through one decoder
   (`decode.rs`; `verify.rs::tests::seeder_and_import_decode_a_position_identically`).
4. A preimage is kept only if its rebuilt bytes hash to the result the trace shows, and two namespaces with
   one root are rejected (`trace.rs`, `resolve.rs`; `tests/trace.rs::stale_memory_is_discarded_not_trusted`,
   `tests/resolve.rs::duplicate_root_is_rejected`).
5. A slot the reducer needs that is missing from the pre-state is an error, not a zero
   (`verify/seed.rs`; `tests/verify.rs::a_slot_missing_from_the_pre_state_is_an_error_not_a_zero`).
6. Every written in-scope slot belongs to a check or is reported
   (`verify.rs`; `tests/verify.rs::an_in_scope_write_no_event_names_is_reported`).
7. A transaction not applied in full drops the books it names
   (`verify.rs`; `tests/verify.rs::a_transaction_that_is_not_fully_applied_drops_the_books_it_names`).
8. `diff-snapshots` compares only snapshots of one chain, block and hash, and `shadow` only starts from a
   snapshot of `from - 1` (`statediff.rs::run`; `tests/shadow.rs::shadow_refuses_a_snapshot_at_the_wrong_block`).
9. An inexact report excludes only what it spoils
   (`statediff.rs`; `tests/statediff.rs::inexact_exclusion_does_not_hide_another_user`).
10. `replay` fails when a listed book was not held to the end, and `views` when nothing was compared
    (`replay.rs::ReplayTotals::failed`; `tests/views.rs::views_fails_when_nothing_was_compared`).
11. `mirror --write` locks the pinned revision only, and nothing if a citation fails (`mirror.rs::run`).

## Decisions

- **The import reads raw storage, not views.** Raw reads cover every field and "one path for everything is
  also simpler than mixing views and slots"; `getPosition` returns the projected position, not the stored
  one (bootstrap-fields). Not done: an import through `eth_call`.
- **A transaction is verified alone, from its own pre-state.** "No bootstrap and no local EVM are needed, and
  each transaction is an independent test" (`verify.rs` header). Drift over many transactions is left to
  `replay` and `shadow` (reducer-verification §5).
- **Hash inputs are rebuilt from `MSTORE` steps**, because the node cannot return memory for a whole trace;
  each candidate is checked against its hash (`trace.rs` header).
- **Positions are enumerated by the second position word**, since leverage and margin mode outlive a flat
  position, and through the active-market bitmaps where that word is zero (`bootstrap.rs`). The assumption
  was checked for every pair at one block ([hardening §5](../../docs/audit/2026-11-hardening.md)).
- **Levels are found through the orders of users' slot bitmaps, not the level bitmaps**, because a level with
  no open depth has its bit cleared while it still holds pending segments; `dirtyLevelCount` is the check
  (bootstrap-fields, `import.rs`).
- **32 batches in flight**, since the node answers a batch in about two seconds whatever the load (measured
  at 8, 32 and 64, `import.rs`); **a failed read is retried for up to an hour**, because an import is over a
  million slots and the archive node has stretches where it answers nothing (`bootstrap.rs::Patient`).
- **`shadow` records a reducer error and continues**: stopping is the production policy, and "a verification
  run has to see everything that goes wrong" (`shadow.rs` header). Likewise a failed `OracleData` checkpoint
  does not stop its transaction, "so one wrong mark is one finding" (`verify.rs`).
- **Active markets are compared as equal sets**, not as a lagging bitmap, because `getActiveMarkets` prunes
  to the markets active after projected fills (`views.rs`, views-verification §1). Depth is asked to a bound
  one percent inside the mark so that the bound cuts through the book (`views.rs`).
- **`mirror` takes the item at the cited line, not the first of that name** (overloads exist), and is run by
  hand around a contract upgrade; there is no CI job for it (contract-mirror §1).
- **Reason not recorded:** the margin sample of 200 accounts (`replay.rs::MARGIN_SAMPLE`) and the three
  retries of `chain::retry` are stated without a reason for the number.

## Failure modes

| What goes wrong | How it shows | What the operator does |
|---|---|---|
| The node does not answer a storage read | `storage read failed (n/120), retrying in 30 s` on stderr; an error after 120 tries | Wait, or run again; no snapshot is written before the import ends |
| A book cannot be imported | `books_failed` in `ImportReport`; exit 1; the snapshot is written without that book | Read the reason; the market is then reduced from fill events alone |
| The reducer disagrees with storage | `mismatching` in `verify` or `replay`, rows in the verdicts; `different` in `diff-snapshots` | A reducer defect: reproduce with `verify --tx` |
| A write no event names | `uncovered` in `verify` | The reducer misses an event, or the contract writes without one |
| A mirrored book disagrees with an event | `book-errors.jsonl`; books held below the markets listed; exit 1 | The book model does not cover that path |
| A view differs or is unknown locally | `views.jsonl`, `numbers_different`, `accounts_unknown` by reason; exit 1 | Check the block with `--block`; then the view or the state |
| A citation does not hold | `bad`, `unlocked`, `stale`; `changed` or `missing` at another revision | Read the named Rust item against the Solidity again |
| The index differs from the log | `difference_count` and the first 20 `differences`; exit 1 | Delete and rebuild the index: it is derived |

## Tests and proofs

| File under `tests/` | Proves |
|---|---|
| `trace.rs`, `resolve.rs`, `layout.rs`, `locate.rs` | Preimages, the backward walk, naming and the forward walk, on a mainnet `PlaceOrder` fixture (`common/mod.rs`). |
| `collect.rs` | One resolved row per written slot; untracked contracts give none. |
| `verify.rs` | Six mainnet fixtures (`fixtures/verify/`) verify; a wrong result, a missing slot, an uncovered write and a carried gap are each reported; the exit rule. |
| `import.rs`, `bootstrap.rs` | An import reads back every word placed through the layout; a legacy entry and a dirty-count mismatch fail; three ignored tests call the archive RPC. |
| `statediff.rs`, `shadow.rs` | Each area's difference is named; the exclusion rules; the snapshot block check; the exit rules. |
| `replay.rs` | `diff_books` against an imported book, and what `replay` carries between transactions. |
| `views.rs` | `compare_account` and `compare_market` case by case, and every way `views` fails. |
| `mirror.rs` | Extraction, fingerprints, drift, and the command's exit code. |
| `log.rs`, `history.rs`, `index.rs` | A replay from a packed log equals one from the recordings; the history commands; `check` finds a changed entry. |

`src/verify.rs` holds one unit test (invariant 3); the crate has no benchmarks. The results documents are
linked from each command above; further: [attribution](../../docs/audit/attribution.md) (`collect`'s table),
[event-log](../../docs/audit/2026-11-event-log.md), [state-engine](../../docs/audit/2026-11-state-engine.md),
[index-store](../../docs/audit/2026-11-index-store.md) (`log`, `history`, `index`).

## Known limits

`bin/risex-audit` has no `// shortcut:` comment; these are from the code and the audit documents.

- `collect` samples only transactions with a tracked event, and its evidence is that events co-occur with a
  write, not that their keys match; three slots of the reduce-only index do not resolve (event-completeness,
  Result and §4). `attribution.md` was generated by a `report` command that has been removed.
- `verify` checks each transaction alone; the uncovered-write check exists only with `--from-rows`; a fee
  tier of another protocol would be reported uncovered, since the label does not carry the protocol
  (`verify.rs::in_scope`, reducer-verification §5).
- `replay`'s evidence is 240 consecutive blocks; margin takes the projected position, the stored collateral
  and the pending profit from views; gap writes in markets without a book are not computed
  (queue-verification §7, mark-margin-verification §6).
- `bootstrap` knows relayer fee tiers only for the addresses it is given, refuses 256 or more markets, and
  trusts the archive node's historical storage (`bootstrap.rs`, bootstrap-shadow §1 and §6).
- `views` has not met pending maker chunks, a stale mark, a market without a book or an unhealthy Isolated
  position on mainnet; those rest on unit tests (views-verification §4).
- `mirror` checks that a cited item still says what it said, not that the Rust computes it, and covers the
  cited function's own text, not its callees (contract-mirror §6).
- Several functions carry a `too_many_lines` expectation; their split is deferred (`2026-11-refactor.md`).
