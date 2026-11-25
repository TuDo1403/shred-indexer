# risex-gate

The seventeen cases the speed gate counts (`docs/superpowers/specs/2026-11-17-convergence-design.md` section 6,
`docs/benchmarking.md`). Wall-clock time cannot be gated on a shared runner, so each case is counted twice:

- **Instructions**, by Valgrind through `gungraun` (`benches/instructions.rs`). Linux only; on other systems the
  bench is an empty `main`. Run it with `cargo bench -p risex-gate --bench instructions` after
  `cargo install gungraun-runner --version 0.20.0 --locked` (the runner and the library must be the same
  version) and with Valgrind installed.
- **Allocations**, by a counting allocator (`src/count.rs`, `src/bin/alloc-count.rs`). Any system:
  `cargo run -p risex-gate --release --bin alloc-count` prints one JSON line per case.

## The cases

Each `run` is a whole pass over a committed input, on one thread; the counts are per process, so a case that
starts a thread could not be gated. `setup` builds the input and is not counted.

| Case | `run` | Input |
|---|---|---|
| `reduce_all` | `State::apply_tx` over every transaction, reporting off | `fixtures/replay` (13,023 transactions) |
| `reduce_reporting` | the same with `report_touched(true)` and `take_touched_into` per transaction | the same |
| `reduce_oracle` | only the transactions whose logs are all `ValueUpdate`, `FallbackPriceUpdated`, `SetPrice` or `OracleData`, applied to the start state | the same |
| `parse_frames` | the shred frames parsed in one pass, the state changes skipped | `crates/rise/rise-source/benches/frames/frames.jsonl` |
| `orderer` | each block's transactions as shreds, then its seal, through `Orderer` | the fixture |
| `decode_block` | `risex_abi::decode` of every log of the block with the most logs | the fixture |
| `monitor_replay` | the fixture through `Publisher::note_tx` and `flush` into one `Shard` with the wake filter, a flush per transaction | the fixture |
| `flush_widest` | `record`, `Update::Record` and `Update::Commit` for the account with the most legs at the start | the fixture's start state |
| `sweep` | `unhealthy(&sweep(&state))` | the fixture's start state |
| `state_clone` | `State::clone` | the fixture's start state |
| `feed_write` | `monitor_replay`'s pass with every emission of the publisher also written to a ring (`rise_feed::Writer`, a file under the temporary directory named for the process and thread, removed when the case is dropped), a commit with one clock read as the monitor writes it | the fixture |
| `feed_read` | a `Mirror` stepped from the first frame of a ring `setup` filled with that pass to the end: the reader's decode and the shard's apply | the same |
| `funding_extract` | `risex-funding`'s `note` of a snapshot and a settlement of every market and its `extract`, a thousand rounds, after one round in `setup` that grows the buffers | the fixture's start state |
| `stale_extract` | `risex-stale`'s `note` of a `ValueUpdate` of every feed a market reads and its `extract`, a thousand rounds, after one round in `setup` | the fixture's start state |
| `drift_extract` | `risex-drift`'s `time` and `extract`, a thousand rounds, after one round in `setup`: a record of `State::prices` for every market | the fixture's start state |
| `delist_extract` | `risex-delist`'s `note` of a transaction with no delisting in it (per market, a log of the manager that is not a lock or a settlement and a lock of another contract) and its `extract`, a thousand rounds, after one round in `setup`: no record | the fixture's start state |
| `limits_extract` | `risex-limits`'s `extract`, a thousand rounds, after one round in `setup`: the manager's TVL summed and the derived one computed each round, no record | the fixture's start state |

Three are checked against an end state known from elsewhere (`tests/cases.rs`): `reduce_all` ends in
`fixtures/replay/end.snap.zst`, and `monitor_replay`'s shard ends with the units of the full pass over its own
end state, and `feed_write`'s ring, read back by a mirror, gives that same shard's units. A case that did the wrong work would otherwise be counted just as happily.

`feed_write` against `monitor_replay` is the writer's cost per pass, in allocations (equal: the writer allocates nothing; 20,323 in both) and, in CI, in instructions. `feed_read` is the reader's. Both are new cases: the gate reports them and passes them until a base has them, and `scripts/gate-thresholds.json` holds provisional entries for them (copied from `monitor_replay`).

## What is not counted, and what moves

- The first look-up of an event name builds a table once per process. `blocks()` makes it before any pass, so
  that no case pays for it by running first.
- The state's maps use `foldhash::fast::RandomState`, which is seeded at random per map. A case that iterates
  one (`reduce_all`, `reduce_reporting`, `sweep`, `monitor_replay`) allocates a few more or fewer times from one run to the
  next, and executes a slightly different number of instructions. That cannot be fixed from here without
  changing the state crate, so the gate compares against a measured spread, not against equality
  (`docs/audit/2026-11-gates.md`). The other six are exact over twenty runs.
- The fixture's anchor is encoded in the iteration order of the importer's maps, which are seeded at random, and a
  state decoded from it inserts in that order into maps whose hashing the gate fixes. Importing the anchor again (state
  revision 6 did) lays the tables out otherwise with the same entries, so a case that only looks entries up
  (`funding_extract`: +2.29 %, its code unchanged) moves by a couple of percent.
- `sweep` moves by +0.89 % instructions (no allocation) with main's restructure of a leg's fold in `risex-views`
  (`account.rs`: `fill` builds the market's row and `finish_leg` joins it), which is main's code, merged unchanged. The
  case runs the view over every account; the live loops reach it through `glue.rs` only off the shred path.
- `unsafe`: `src/count.rs` is the one `unsafe impl` in this crate, forwarding to the system allocator. (The one `unsafe` block of the repository's source that is not a forwarding allocator is `crates/rise/rise-feed/src/map.rs`.)

`funding_extract` is the bar a new plugin's extract meets: no allocation in steady state (`tests/cases.rs` asserts it is 0, for `stale_extract`, `drift_extract`, `delist_extract` and `limits_extract` too). All five are new cases: the gate reports them and passes them until a base has them.
