# risex-funding: design

The funding keeper as a plugin: it wants `settleFundingRate(market)` sent once a market's hourly funding interval
has passed unsettled. Dry-run: the host's executor writes the wish to `intents.jsonl`; nothing is signed or sent. It
is the first plugin that raises intents, and the shape the next ones follow: `note` and `extract` on the pending
thread, a worker that holds what it can rebuild and raises effects.

## Boundaries

- **Depends on** `rise-plugin`, `risex-state` (`State::market`, `Funding::last_updated_at`), `risex-abi` (the topics of
  the events that move it) and `alloy`. Never on `rise-engine`; `scripts/check-layers.sh` enforces it.
- **`Funding: Plugin<D>`** for any `D` whose state is the RISEx `State`; not `CRITICAL` (a dead worker is reported and the
  run goes on), `WANTS_TIME`. It has no feed ring, so its record needs no `Codec`.
- **`FundingWorker: Worker`** keeps each market's cursor, and writes no rows (`Output = ()`): only intents.
- **Does not open** a file, a thread, a socket or a clock.

| File | Responsibility |
|---|---|
| `src/extract.rs` | `Funding`, `FundingRecord`: the pending-thread half |
| `src/consume.rs` | `FundingWorker`, `interval_key`, the two constants: the off-thread half |

## The rule

- **Interval:** 3,600 s, a constant of the contracts (`src/libraries/misc/LibConstant.sol:80`,
  `SETTLE_FUNDING_RATE_INTERVAL = 1 hours`), so it is one here too. The interval that the cursor
  `last_updated_at` begins ends at the contract's `nextSettleTarget`, `interval_end = (last / 3600 + 1) * 3600`
  (`LibFundingRateMath.sol:51-56`): `last + 3600` after a settlement, earlier after a market's first call or a relist.
- **When:** at the first `Time` frame whose `ts + 1 >= interval_end`, once per interval: a transaction sent after that
  block lands in a block stamped a second later at the soonest, so this is the last block the intent can be sent in
  to land in the first one that can settle. Block time is a block's timestamp, so a replay raises the same intents as
  the live run (a second short of the end raises; two do not).
- **Intent:** `to` is the funding contract, `data` is `settleFundingRate(uint16)` with the market, `deadline_block` is the
  block of that `Time` plus 600, `priority` 0.
- **Key:** `keccak256(abi.encode(uint16 market, uint32 interval_end))`, 64 bytes, a word each; a settlement gives the next
  interval a new key. The executor drops a key in flight until its deadline; the worker raises it again after it, unsettled.

## Invariants

- The worker holds only what `full` and the frames rebuild: a reset worker is a fresh one, and an intent that was dropped
  on the way is raised again by `full_output` (everything due at the last time, which the host ends a rebuild with), as
  the executor's dedup makes safe.
- `extract` reads only `&State`.
- Intents come out in ascending market order whatever order the records came in.

## Decisions and limits

- A record whose `last_updated_at` is 0 says nothing is due: the market has no cursor, or it is locked (delisted), which
  the contract refuses (`ensureMarketUnlocked`, `FundingRateV2.sol:270`). The worker drops the market until a cursor returns.
- A keeper late by two or more intervals settles up to two boundaries in one call (`LibFundingRateV2.sol:36,53`): the
  second `SettleFundingRate` has no intent of its own, since the intent was raised for the first.
- The contract's address rides in each record: the worker has no state to read it from, and a replay has no
  configuration. The plugin learns it from the state at the start's `full`, before any transaction.
- A market is marked by every event that moves its `Funding::last_updated_at`, as the reducer moves it: the funding
  contract's `SettleFundingRate`, its first `SnapshotPremiumIndex` (the cursor from unset), and the perps manager's
  `SetMarketLock` (unlocking restarts it). A snapshot comes every five seconds for each market and marks it only when
  the transaction touched the market, which the reducer does at the first one. A newly listed or relisted market
  reaches the worker without a settlement or a restart.
- Over blocks 27,052,811 to 27,065,178 of the recorded log (`bin/risex-indexer/tests/funding_log.rs`, ignored, needs
  a log) all 162 settlements have an earlier intent (the least lead 1 block, the median 3), no intent names an
  interval already settled, and block timestamps rise by exactly one second a block, which is what the second of
  anticipation relies on.
