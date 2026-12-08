# rise-plugin: design

`rise-plugin` is the seam between the engine (`crates/rise/*`) and what it runs: a dapp's reducer, and the
plugins that watch it. It holds traits and plain data only. It does no I/O, has no async and reads no clock;
`Worker::finish` is handed a `&Path` but the crate never opens it.

## Boundaries

- **Depends on** `rise-source` for `TxLogs` (features off), `alloy` primitives (`B256`, `Address`, `Bytes`),
  `serde` and `thiserror`.
- **Depended on by** `rise-order` (every `Dapp` is an `Apply`), the engine, the dapp and every plugin.
- Knows no dapp and no plugin; `scripts/check-layers.sh` enforces the direction.

## The traits

| Item | Role |
|---|---|
| `Dapp` | A reducer: `State`, `Touched`, `apply`, `begin_block`, copies for the sealed and pending sides |
| `Plugin<D>` | A step on the pending thread: `note` a transaction, `extract` records from the state at a flush |
| `Worker` | Takes `Frame`s in order off the hot path; raises `Effects`; `full_output(at)` for all it holds; `finish` at shutdown |
| `Codec` | A record that goes to the feed: `kind`, `encode` into a bounded buffer, `decode` |
| `Tap<R>` | A sink the host calls on the pending thread with every frame once, before routing: the feed's ring |
| `FullSet<D>` | What a plugin with a ring writes beside it for late readers; the sealed side calls it |
| `options`, `option` | A plugin's `key=value` options: the pairs in order, a missing `=`, an unknown key or a key given twice refused naming the plugin and what it takes |
| `Frame<R>` | `Record`, `Suspect`, `Settled`, `Reset`, `Commit`, `Time` |
| `Route` | `To(key)` for the worker that owns the key, `All` |
| `Keys` | The keys one worker owns: `owns(key)`; `worker_of` is the host's routing; `Plugin::full` builds only these |
| `Effects<O>` | `out` rows, `intents` (transactions to send), `alerts` |
| `At` | A position: block and transaction index |

## Invariants

- **Equal copies stay equal.** Applying the same transactions in the same order to equal `Dapp` values gives
  equal states; the engine's sealed/pending comparison rests on it.
- **`note` and `extract` only read the state.** Whatever is slow belongs to the `Worker`.
- **A worker sees frames in the order the pending thread produced them.** `Route::To(k)` always reaches the
  same worker for the same `k`.
- **A `Tap` never waits and never fails the run** once it is made; it is in this crate, not the engine, because a
  plugin implements it and may not depend on the engine.
- **`Codec::encode` never writes past `MAX_BYTES` and `decode` never panics.** Errors are `TooLarge` and
  `Malformed`.
- **`Touched` is collected only while `report_touched(true)`.** A copy nobody reads pays nothing.
- **`take_touched_into` replaces.** `into` holds what one transaction touched, never a sum.
- **A clone has the reporting switches off.** `copy_for(old)` takes `old`'s; `stand_in` is empty and off.
- **Routing is in `Keys`.** Worker `w` of `S` in partition `p` of `N` owns `k` iff `k % N == p && (k / N) % S == w`;
  `Route::All` records are never filtered, and `rolled_back` builds with `Keys::all()`.

## Tests

- `tests/toy.rs`: a counter dapp, a plugin and a worker driven by hand; the worker sees the records in
  order and raises the alerts; `copy_for`, `stand_in`, `take_touched_into` and `full` keep their contracts.
- `src/keys.rs`: `owns` and `worker_of` over 2 by 2 and 3 by 4 workers.
