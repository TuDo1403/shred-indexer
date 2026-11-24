# risex-monitor: design

`risex-monitor` runs the liquidatable monitor around the pure parts in `risex-views`: `Monitor` owns the
`Publisher`, the runners that hold the `Shard`s (called directly, or one thread each), the bounded queues, the
overflow and recovery rules and `MonitorReport`; the consumer thread writes one JSON line per change; `Histogram`
is the latency histogram the loop and the monitor both fill. It was part of `bin/risex-indexer`; it is a library
so that the service is smaller and the monitor can be run and tested without the rest of the service. The code
moved unchanged (`docs/audit/2026-11-structure.md`). The mechanism is described in
[`bin/risex-indexer/DESIGN.md`](../../../bin/risex-indexer/DESIGN.md) (§ The monitor) and the pure half in
[`crates/risex/risex-views/DESIGN.md`](../risex-views/DESIGN.md).

## Boundaries

- **Depends on** `risex-feed`, `risex-state`, `risex-views`, `eyre`, `serde`, `serde_json` and `tracing` (`Cargo.toml`).
- **Why it is not part of `risex-views`:** it starts threads, reads a clock and opens a file, which `risex-views`
  must not (`docs/architecture.md`, layering).
- **Must not depend on** a binary, on `risex-reducer`, on `risex-order`, or on `risex-source`.
- **Used by** `bin/risex-indexer` (`options.rs`, `drive/`, `pending.rs`, `run.rs`, `sealed.rs`, `main.rs`, and the tests and the `width` bench), which re-exports, which re-exports `monitor`
  and `latency` under their old paths (`src/lib.rs`).

## Modules

| File | Responsibility |
|---|---|
| `src/monitor.rs` | `Monitor`: publisher, runners (direct or threads), queues, overflow and recovery, `MonitorReport`. |
| `src/monitor/runner.rs` | The runners: `Direct` and `Fanout`, the shard worker, the `Outbox` that delivers changes. |
| `src/monitor/feed.rs` | `Feed`: the ring's writer and its counts; one `write` per emission, a commit with one clock read. |
| `src/monitor/consumer.rs` | The consumer thread: one JSON line per change or unit, a line when the doubt changes, counts. |
| `src/trust.rs` | `Trust`: what the consumer may believe of the pending state (a doubt, a condemnation, a stand-in), one pure value. |
| `src/latency.rs` | `Histogram`: 256 fixed buckets, eight per power of two from 8 µs, and its `Summary`. |

## Invariants (carried over from `bin/risex-indexer/DESIGN.md`)

- The loop waits for neither the consumer, a shard nor the event log; a full queue or a dead thread is
  counted and recovered from, not waited on.
- The monitor's units equal a full pass (`sweep`) for any shard count, after a reset and after a rollback.
- A batch of notes never spans a block or a change of block time (`Monitor::before_tx`).
- The consumer's trust in the pending state is one value, `Trust`: a doubt lasts until the sealed side's checks pass the newest failed block in it, a run that went on past a cause is never settled and is suspect again after a rollback, and nothing is published from a stand-in. Proven by `tests/trust.rs` and `bin/risex-indexer/tests/trust_model.rs`.
- With a feed (`MonitorOptions::feed`), each emission of the publisher is written once into the ring, before it is routed: the start's stream from `Monitor::publish_start`, every later one in `Fanout::send`. The per-shard recovery (`recover`: a `Reset` and `republish` for one shard) writes nothing, so a ring is the publisher's stream and a mirror over it equals the monitor (`crates/risex/risex-monitor/tests/feed.rs`). The ring is created before any thread starts (an error is an error at start) and nothing it does afterwards fails the run. Without a feed the cost is one branch per update, and the report and status line carry no feed field.

The tests that prove them are `bin/risex-indexer/tests/monitor*.rs` and the inline tests of `runner.rs`,
`consumer.rs` and `latency.rs`, which moved with the code.
