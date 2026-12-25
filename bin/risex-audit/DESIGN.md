# risex-audit: design

Every check of the indexer against the chain: it imports state from raw storage, traces single transactions, replays
recorded windows, compares snapshots and views, checks the Solidity citations, and inspects the event log, the history
and the index store. Each command prints a report and exits 1 when its check did not pass. It is not part of the
service: it calls the node's trace API, must never be linked into the indexer, and the indexer does not depend on it. It
follows nothing live, repairs nothing and never fills in a value it could not read. It joins the state, views, history,
index, dapp, rules, import and layout crates, and runs one multi-thread tokio runtime because `RpcStorage::words` blocks its thread.

## Commands

The chain commands share `--config --roots --layout --rpc` (one endpoint for historical state and `debug_traceTransaction`).
`mirror` uses `git show` on a contracts checkout; `shadow`, `diff-snapshots`, `log`, `history` and `index` read local files only.

| Command | What it does | Exits 1 when |
|---|---|---|
| `collect` | One row per storage slot a sampled transaction wrote (the evidence behind `verify --from-rows`) | never |
| `verify` | The reducer over single transactions, each from its own pre-state, against the storage it wrote | a mismatch, an error (an undecodable log too), an uncovered write (an unattributed changed slot too), or nothing compared |
| `bootstrap` | Imports the whole state from storage at one block and writes a snapshot | a book failed to import (no snapshot) |
| `shreds record`, `shreds check` | Records the shred stream; applies it to a snapshot (`--patch`: with the indexer's settling) against the words each shred lists | `record`: the stream closed, failed or sent no text frame for `SILENCE` before `--seconds`, no shred was recorded, or a frame `check` cannot read was written (a line that is not JSON, or a `params.result` that is not a shred; the frames are kept). `check`: a word differs, a changed field is not listed, a line of the recording is not JSON, a reducer error, a log that does not decode, an unlocated field, the run stopped early, or nothing was compared |
| `shadow`, `diff-snapshots` | Recorded blocks or a log applied to a snapshot, no network, with `risex-rules` asked (cheap rules of the accounts each transaction touched, all rules every 600 blocks and at the end; `rules.jsonl`: one row per rule and owner, where first found broken); two snapshots of one block compared by area | a reducer error or an undecodable log (`shreds check` too; one of the snapshot's eleven contracts, or with `--config` a named emitter but a token, as in the live run); `shadow`: an alarm rule is broken; anything differs |
| `replay` | Carries books, oracle and gaps over a window; events against the mirror, projection, marks and margin against the views | anything differs, a transaction has a reducer error or a missing slot, a book was dropped or a mark failed, a listed book was not held to the end, or no margin number was compared |
| `views` | The views computed from a snapshot against the contract's, six per account and seven per market | a number differs, one was skipped as unknown (a market with no book, or one that cannot be projected, included), an account has no address, or nothing was compared; a snapshot imported under another config is an error, before any comparison |
| `spot` | Every account's spot numbers in a snapshot against raw storage (locks) and the views, and each token's holdings against what is owed | a number differs or could not be computed, a token is short, or no account has spot |
| `mirror` | Every `@sol` citation of `risex-state` and `risex-views` against a contracts checkout and `audit/mirror.lock` | at the pin, a citation does not hold; elsewhere, an item changed or is gone |
| `log`, `history`, `index`, `drop-books`, `whois` | Packs and reads a log; keeps anchors and snapshots; reads the index store; edits and reads snapshots | `index check`: any difference (it reads names and registers with the builder's own code, so a bug there is not seen); `index history`: a view differs from the engine's, or nothing was compared |

## Files

| Group | Files |
|---|---|
| Shared | `chain.rs` (archive-node calls with retries), `ctx.rs` (fixed inputs, namespaces), `resolve.rs` and `trace.rs` (slot to root, hash preimages), re-exports `decode layout locate` of `risex-layout` and `import` of `risex-import` |
| `collect`, `verify` | `collect.rs`; `verify.rs` with `verify/seed.rs` (the `Seeder`) and `verify/limits.rs` |
| `shreds` | `shreds/mod.rs`, `recording.rs` (`record`), `checking.rs` (`check`), `frame.rs` (what a line is, read by both) |
| `shadow`, `diff-snapshots`, `spot` | `shadow.rs`; `statediff.rs`, `statediff_spot.rs`, `diff.rs` (gaps, oracle, book differences); `spot.rs` |
| `replay`, `views` | `replay.rs` with `replay/rows.rs`, `projection.rs`, `margin.rs`; `views.rs` with `views/compare.rs` |
| `bootstrap`, `whois`, `drop-books`, `mirror`, `log`, `history` | `bootstrap.rs`, `whois.rs`, `dropbooks.rs`, `mirror.rs`, `log.rs`, `history.rs` |
| `index` | `index.rs` with `index/stat.rs`, `account.rs`, `tx.rs`, `check.rs`, `history.rs` |

## How it works

- **Two walks over one layout.** Backward (`collect`): hash preimages are rebuilt from `MSTORE` steps (each checked against its
  hash) and a written slot is unwound to a namespace root. Forward (`verify`, `bootstrap`, `replay`): `locate` turns a path
  into a slot and `decode` words into reducer types, one decoder for the verifier, the import and `replay`.
- **`verify`**: `Entities` lists what a transaction's events name, `Seeder` builds a state with exactly those from its
  pre-state, the events are applied, and every seeded field is compared with `word_after`. A slot the reducer needs that the
  pre-state lacks is an error, not a zero; a written in-scope slot no check covers is *uncovered*. Perps only, as `shreds check`.
- **`bootstrap`** reads every field of `State` (`docs/audit/bootstrap-fields.md`) and compares only internally: a book whose
  grid is not the config's, or that meets what the mirror does not port, is listed in `books_failed` and makes the exit 1.
- **`shadow`** carries a state from a snapshot of `from - 1` past reducer errors; **`diff-snapshots`** against a fresh import excludes only what an inexact report spoils.
- **`replay`** traces and verifies a transaction when it names settled state or rests an order in a listed market. **`views`**
  compares active markets as equal sets; `--block` is the control (views of another block must differ).

## Decisions and limits

- **The import reads raw storage, not views**: raw reads cover every field and one path is simpler; `getPosition` returns the
  projected position (`docs/audit/2026-11-hardening.md`, section 5).
- **A transaction is verified alone**, so no bootstrap or local EVM is needed; drift over many transactions is left to
  `replay` and `shadow`. **A failed read is retried for up to an hour** (`Patient`): an import is over a million slots.
- Evidence and what each check has not met: `docs/audit/2026-11-{contract-mirror,bootstrap-shadow,views-verification}.md`.
