# risex-index: design

A RocksDB store of lookups over the event log: an account's transactions, the candidate positions of a transaction hash,
the positions the reducer could not make exact, and each account's and market's margin inputs after each transaction (so
an account's state at a point is read, not replayed). A builder fills it from the sealed segments; everything in it is
derived and can be rebuilt. It stores no events (a position points into the log), indexes no open segment, writes no
segment, anchor or snapshot, and answers no range outside a table's coverage. One process writes (`Index::open`); any
number read through `Index::open_read_only`, a RocksDB secondary in `<log>/index/secondary-<pid>-<n>`.

## Files

| File | Responsibility |
|---|---|
| `src/lib.rs`, `src/keys.rs`, `src/names.rs` | Exports, `BUILDER_VERSION`, `Pos`; the key layout of each table; `named` (which accounts an event names, an exhaustive `match`) and `registers` (the event that gives an address its user id) |
| `src/store.rs` | `Index` (open, write, coverage, queries, drops), `Batch`, `Table`, `IndexError`, `InexactMark`, the writer's log cap |
| `src/store/reader.rs` | The reader half of `Index`: `open_read_only`, `exists`, `refresh` = `reopened` (`&self`: a service opens the new reader while others read, and locks only to swap it in) or `catch_up` (`&mut self`: in place), `Follower`, the bookkeeping directory and its `Drop`. An open replays the writer's log: 0.13 to 0.31 s for a store whose writer had stopped (medians of three, stops at 20, 30 and 45 s of a pass); 193 ms at the median and 0.68 s at the longest of 33 reopens while it ran (three passes) |
| `src/history.rs` | The history tables `hacc`, `hleg`, `hmkt`, `hblk`, `AccountHead`, `Recorder`, and their reads |
| `src/build.rs` | `build`, `build_index`, `build_index_with` (the listing a service keeps between passes, and a progress callback), `BuildReport`, the segment pass and the replay pass |

## Tables and the build

Ten column families (`TABLES`): `acct` (user, block, tx: the account's log count, capped at 255), `addr`, `txh` (8 bytes
of the hash, block, tx), `pend` (an address with no user id yet waits here), `inex` (the reason, 1 `TakerFlip`, 2
`IsolatedMakerCredit`, 3 `RestingGap`, is in the key), `cov` (per table, the builder version and the covered ranges),
and the history tables `hacc`, `hleg`, `hmkt`, `hblk`: an entity's value after a position, written only where it differs
from the last, so its value at a point is the newest entry at or before it. The history tables share `inex`'s coverage,
and each state range starts with every entity's value at its anchor (`tx = u16::MAX`), so a read takes a `since`
position and treats an older entry as another range's.

Each pass: `drop_stale` drops tables of another `BUILDER_VERSION`; `seed_from_anchor` reads the newest anchor's registry
into `addr`, once per anchor and handle (a conflicting user id is `RegistryConflict`, never a silent choice); the log is
listed once (the first pass opens it whole, then it is refreshed); `index_sealed` writes the segments `acct` lacks, one
atomic batch per part with its coverage, registrations first so pending entries move with them; `index_inexact` replays
each state range from `History::state_at(from - 1)`, writing `inex` and the history tables in batches of 1,000 blocks.
At each batch it refreshes the listing, compares its sealed segments with the last indexed and indexes any sealed
meanwhile first, so the event index never waits for a long rebuild; then `progress` is called, `stop` looked at.

## Invariants

- **The store answers for exactly what its coverage says after a kill at any moment**: entries and coverage are one
  `WriteBatch`. The checked lookups (`account_txs_in`, `inexact`) refuse a range outside coverage, never a short answer;
  the raw walks and the history reads state nothing about it, and their caller reads the coverage first.
- **The finished store is the same in any order of segments**; a second run writes nothing. Coverage of another builder
  version is not trusted; raise `BUILDER_VERSION` by hand with any change to the keys, `named`, the ABI or the reducer.
- **`inex` and the history tables are written only inside state ranges**, their coverage stopping at a stop; a number
  that does not fit its key is `Overflow`.

## Decisions and limits

- **RocksDB, not redb**: tables 4.5 times smaller; redb answered faster, and its reader could not open a file whose writer
  was killed (`docs/audit/2026-11-index-store.md`, section 1). `txh` has the position in its key, so two hashes sharing
  a prefix are two keys. A `kind` table (the blocks of an event kind) had no reader and is gone; an old store's family is dropped at open.
- **Addresses without a user id wait in `pend`**: refusing a segment until all older ones are indexed would make the
  index useless while a backfill runs newest first. Contracts, tokens, fee recipients, signers and access-manager
  members are not named (they could never resolve). A user id is never reused (`getOrRegister`, v0.1.30); the anchor
  seeding relies on it.
- `index check` finds 0 differences between four tables and a log scan (audit sec. 4); `inex` is proven on a fixture only.
- **A failure of the replay pass is a warning**; an engine error, or a damaged segment found while it indexes one sealed
  meanwhile, ends the build. A secondary keeps every file open, as it is told nothing when a compaction removes one.
- **A reader's open replays the writer's write-ahead log, capped at 64 MB**: the cap bounds the log, not the time.
