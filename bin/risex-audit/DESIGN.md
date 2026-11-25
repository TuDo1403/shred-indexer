# risex-audit: design

Every check of the indexer against the chain: it imports state from raw storage, traces single transactions, replays
recorded windows, compares snapshots and views, checks the Solidity citations, and inspects the event log, the history
and the index store. Each command prints a report and exits 1 when its check did not pass. It is not part of the
service: it calls the node's trace API, must never be linked into the indexer, and the indexer does not depend on it. It
follows nothing live, repairs nothing and never fills in a value it could not read. It joins the state, views, history,
index, dapp, import and layout crates, and runs one multi-thread tokio runtime because `RpcStorage::words` blocks its thread.

## Commands

The chain commands share `--config --roots --layout --rpc` (one endpoint serving historical state and, where a command
traces, `debug_traceTransaction`). `mirror` uses `git show` on a contracts checkout; `shadow`, `diff-snapshots`, `log`,
`history` and `index` read local files only.

| Command | What it does | Exits 1 when |
|---|---|---|
| `collect` | One row per storage slot a sampled transaction wrote (the evidence behind `verify --from-rows`) | never |
| `verify` | The reducer over single transactions, each from its own pre-state, against the storage it wrote | a mismatch, an error or an uncovered write |
| `bootstrap` | Imports the whole state from storage at one block and writes a snapshot | a book failed to import |
| `shreds record`, `shreds check` | Records the shred stream; applies it to a snapshot (`--patch`: with the indexer's settling) against the words each shred lists | a word differs, or a changed field is not listed |
| `shadow`, `diff-snapshots` | Recorded blocks or a log applied to a snapshot, no network; two snapshots of one block compared by area | a reducer error; anything differs |
| `replay` | Carries books, oracle and gaps over a window; events against the mirror, projection, marks and margin against the views | anything differs, or a listed book was not held to the end |
| `views` | The views computed from a snapshot against the contract's, six per account and seven per market | a number differs or was skipped as unknown, or nothing was compared |
| `mirror` | Every `@sol` citation of `risex-state` and `risex-views` against a contracts checkout and `audit/mirror.lock` | at the pin, a citation does not hold; elsewhere, an item changed or is gone |
| `log`, `history`, `index`, `drop-books`, `whois` | Packs and reads a log; keeps anchors and snapshots; reads the index store; edits and reads snapshots | `index check`: any difference; `index history`: a view the tables give differs from the engine's |

## How it works

- **Two walks over one layout.** Backward (`collect`): hash preimages are rebuilt from `MSTORE` steps (the node cannot return
  memory for a whole trace; each is checked against its hash), and a written slot is unwound to a namespace root and named.
  Forward (`verify`, `bootstrap`, `replay`): `locate` turns a path into a slot and `decode` words into reducer types, one
  decoder for the verifier and the import.
- **`verify`**: `Entities` lists what a transaction's events name, `Seeder` builds a state with exactly those from its
  pre-state, the events are applied, and every seeded field is compared with `word_after`. A slot the reducer needs that the
  pre-state lacks is an error, not a zero; a written in-scope slot no check covers is *uncovered*; fields an inexact position
  spoils are left out; a transaction not applied in full drops the books it names.
- **`bootstrap`** reads every field of `State` (`docs/audit/bootstrap-fields.md`) and compares only internally: a book whose
  grid is not the config's, or that meets what the mirror does not port, is left out, listed in `books_failed` and makes the
  exit 1. A node failure is an error, not a failed book.
- **`shadow`** carries a state from a snapshot of `from - 1`, records reducer errors and goes on (a verification run must see
  everything that goes wrong); **`diff-snapshots`** against a fresh import excludes only what an inexact report spoils.
- **`replay`** traces and verifies a transaction when it names settled state or rests an order in a listed market; a failed
  `OracleData` checkpoint does not stop its transaction, so one wrong mark is one finding. **`views`** compares active markets
  as equal sets (the view prunes after projected fills); `--block` is the control (views of another block must differ).
  **`mirror --write`** locks the pinned revision only, and nothing if a citation fails.

## Decisions and limits

- **The import reads raw storage, not views**: raw reads cover every field and one path is simpler; `getPosition` returns the
  projected position. Positions are enumerated by the second position word (leverage and margin mode outlive a flat position;
  `docs/audit/2026-11-hardening.md`, section 5); levels through the orders of users' slot bitmaps, since a level with no open
  depth has its bit cleared while it holds pending segments.
- **A transaction is verified alone**, so no bootstrap or local EVM is needed; drift over many transactions is left to
  `replay` and `shadow`. **A failed read is retried for up to an hour** (`Patient`): an import is over a million slots and
  the archive node has stretches where it answers nothing.
- Evidence: `collect` shows events co-occur with a write, not that their keys match; `replay`'s is 240 consecutive blocks;
  `bootstrap` knows relayer tiers only for the addresses given and refuses 256 or more markets; `views` has not met pending
  maker chunks, a stale mark, a market without a book or an unhealthy Isolated position on mainnet; `mirror` checks a cited
  item still says what it said, not that the Rust computes it (`docs/audit/2026-11-contract-mirror.md`, section 6).
