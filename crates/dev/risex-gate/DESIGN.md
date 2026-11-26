# risex-gate: design

The eighteen cases the speed gate counts (`docs/benchmarking.md`; the thresholds and where they come from are
in `docs/audit/2026-11-gates.md`). Wall-clock time cannot be gated on a shared runner, so each case is counted
twice, and `scripts/check-gate.sh` compares the merge base with the head:

- **Instructions**, by Valgrind through `gungraun` (`benches/instructions.rs`). Linux only; elsewhere the bench
  is an empty `main`. The runner (`gungraun-runner`, locked to the library's version) and Valgrind must be
  installed.
- **Allocations**, by a counting allocator (`src/count.rs`, `src/bin/alloc-count.rs`), on any system:
  `cargo run -p risex-gate --release --bin alloc-count` prints one JSON line per case.

## The cases

Each `run` is a whole pass over a committed input, on one thread (counts are per process); `setup` builds the
input and is not counted. "The fixture" is `fixtures/replay` (13,023 transactions); an `_extract` case runs its
plugin's `note` and `extract` a thousand rounds over the fixture's start state, after one round in `setup`.

| Case | `run` |
|---|---|
| `reduce_all` | `State::apply_tx` over every transaction, reporting off |
| `reduce_reporting` | the same with `report_touched(true)` and `take_touched_into` per transaction |
| `reduce_oracle` | only the transactions whose logs are all oracle events, on the start state |
| `parse_frames` | the frames of `rise-source/benches/frames/frames.jsonl` parsed, state changes skipped |
| `orderer` | each block's transactions as shreds, then its seal, through `Orderer` |
| `decode_block` | `risex_abi::decode` of every log of the block with the most logs |
| `monitor_replay` | `Publisher::note_tx` and `flush` into one `Shard` with the wake filter, a flush per transaction |
| `flush_widest` | `record`, `Update::Record` and `Update::Commit` for the account with the most legs |
| `sweep` | `unhealthy(&sweep(&state))` |
| `state_clone` | `State::clone` |
| `feed_write` | `monitor_replay`'s pass with every emission also written to a ring (`rise_feed::Writer`, a temporary file) |
| `feed_read` | a `Mirror` stepped from the first frame of the ring `setup` filled, to the end |
| `funding_extract` | `risex-funding`'s `note` of a snapshot and a settlement of every market, and `extract` |
| `stale_extract` | `risex-stale`'s `note` of a `ValueUpdate` of every feed a market reads, and `extract` |
| `drift_extract` | `risex-drift`'s `time` and `extract`: a record of `State::prices` for every market |
| `delist_extract` | `risex-delist`'s `note` of a transaction with no delisting in it, and `extract`: no record |
| `limits_extract` | `risex-limits`'s `extract`: the manager's TVL summed and the derived one computed, no record |
| `host_shred` | the fixture through `rise_engine::host::Host`: risk at one shard (a direct call) and the five keepers (a thread each), lossless, to the end of the run. Several threads: the allocations are not exact (`allocs_stable: false`) |

## Invariants

- **A case does the right work** (`tests/cases.rs`): `reduce_all` ends in `fixtures/replay/end.snap.zst`;
  `monitor_replay`'s shard ends with the units of the full pass over its own end state; `feed_write`'s ring, read
  back by a mirror, gives that same shard's units. A case that did the wrong work would be counted as happily.
- **`feed_write` against `monitor_replay` is the writer's cost** per pass (equal allocations: the writer
  allocates nothing); `feed_read` is the reader's.
- **An `_extract` case allocates nothing in steady state** (`tests/cases.rs` asserts 0): the bar a new plugin's
  extract meets.

## Decisions and limits

- **The event-name table is built on first look-up**; `blocks()` builds it first, so no case pays for it.
- **The gate hashes with a fixed seed** (`--cfg gate_fixed_hash`, set by `scripts/gate-run.sh`; production seeds its maps at
  random), so one build counts the same on every run and the gate compares the merge base with the head within the spreads
  of `scripts/gate-thresholds.json` (measured before the seed was fixed, so looser than needed).
- **The fixture's anchor is encoded in the iteration order of the importer's seeded maps**, and a state decoded
  from it inserts in that order into maps the gate hashes with a fixed seed. Importing the anchor again lays the
  tables out otherwise with the same entries, so a case that only looks entries up moves by a couple of percent.
- `src/count.rs` is the one `unsafe impl` here, forwarding to the system allocator. A case with no base yet is
  reported and passed.
