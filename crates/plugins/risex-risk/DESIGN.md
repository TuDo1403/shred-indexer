# risex-risk: design

The liquidatable monitor as a plugin: which accounts are liquidatable, closeable out or unknown, kept current beside
the follow loop. `Risk` runs on the pending thread, `RiskWorker` off it, and the host (`rise-engine`) runs both. It
depends on `rise-plugin`, `risex-views` and `risex-state`, never on `rise-engine`, and opens no thread, file or clock.

| File | Responsibility |
|---|---|
| `src/extract.rs` | `Risk: Plugin<D>` (`CRITICAL`: a dead worker ends the run), `RiskItem`, `RiskReport`, `figures` |
| `src/consume.rs` | `RiskWorker: Worker` owning one `Shard`; `RiskOut`, one line of `--monitor-out` |
| `src/publish.rs` | `Publisher`: what the reducer touched, as the `RiskItem`s the workers are sent |
| `src/worker.rs`, `wake.rs` | `Shard`, `Change`: the records, the table, the unhealthy units; the wake filter |
| `src/risk.rs`, `codec.rs` | `RiskRecord`, `MarketTable`, `verdicts`; `RiskItem: Codec`, the ring's bytes |

## How it works

- **Record and row.** A `RiskRecord` is one account's inputs to the margin fold without the market-wide values; a
  `MarketRow` (mark, funding, maintenance factor, `has_book`) is those, once per market. `verdicts` joins them with the
  views' `join_row`, so a record and a view cannot disagree. A leg with no row, book or mark makes the Cross sum
  unknown; an Isolated leg is a unit of its own.
- **`Publisher`** is what `Risk` does with the state. `note` takes a transaction's touched lists and `extract`
  appends `RiskItem`s to the host's vector: market rows in ascending id (every market after an oracle written whole,
  the feed's markets after a feed write; at a seal only if the block's first flush did not), only if changed, adding
  every holder of a market whose shape changed; then one `Record` per user, sorted and de-duplicated. No marker, no
  shard index: the host routes by `Risk::route` and owns the doubt, the reset and the commit, and flushes before the
  time moves, a seal or a rollback. `rolled_back` publishes again what was published since the last seal.
- **`Shard`** never reads the state: it is a function of the ordered frames, so it can be a call, a thread or another
  machine. `Commit` rechecks the dirty users and, per dirty market, every holder, or with the wake filter on and a pure
  mark move only what `Wake::moved` returns; `recheck` reports a `Change` per unit that differs from the tracked one.
  A verdict that exists only between two frames of one transaction is never reported. The wake filter is only a filter
  in front of the exact check (the argument is in `wake.rs`). `rechecked`, kept only by a mirror's shard, lists the
  accounts the last commit checked with a unit not healthy now or before; `feed-watch` reads it, and folds nothing.
- **Unknown** (`NoMark`, `NoBook`, `NoGaps`, `Projection`, `Credit`) is `Verdict::Unknown` with no balance, tracked like
  an unhealthy unit. When a market loses its book, each Cross unit already reported becomes one `Unknown` change; no
  other account gets one, and `units()` lists none, so a full set taken then starts with `Bookless`. A non-full
  `Bookless` row names the set whenever it changes and is empty at the return, when every account is rechecked.
- **Doubt** is the host's: a shard keeps the first `Suspect` it is sent until `Settled`.

## Invariants

- **The workers' units equal the full pass (`sweep`) after every flush, rollback and rebuild** (`tests/monitor*.rs`
  over `tests/common`'s host in miniature; `bin/risex-indexer/tests/monitor*.rs` through the real host at 1 to 16
  workers; `monitor_log.rs` over the recorded log). A record reproduces the view; the wake filter equals the exact
  recheck (`tests/wake.rs`); a worker rebuilt equals a fresh start, and what it finds is not reported as changes.
- **The ring carries each emission once** whatever the number of workers, and not what a rebuild sends one
  (`feed_monitor.rs`); its bytes are pinned by `tests/frame.rs`. A mirror that starts at the first frame is not handed
  its opening `Reset`. A record routes by `Keys::worker_of(user, ..)`.

## Decisions and limits

- **Recheck what changed, then thresholds, in two steps**: the first holds most of the gain. The wake filter is the
  default: faster on small moves, equal to the exact recheck everywhere compared, 7 % slower only when every mark
  moves 5 % at once (`docs/audit/2026-11-liquidatable-monitor.md`, section 4).
- **A bookless market is a row, not a leg of every record**: a dropped book would be about 25,000 changes at once. Only
  `record` takes the book's running totals; the views and `sweep` keep the loop over orders as the reference.
- **Batching**: 17.8 µs a transaction against a target of 3; a batch of 32 gave 2.03 µs; live a batch holds about 1.4
  (`docs/audit/2026-11-monitor-loop-cost.md`, section 4). A flush per block would delay a verdict by up to 5 ms.
- **The slack is split equally over a unit's markets**; stale heap entries are dropped when a heap doubles from 1,024.
  `MarketTable` is a vector indexed by market id (`shortcut:` in `risk.rs`).
- A full set (`Publisher::republish`) folds on one thread (458 ms at 16 times the accounts).
