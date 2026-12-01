# rise-store: design

The snapshot file: one reducer state (any serde type) as of the end of one block, with a header saying which
block, which chain and which reducer wrote it. It writes the file, reads it back and refuses one it cannot
trust. It does not know the state (the caller names the reducer with a string), decide when a snapshot is taken
or where it lives, compress, migrate, or hold history (`rise-history`). Pure: `encode`, `decode`, `peek_header`.
File I/O: `write`, `write_atomic`, `create_dir_all`, `sync_dir`, `read`, `read_compatible`, `FileLock`. Used by
the engine (start, sealed side), `rise-log` (the durable write), `rise-history` (anchors and derived snapshots, kept
compressed around `encode` and `decode`) and `risex-audit`.

## Files

| File | Responsibility |
|---|---|
| `src/lib.rs` | The layout, `Header`, `StoreError`, the checksum, `write`, `write_atomic`, the checked read |
| `src/lock.rs` | `FileLock`: an operating-system lock on a file, released when the process ends; `lock_snapshot` |

The snapshot's tests need the RISEx fixture state, so they live in `risex-state` (`tests/snapshot.rs`,
`tests/damaged.rs`); the crate's own cover the `+` rule, `peek_header`, the durable write and the lock.

## Layout and reading

A `u32` little-endian header length, the `Header` in bincode (`standard()`), then the state in the same
encoding to the end. `Header { schema, reducer, chain_id, block, block_hash, timestamp, checksum }`; the checksum
is the keccak of the header encoded with a zero checksum followed by the body, so it covers every field.

`decode_checked` returns the first failure of: a short file, a header length above 4,096 (a real header is under
200) or more than the file holds (`Decode`); the header decoded under that same size limit; `Schema`; `Reducer`
(naming both strings); `Checksum`; then the body, where bytes left after the state are `Decode`.

## Invariants

- **Nothing of the file is trusted before the checksum**, and the body is not decoded before schema, reducer and
  checksum pass, so a corrupt length is an error and never an allocation.
- **`encode` is byte for byte the file `write` makes.** A flipped byte in the header or the body fails the checksum.
- **A write is whole, durable or absent**: a temporary file of the writer's own name (process and count, created new and retried on a clash, since two
  containers can both be process 1) is written and synced, renamed, and the directory synced; a directory the
  write makes is synced in its parent. A write that returns an error removes its `.tmp`. A death leaves the old
  file; a `.tmp` may remain, and nothing removes it.
- **One writer per data directory**: `FileLock::acquire` never waits and is `Held` while another process has it;
  `wait` is for a lock held around one short rewrite. **One writer per snapshot path**: `lock_snapshot` takes
  `<path>.lock`, and every writer of a path the operator names takes it (the run, `bootstrap`, `drop-books`, `shadow`,
  `shreds check`, `history state-at`); two writers would not tear the file, but the older state could rename over the newer.

## Decisions and limits

- **Another reducer's snapshot is refused, not migrated**: its state may mean something else, so re-bootstrap.
  `STATE_REVISION` sits beside the crate version and is bumped by hand, since the crate version alone does not
  change between two commits.
- **The reducer string is a parameter, not a type**: the store is the engine's and must not know the dapp's state.
- **bincode is not self-describing**: after a field is added, removed or reordered an old snapshot would still
  decode, into the wrong fields, so the caller pins the state's encoding to its revision (`risex-state`).
- **`read_compatible`** accepts any file whose string equals the reader's after the first `+`: the crate version
  changes with releases that leave the encoding and the meaning alone. A string with no `+` is compatible with
  nothing. `rise-history` reads anchors with it (`docs/audit/2026-11-state-engine.md`); the engine's start uses `read`.
- **Not compressed**: the mainnet state is 4.26 MB, 2.5 MB with `zstd` (`docs/audit/2026-11-bootstrap-shadow.md`,
  section 3); compression is the caller's. `read` and `encode` hold the whole file in memory.
- **`SCHEMA_VERSION` is 2 and the checksum is keccak**; no record says why (a schema 1 existed and is refused).
