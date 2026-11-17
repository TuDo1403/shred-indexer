# risex-gate

The ten cases the speed gate counts (`docs/superpowers/specs/2026-11-17-convergence-design.md` section 6,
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
| `parse_frames` | the shred frames parsed in one pass, the state changes skipped | `crates/risex-source/benches/frames/frames.jsonl` |
| `orderer` | each block's transactions as shreds, then its seal, through `Orderer` | the fixture |
| `decode_block` | `risex_abi::decode` of every log of the block with the most logs | the fixture |
| `monitor_replay` | the fixture through `Publisher::note_tx` and `flush` into one `Shard` with the wake filter, a flush per transaction | the fixture |
| `flush_widest` | `record`, `Update::Record` and `Update::Commit` for the account with the most legs at the start | the fixture's start state |
| `sweep` | `unhealthy(&sweep(&state))` | the fixture's start state |
| `state_clone` | `State::clone` | the fixture's start state |

Two are checked against an end state known from elsewhere (`tests/cases.rs`): `reduce_all` ends in
`fixtures/replay/end.snap.zst`, and `monitor_replay`'s shard ends with the units of the full pass over its own
end state. A case that did the wrong work would otherwise be counted just as happily.

## What is not counted, and what moves

- The first look-up of an event name builds a table once per process. `blocks()` makes it before any pass, so
  that no case pays for it by running first.
- The state's maps use `foldhash::fast::RandomState`, which is seeded at random per map. A case that iterates
  one (`reduce_all`, `reduce_reporting`, `sweep`, `monitor_replay`) allocates a few more or fewer times from one run to the
  next, and executes a slightly different number of instructions. That cannot be fixed from here without
  changing the state crate, so the gate compares against a measured spread, not against equality
  (`docs/audit/2026-11-gates.md`). The other six are exact over twenty runs.
- `unsafe`: `src/count.rs` is the one `unsafe impl` in the repository, forwarding to the system allocator.
