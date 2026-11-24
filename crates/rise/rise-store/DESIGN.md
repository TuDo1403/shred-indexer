# rise-store: design

`rise-store` is the snapshot file: one reducer state (any serde type) as of the end of one block, with a header
that says which block, which chain and which reducer wrote it. It writes that file, reads it back, and refuses
a file it cannot trust. It does not know the state: the caller names the reducer with a string, and for RISEx
that string is `risex_state::reducer_version()`. It does not decide when a snapshot is taken or where it is kept, does not compress, does not
migrate a file written by another reducer, and holds no history (that is `rise-history`). The system around
it is described in [`docs/architecture.md`](../../../docs/architecture.md).

## Boundaries

- **Depends on** `bincode`, `serde`, `alloy` (`B256`, `Keccak256`) and `thiserror` (`Cargo.toml`); no other
  workspace crate.
- **Used by** `crates/rise/rise-engine` (`src/start.rs` reads the run's own snapshot; `src/sealed/snapshots.rs` and
  `src/run.rs` write), `crates/rise/rise-history` (`src/engine.rs`, `src/files.rs`: anchors and derived snapshots,
  kept compressed through `encode` and `decode`), `bin/risex-audit`, and tests and benchmarks of other crates
  that load a fixture state.
- **Pure:** `encode`, `decode`. **File I/O:** `write`, `read`, `read_compatible`. The
  module header: "File I/O and nothing else" (`src/lib.rs`).

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | Layout, `Header`, `StoreError`, the checksum, writing, the checked read |
| `src/lock.rs` | `FileLock`, the writer's lock on a data directory |
| `tests/lock.rs` | The lock |

The tests of the snapshot itself read the RISEx fixture state, so they live in `risex-state`
(`tests/snapshot.rs`, `tests/damaged.rs`).

## Key types and functions

- `Header`: `schema`, `reducer`, `chain_id`, `block`, `block_hash`, `timestamp`, `checksum`.
- `SCHEMA_VERSION` (2): the version of the file layout and of the state's encoding.
- `write(path, reducer, chain_id, block, block_hash, timestamp, &state)`: the file appears at `path` whole or
  not at all; returns the header. `encode(reducer, ...)` returns the same bytes for a caller that keeps the
  file another way. `state` is any `Serialize`.
- `read::<S>(path, reducer)` and `decode::<S>(bytes, reducer)`: accept only a file whose reducer string equals
  `reducer`; `S` is any `DeserializeOwned`.
- `read_compatible::<S>(path, reducer)`: accepts any file whose string equals `reducer` after the first `+`
  (the crate version, for RISEx, comes first); a string with no `+` is compatible with nothing. Every other
  check is the same, and the header is returned as written.
- `StoreError`: `Io`, `Encode`, `Decode`, `Schema { found }`, `Reducer { found, expected }`, `Checksum`.

## How it works

**Layout** (`encode`): 4 bytes of header length (`u32` little-endian); the `Header` in bincode (serde mode,
`bincode::config::standard()`); the `State` in the same encoding, to the end of the file.

**The header and its checksum.** `encode` encodes the body, builds the header with a zero checksum, and sets
`checksum` to the keccak of that header's encoding followed by the body bytes. The checksum so covers every
header field as well as the state.

**Writing.** `write` creates `path` + `.tmp`, writes, calls `sync_all` on the file and renames it to `path`.

**Reading and the revision check** (`decode_checked`); the first failure is returned:

1. Fewer than 4 bytes, a header length above `MAX_HEADER_LEN` (4,096; its comment says a real header is
   under 200 bytes), or fewer bytes than the length says: `Decode`.
2. The header is decoded with bincode's limit set to `MAX_HEADER_LEN`: "Nothing of the file is trusted
   before the checksum" (`read`), so a corrupt string length inside it is an error and not an allocation.
3. `schema != SCHEMA_VERSION`: `Schema`.
4. The reducer string: `read` and `decode` require it equal to the one passed; `read_compatible` compares only
   what follows the first `+` (`encoding`), which must exist (for RISEx, the contracts tag and the state
   revision). Else `Reducer`, naming both strings.
5. The checksum is taken out of the header, recomputed over the zeroed header and the body, and compared:
   `Checksum`.
6. Only now is the body decoded; bytes left after the state are `Decode`.

## Invariants

- `encode` is byte for byte the file `write` makes, and `read` of it returns the state and the header
  (`encode_is_the_file_write_puts_on_disk`, `round_trip_preserves_the_state`; these and the tests named
  below are in `risex-state`'s `tests/snapshot.rs`).
- The body is not decoded before schema, reducer string and checksum pass, in that order (`decode_checked`).
- A change to a header field or a body byte fails the checksum (`changed_header_block_fails_the_checksum`,
  `flipped_body_byte_fails_the_checksum`).
- A corrupt length cannot cause an allocation (`huge_string_length_in_the_header_is_an_error`,
  `header_length_above_the_cap_is_a_decode_error`).
- `write` leaves no other file in the directory (`write_leaves_no_partial_file`).
- The encoding of `risex_state::fixture::sample()` is pinned to `STATE_REVISION` by the keccak of its body
  (`state_encoding_is_pinned_to_the_state_revision`); `pinned_fixture_has_distinct_fields` keeps the fixture
  able to notice two fields changing places.

## Decisions

- **Another reducer's snapshot is refused, not migrated.** Why: "its state may mean something else.
  Re-bootstrap" (`StoreError::Reducer`; also `docs/architecture.md` §4). Not done: a migration.
- **`STATE_REVISION` beside the crate version, bumped by hand.** Why: the crate version "alone would not
  change between two commits" (`crates/risex/risex-state/src/lib.rs`, which also holds `reducer_version()`).
- **The reducer string is a parameter, not a type.** Why: the store is the engine's and must not know the
  dapp's state; a caller passes the string its dapp defines. Not done: a trait for the state.
- **A test pins the encoding.** Why: bincode is not self-describing, so after a field is added, removed or
  reordered an old snapshot "would still decode, into the wrong fields" (the pin test's comment). Not done: a
  self-describing format.
- **`read_compatible` beside `read`.** Why: the crate version "changes with releases that leave the encoding
  and the meaning of the state alone". `rise-history` reads anchors with it
  ([`2026-11-state-engine.md`](../../../docs/audit/2026-11-state-engine.md)); the indexer's start uses `read`.
- **Not compressed.** Why: "the mainnet state is small" (`src/lib.rs`): 4.26 MB, 2.5 MB with `zstd`, in
  [`2026-11-bootstrap-shadow.md`](../../../docs/audit/2026-11-bootstrap-shadow.md) §3. Compression is the
  caller's, around `encode` and `decode`.
- **`SCHEMA_VERSION` is 2 and the checksum is keccak.** The reason for neither is recorded;
  `schema_1_file_is_refused` shows that a schema 1 existed.

## Failure modes

| What goes wrong | How it shows | What the caller does |
|---|---|---|
| No file at the path | `Io`, `NotFound` | `start.rs`: a first start |
| Cut short, corrupt length, bytes after the state | `Decode` | `start.rs`: a warning, start without it |
| A flipped byte in header or body | `Checksum` | the same |
| Another layout or another reducer | `Schema`, `Reducer` (names both strings) | the same; history: `HistoryError::Anchor` |
| The process dies during `write` | `path` holds the old file; `path.tmp` may remain | the next `write` creates it again |
| The power fails after a `write` returned | none: the file and its directory were synced (`write_atomic`) | nothing |
| A second writer on the same files | `LockError::Held` from `FileLock::acquire`; the lock is the operating system's and goes with the process | refuse to start, or wait for the first |

## Tests and proofs

- `risex-state`'s `tests/snapshot.rs`, 17 tests: the invariants above, each refusal, and `read_compatible` accepting another
  crate version and refusing another state revision or contracts tag. The crate has no benchmarks; a unit test of its own
  (`read_compatible_needs_a_plus_in_both_strings`) covers the one rule that has no RISEx case.
- Documents: [`2026-11-bootstrap-shadow.md`](../../../docs/audit/2026-11-bootstrap-shadow.md) §3 (the format and
  its size); [`2026-11-state-engine.md`](../../../docs/audit/2026-11-state-engine.md) (anchors).
- `risex-state`'s `tests/damaged.rs`: a snapshot with one byte changed, removed or added, or cut, is never read; arbitrary bytes and a garbage body under a right checksum are errors with a bounded reservation. [`2026-11-types-and-proofs.md`](../../../docs/audit/2026-11-types-and-proofs.md).

## Known limits

- The crate has no `shortcut:` comment.
- The snapshot tests are not run from this crate: they need the RISEx fixture state.
- A change of the state's meaning that keeps its encoding is not caught by the pin test: it "still depends on
  whoever makes it" (`2026-11-bootstrap-shadow.md` §3).
- `read_compatible` on an anchor of another crate version or state revision is proven by tests only
  (`2026-11-state-engine.md` §8).
- `read` and `encode` hold the whole file in memory.
