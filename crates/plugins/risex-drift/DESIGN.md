# risex-drift: design

The book-drift alert as a plugin: `book_drift` is on for a market while its impact mid has been far from its index price
for a set number of blocks, and off once it is near again. A mid far from the index means the book is thin or one-sided,
or an oracle is off; it is worth a look, not a page, so it is a warning. Alerts go to the host's sink, which writes
`alerts.jsonl` on a transition only and keeps the gauge `shred_indexer_alert{name,subject}`.

## Boundaries

- **Depends on** `rise-plugin`, `risex-state` (`State::prices`, and `FixedPointMathLib::avg` for the mid) and `alloy`.
  Never on `rise-engine`; `scripts/check-layers.sh` enforces it.
- **`Drift: Plugin<D>`** for any `D` whose state is the RISEx `State`; not `CRITICAL`, `WANTS_TIME`. No feed ring.
- **`DriftWorker: Worker`** keeps each market's last quote, its run of blocks over the bound and whether it alerts;
  it writes no rows (`Output = ()`).
- **Does not open** a file, a thread, a socket or a clock.

| File | Responsibility |
|---|---|
| `src/extract.rs` | `Drift`, `DriftRecord`, `Quote`, the options: the pending-thread half |
| `src/consume.rs` | `DriftWorker`: the off-thread half |

## The rule

- **Options:** `drift:raise_bps=<n>,clear_bps=<m>,blocks=<k>`, each optional, defaults 100, 50 and 5. Refused, naming
  the option: a number that does not parse, a key twice or unknown, `blocks` below 1, `clear_bps` above `raise_bps`
  (a default counts: `raise_bps=40` alone is refused for `clear_bps`).
- **Mid:** `(bid + ask) / 2`, rounded down (the contract's `avg`), of the `State::prices` the block's time gives; a
  missing side is the index there already. The drift is `|mid - index|`.
- **Over:** `|mid - index| * 10,000 > raise_bps * index`, in integers. Exactly the bound is not over.
- **Raise:** at the block that makes `blocks` in a row over, when the alert is off. A block not over (at the bound,
  inside it, or with no price) ends the run.
- **Clear:** at a block with `|mid - index| * 10,000 < clear_bps * index`, when the alert is on. Exactly the bound
  does not clear. Between the bounds the alert stays as it is.
- **No price:** a block where `State::prices` is `None` (a market not seeded, a feed past its age) or the index is 0
  neither counts nor clears, and ends the run.
- **Alert:** `book_drift`, `Warn`; the subject is the market, the value the drift in whole basis points.

## Invariants

- `extract` at a block's time emits every market, whatever was touched: a feed past its age takes a market's price
  away with no event, so a market not named by a transaction can change. A flush between times extracts nothing, so
  the worker sees each block once. `extract` reads only `&State` and allocates nothing in steady state (the gate's
  `drift_extract`).
- A reset forgets the worker's inputs and keeps the alerts it has raised, since the sink holds the same set. The full
  set that follows gives each market's quote again, and at its `Commit` an alert on a market under `clear_bps` is
  over. `full_output` is the alerts still on: a market at or above `clear_bps`, or with no price, is said again and
  the sink writes nothing; the others are left out, which is how the sink writes their clear. Runs of markets not on
  start again from zero. A restart has an empty sink and an empty worker, so both are lost together: a market over the
  bound is raised after `blocks` blocks.
- It counts at the `Time` frame, after that block's records, so a replay raises what the live run did. The `Time` that
  ends a rebuild, between a `Reset` and its `Commit`, is the last block's again and is not counted.
- Over blocks 27,052,811 to 27,065,178 of the recorded log (`bin/risex-indexer/tests/drift_log.rs`, ignored, needs a
  log) every line of `alerts.jsonl` equals what a pass that reads the state at each block derives from scratch. The
  defaults give 9 raises and 8 clears over 6 markets (one is still on at the end); 10/5/3 give 785 and 763 over 47
  markets, and 2/1/1 give 19,303 and 19,252. No market lacks a price at any block of the range, so the no-price
  rule is proved by the worker's tests only.
