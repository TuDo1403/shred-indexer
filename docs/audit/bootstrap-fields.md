# Bootstrap inventory: what a state import must read

Date: 2026-11-10. Contracts v0.1.30. Companion to `2026-11-event-completeness.md`.

A bootstrap reads the perps state once at a pinned sealed block and writes it as a snapshot. This lists every field
classed Emitted or Derivable in the audit, with where to read it and how to enumerate its keys.

## Reading method

Every field can be read as raw storage. `risex-audit` resolved 99.9% of written slots to a path of the form
`namespace root + offset, [key], [key], + offset`, and the same path computed forwards gives the slot to read:
`keccak256(key ‖ base)` per mapping key, plus the member's offset from `audit/layout/layout.json`. Roots are in
`audit/roots.toml`.

Views exist for some fields and are named where known. Which remaining fields have a view was not checked; raw
reads cover every field in the table below, so the import does not depend on that answer. One path for everything
is also simpler than mixing views and slots.

Two storage areas are not hash paths and are not in the table: the reduce-only index (`_PREFIX | key`,
`LibReduceOnlyIndex.sol:17`) and the fee envelope (`LibFeeEnvelopeStorage.sol:10`). The audit left the reduce-only
index unclassified; if the reducer needs it, its slots are computed from the prefix and key directly.

`{P}` is the protocol selector: the order book and fee namespaces live at `keccak256(perpsManager ‖ root)`.

## Enumeration sources

| Key | How to enumerate |
|---|---|
| User ids | `AccountRegistry.s_currentUserId` is the last id assigned; ids run from 1 |
| Market ids | Count of `OpenMarket` events, or probe `PerpsMarket.marketById[id]` until empty |
| A user's active markets | `Portfolio.portfolioByUserId[user].crossMarkets` and `.isolatedMarkets` bitmaps |
| A user's open orders in a market | `BOOK.orderById.openOrdersByUserId[user]` `buyBitmap` / `sellBitmap`: 128 slots per side; the order id is side + user + slot |
| Ticks with resting depth | The level bitmaps `BOOK.queue.sideLevel[·][·]` (not analysed here; the alternative is the tick of every open order found through the row above) |
| Fill segments of a tick | `tickLevel[tick].segmentHead` to `.segmentTail` |
| Feeds | `PerpsFeedsConfigured` events per market, or `oracles.Perps.markets[marketId]` |

## Fields

`TA` = `risex.storage.perps.market.TradingAccount`, `BOOK` = `risex.storage.orderbook.MarketBook{P}.bookByMarketId[market]`.

| State | Path | View, where known |
|---|---|---|
| Position (size, quote, last funding, leverage, margin mode, isolated balance) | `TA.tradingAccountByMarketId[market][user].position` (2 slots) | `getPosition(uint16,address)` |
| Order risk | `TA.tradingAccountByMarketId[market][user].orderRisk` (1 slot) | raw |
| Resting gaps | `TA.tradingAccountByMarketId[market][user].restingGaps` (1 slot) | `getRestingGaps` |
| Active markets | `Portfolio.portfolioByUserId[user].crossMarkets` / `.isolatedMarkets` | raw |
| Collateral balance | `shared.token.Token.balance[token][user]` in the collateral manager | raw |
| Market open interest | `PerpsMarket.marketById[market].openInterest` | raw |
| Market config | `PerpsMarket.marketById[market]` | not sampled; see the audit's "not covered" |
| Funding accumulator and rate | `CompactFundingRate.marketState[market]` | `getFundingPayments(uint16)` |
| Funding premium window | same struct: `lastPremium`, `activeWeightedPremiumSum`, `totalSnapshots`, `lastSnapshotAt` | raw |
| Mark-price inputs | `oracles.Perps.markets[market].price`, `.ema`; `oracles.Feed.feeds[·]`; Stork `plain+3[id]` | the risk bot's `replica/layout.rs` already reads these |
| Fee tiers | `shared.fee.Fee{P}.feeTiers[user].maker` / `.taker`, plus default and market tiers in the same struct | raw |
| Order metadata | `BOOK.orderById.metadataByOrderId[orderId]` | raw |
| Level queue | `BOOK.queue.tickLevel[tick]`: `orderIds[]` (packed, tombstones included), `liveOrders`, `totalClaimableSteps`, `totalSettledSteps`, `segmentHead`, `segmentTail`, `segmentOffset` | raw |
| Fill segments | `BOOK.queue.tickLevel[tick].fillSegmentByIndex[i]` | raw; `getProjectedFillChunksV2` gives the per-user projection, not the segments |
| Match sequence | `BOOK.queue.nextMatchSeq` | raw |
| Expiry buckets | `BOOK.orderById.expiryQueue.*` | raw; needed only if the reducer mirrors expiry (audit open item) |
| Address to user id | `AccountRegistry.s_userIdByAccount[address]`, `s_packedAddresses[·]` | raw |

Not imported although derivable: protocol fee totals (`Fee{P}.feeBalances[·].totalCollected`) and builder fee
balances. They are protocol accounting, not account or book state; import them only if the indexer is to report
fee totals.

Not imported (classed Not needed): order-risk aggregation tree, tick index sums, side aggregates, the settlement
heap, withdrawal rate-limit buckets, permit nonces, deferred-fee accounting, authorization storage.

## Size of the import

Not measured. The dominant terms are positions (users × their active markets) and order metadata (open orders).
Each is one or two slots, read in batches at one pinned block hash.

## Consistency

All reads must be at one block hash. The first block the reducer applies after the import is the next one, and the
import is validated by shadowing storage changes from there (design section 12).
