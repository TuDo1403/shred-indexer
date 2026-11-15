# Plan 1 tail run: mainnet shreds, 2026-11-10

> The `tail` command was removed in plan 19; it is present at the git tag `pre-cleanup`. `follow` and `run` read the same stream.

Input to plan 2 (event-completeness audit). Produced by
`risex-indexer tail --config config/mainnet.toml --ws wss://rpc.risechain.com/ws --audit recordings/audit.jsonl --seconds 600`
at commit `d42525e`. The raw rows (`recordings/audit.jsonl`, 58 MB, 263,690 rows) are not committed.

## Totals

| Measure | Value |
|---|---|
| Duration | 600 s, 599 blocks |
| Shreds | 332,579 |
| Transactions | 332,579 (every shred held exactly one) |
| Decoded events from tracked contracts | 796,200 |
| Undecodable logs from tracked contracts | 0 |
| Shreds carrying storage changes | 332,579 (all) |
| Stream gaps (shred index / skipped block / reconnect) | 0 / 0 / 0 |
| Rows with an exact transaction index | 263,404 of 263,690; the other 286 are the block the run joined part-way |
| Duplicate `(block, shred_idx)` rows | 0 |

That is about 554 transactions and 1,327 tracked events per second, roughly twice the rate of the earlier
240-block sample (242 tx/s).

Two of the design's open items are answered for this window: the public endpoint does carry storage changes
with every shred, and no gap, duplicate or reconnect occurred in ten minutes. Ten minutes says nothing about
rarer events such as node restarts.

## Silent writes

A contract is "silent" in a shred when its storage was written and it emitted no log of its own there.

| Contract | Shreds | When |
|---|---|---|
| `authorization` | 252,603 | Every order placement and cancel |
| `perps_manager` | 250,999 | Every order placement and cancel that did not fill |
| `collateral_manager` | 265 | Taker fills (`OnTakeLevel`) and maker settlement (`OnSettleMakerChunk`) |
| `fee_manager` | 149 | Maker settlement (`OnSettleMakerChunk` with `SettlementProgressed`) |

`oracle`, `orders_manager`, `funding` and `account_registry` were never silent.

Most common event sets in shreds where `perps_manager` was silent:

| Shreds | Events in the shred |
|---|---|
| 106,495 | `PerpsImpactPricesUpdated`, `CancelOrder` |
| 103,764 | `PerpsImpactPricesUpdated`, `PlaceOrder`, `OrderWithClientId` |
| 17,147 | `CancelOrder` |
| 13,615 | `PlaceOrder`, `OrderWithClientId` |

## What plan 2 has to settle

Silent is not the same as a gap: the value may be derivable from another contract's event in the same shred.

1. `perps_manager` on placement and cancel: which slots change (order-risk summary, resting gaps, margin
   caches are the candidates) and whether `PlaceOrder` and `CancelOrder` carry enough to recompute them.
2. `collateral_manager` on fills and settlement: the collateral balance changes with realized PnL and fees
   and no `CollateralManager` event fires. This is the design's first gap candidate, now observed.
3. `fee_manager` on maker settlement: fee accounting changes with only the perps manager's event.
4. `authorization` on every order: most likely nonce or allowance bookkeeping, which the reducer may not
   need at all. Confirm and exclude.

The audit rows give contract-level counts only. Mapping written slots to fields needs the forge storage
layout and is plan 2's first task.
