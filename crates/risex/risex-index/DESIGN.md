# risex-index: design

A RocksDB store of lookups over the event log: an account's transactions, the candidate positions of a transaction hash,
the positions the reducer could not make exact, and each account's margin inputs and spot amounts and each market's after each transaction (so
an account's state at a point is read, not replayed). A builder fills it from the sealed segments; everything in it is
derived and can be rebuilt. It stores no events (a position points into the log), indexes no open segment, writes no
segment, anchor or snapshot, and answers no range outside a table's coverage. One process writes (`Index::open`); any
number read through `Index::open_read_only`, a RocksDB secondary in `<log>/index/secondary-<pid>-<n>`.

## Files

| File | Responsibility |
|---|---|
| `src/lib.rs`, `src/keys.rs` | Exports, `BUILDER_VERSION`, `Pos`; the key layout of each table |
| `src/names.rs`, `src/ranges.rs` | `named`: which accounts an event names (an exhaustive `match`); `registers`: the event that gives an address its user id; `ranges.rs`: inclusive block ranges, the arithmetic on coverage: `intersect`, `merge`, `span`, `subtract`, `first_outside` |
| `src/store.rs`, `src/store/reader.rs` | `Index` (open, write, coverage, queries, drops), `Batch`, `Table`, `IndexError`, `InexactMark`, the writer's log cap; `store/reader.rs`: the reader half: `open_read_only`, `exists`, `refresh` = `reopened` (`&self`) or `catch_up` (`&mut self`), `Follower`; the module comment has an open's cost |
| `src/history.rs` | The history tables `hacc`, `hleg`, `hmkt`, `hblk`, `AccountHead`, `Recorder`, and their reads |
| `src/build.rs`, `src/build/inexact.rs`, `src/build/seed.rs` | `index_pass` (the one pass: the listing a service keeps between passes, and a progress callback), `BuildReport`, the event pass; `inexact.rs`: the inexact pass (`index_inexact`): `inex` and the history tables, inside the state ranges; `seed.rs`: the newest anchor's registry (`newest_anchor`, `anchor_registry`, `seed_from_anchor`) |

## Tables and the build

Ten column families (`TABLES`): `acct` (the account's log count, capped at 255), `addr`, `txh`, `pend` (an address with
no user id yet waits here), `inex` (the reason, 1 `TakerFlip`, 2 `IsolatedMakerCredit`, 3 `RestingGap`, is in the key),
`cov` (per table, the builder version and the covered ranges), and the history tables `hacc`, `hleg`, `hmkt`, `hblk`: an
entity's value after a position (spot is in `hacc`, so a spot fill writes no leg), written only where it differs from the last, so its value at a point is the newest
entry at or before it. The history tables share `inex`'s coverage, and each state range starts with every entity's value
at its anchor (`tx = u16::MAX`), so a read takes a `since` position and treats an older entry as another range's.

Each pass: `drop_stale` drops tables of another `BUILDER_VERSION`; `seed_from_anchor` reads the newest anchor's registry
into `addr`, once per anchor and handle; the log is listed once; `index_sealed` writes the segments `acct` lacks, one
atomic batch per part with its coverage, registrations first so pending entries move with them; `index_inexact` replays
each state range from `History::state_at_in(range, from - 1)`, writing `inex` and the history tables in batches of 1,000
blocks. At each batch it refreshes the listing and first indexes the segments sealed since the last indexed, so the
event index never waits for a long rebuild. After each range and each batch `progress` is called and `stop` looked at.

## Invariants

- **The store answers for exactly what its coverage says after a kill at any moment**: entries and coverage are one
  `WriteBatch`. The checked lookups (`account_txs_in`, `inexact`) refuse a range outside coverage, never a short answer;
  the raw walks and the history reads state nothing about it, and their caller reads the coverage first.
- **The finished store is the same in any order of segments**; a second run writes nothing. Coverage of another builder
  version is not trusted; raise `BUILDER_VERSION` by hand with any change to the keys, `named`, the ABI or the reducer.
- **`inex` and the history tables are written only inside state ranges**, their coverage stopping at a stop; a number
  that does not fit its key is `Overflow`.

## Decisions and limits

- **RocksDB, not redb**: tables 4.5 times smaller; redb answered faster, and its reader could not open a file whose
  writer was killed (`docs/audit/2026-11-index-store.md`, section 1).
- **Addresses without a user id wait in `pend`**: refusing a segment until all older ones are indexed would make the
  index useless while a backfill runs newest first. A user id is never reused (`getOrRegister`, v0.1.30); the anchor
  seeding relies on it.
- `index check` finds 0 differences between four tables and a log scan (`docs/audit/2026-11-index-store.md`, section 4);
  `inex` is proven on a fixture only, as no mainnet data has produced an inexact mark.
- **A failure of the inexact pass is a warning and is in the report** (`inexact_failed`; `anchor_failed`: a damaged
  newest anchor or anchors that cannot be listed), and the other tables go on; a range whose anchor another reducer
  wrote is set aside, no failure; a `RocksDB` or event-pass error between batches ends the build.
- **A reader's open replays the writer's write-ahead log**: the writer flushes at 64 MB, so an open replays that and the
  batch being written (68 to 128 MB measured); the cap bounds the log replayed, not the time. `reopened` takes `&self`,
  so a service opens the new reader while others read and locks only to swap it in or to `catch_up`.
