# risex-limits: design

The limit keeper as a plugin: it wants `CollateralLimitKeeper.sync()` sent once the collateral manager's TVL has moved
more than a set share from the TVL its withdrawal limits were derived from. Dry-run: the host's executor writes the wish
to `intents.jsonl`; nothing is signed or sent. Today's bot syncs every 3,600 blocks whatever the TVL does; this is the
rule that would send it when it matters. It follows `risex-funding`: `extract` on the pending thread, a worker that holds
what it can rebuild and raises intents.

## Boundaries

- **Depends on** `rise-plugin`, `risex-state` (`State::manager_tvl`, `limit_policy`, `global_bucket`) and `alloy`. Never
  on `rise-engine`; `scripts/check-layers.sh` enforces it.
- **`Limits: Plugin<D>`** for any `D` whose state is the RISEx `State`; not `CRITICAL`, `WANTS_TIME`. No feed ring, so its
  record needs no `Codec`. `Limits::from_options` reads `move_bps=<n>` (default 500; 1 or more, else the message names it).
- **`LimitsWorker: Worker`** keeps the two TVLs and writes no rows (`Output = ()`): only intents.
- **Does not open** a file, a thread, a socket or a clock.

| File | Responsibility |
|---|---|
| `src/extract.rs` | `Limits`, `LimitsRecord`, the option: the pending-thread half |
| `src/consume.rs` | `LimitsWorker`, `derived_key`, `moved`: the off-thread half |

## The rule

- **TVL:** the sum of the manager's balance of each collateral token at par, normalized to WAD (`CollateralLimitKeeper.
  _computeTvlInUsdc`), which the state mirrors from the token's `Transfer` logs to and from the manager.
- **Derived TVL:** what the global bucket's capacity was derived from, `capacity * 10_000 / global_cap_bps`
  (`_bucketConfig`): the keeper's policy and the bucket the last sync configured, both in the state. Unknown, and then
  nothing is wanted, while no policy is held or the bucket's config is not known (the reducer leaves it unknown after a
  configuration outside a sync, whose event does not say which bucket it is of).
- **When:** at the first `Time` whose TVL differs from the derived one by more than `move_bps` basis points of it,
  `|tvl - derived| * 10_000 > move_bps * derived`, exactly in integers: a move of exactly `move_bps` does not raise.
- **Intent:** `to` is the keeper, `data` is `sync()` (the selector alone), `deadline_block` is the block of that `Time`
  plus 600, `priority` 0.
- **Key:** `keccak256(abi.encode(uint256 derived))`. A sync gives the next derived TVL, so a new key; until then there is
  one intent. The executor drops a key in flight until its deadline; the worker raises it again after it, unsynced.

## Invariants

- The worker holds only what `full` and the frames rebuild: a reset worker is a fresh one, and `full_output` raises what is
  due at the last block (the host ends a rebuild with the last `Time`), as the executor's dedup makes safe. Nothing is
  raised before the first `Time`.
- `extract` reads only `&State` and says a record only when it differs from the last one said. In steady state it computes
  the TVL and allocates nothing.

## Decisions and limits

- **No `note`:** the TVL moves with a token's transfer, which no event of the manager accompanies when someone sends the
  token to it directly; reading the state at each flush finds every move whichever log said it.
- **The per-token buckets are not looked at:** a sync derives every bucket from one TVL, so the global bucket says what
  the rule needs, and the event of a token's bucket names no token; the mirror holds only the global bucket.
- **The share is of the derived TVL, not of the TVL,** so that the rule is the one the contract's own numbers state.
- **Derived is read at the current cap:** a `setPolicy` that changes the global cap moves `derived` without a sync, and so can raise;
  a change of the window or of a token's cap never raises.
- Over blocks 27,052,811 to 27,065,178 of a log that holds the keeper's and the token's logs
  (`bin/risex-indexer/tests/limits_log.rs`, ignored, needs one): the three `LimitsSynced` (blocks 27,056,086, 27,059,686
  and 27,063,286, an hour apart) each state the TVL the mirror holds, to the wei, and the plugin's intents equal a pass
  of the rule over every block at 500, 50, 10, 3 and 1 basis points: 0, 0, 4, 15 and 20. The TVL moves less than 5 % in
  an hour there, so at the default the plugin would have sent nothing where the bot sent three.
