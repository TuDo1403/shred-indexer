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
| Market ids | `PerpsMarket.marketCount` of the perps manager; ids run from 1 to it |
| A user's active markets | `Portfolio.portfolioByUserId[user].crossMarkets` and `.isolatedMarkets` bitmaps |
| A user's open orders in a market | `BOOK.orderById.openOrdersByUserId[user]` `buyBitmap` / `sellBitmap`: 128 slots per side; the order id is side + user + slot |
| Levels of a book | The tick of every order found through the row above, then that level's `orderIds[]`. Not the level bitmaps `BOOK.queue.sideLevel[·][·]`: a level with no open depth has its bit cleared while it still holds matched orders and pending segments. A level with pending segments and no live order is found through `BOOK.queue.dirtyHeadHeap.keys` (a key is `(matchSeq << 24) \| tick`): the importer reads the level of every key, and checks that `BOOK.queue.dirtyLevelCount`, the heap's length and its count of levels with pending segments are equal (the last two were, on markets 1, 2 and 16 at blocks 26,708,333 and 26,708,573) |
| Fill segments of a tick | `tickLevel[tick].segmentHead` to `.segmentTail` |
| Feeds | `PerpsFeedsConfigured` events per market, or `oracles.Perps.markets[marketId]` |

## Fields

`TA` = `risex.storage.perps.market.TradingAccount`, `BOOK` = `risex.storage.orderbook.MarketBook{P}.bookByMarketId[market]`.

| State | Path | View, where known |
|---|---|---|
| Position (size, quote, last funding, leverage, margin mode, isolated balance) | `TA.tradingAccountByMarketId[market][user].position` (2 slots) | raw. `getPosition(uint16,address)` is not the stored position: it returns the projected one (pending maker chunks applied) with a leverage of 0 replaced by the market maximum |
| Order risk | `TA.tradingAccountByMarketId[market][user].orderRisk` (1 slot) | raw |
| Resting gaps | `TA.tradingAccountByMarketId[market][user].restingGaps` (1 slot) | `getRestingGaps` |
| Active markets | `Portfolio.portfolioByUserId[user].crossMarkets` / `.isolatedMarkets` | raw |
| Collateral balance | `shared.token.Token.balance[token][user]` in the collateral manager | raw |
| Collateral manager's balance of a token | the token's own `balanceAndBlacklistStates[manager]` (Circle's USDC: mapping at slot 9, config `[token_balances]`), top bit cleared | `balanceOf(manager)` |
| Whether the manager lists a token as collateral | `shared.token.Token.supportedTokens` in the collateral manager: a Solady address set (root `keccak256(slot ‖ 0x978aab92)`) | `isCollateralToken(token)`, until v0.1.31; since v0.1.32 nothing reads or writes the set and USDC alone is collateral |
| Limit keeper's policy | `collateral.LimitKeeper.policy` in the keeper | `getPolicy()` |
| Global withdrawal bucket | `collateral.Guard.globalBucket`: `capacity`, `refillPerBlock`, `enabled` in the collateral manager | `getGlobalRateLimitState()` (the bucket as it is now, not as configured) |
| Market open interest | `PerpsMarket.marketById[market].openInterest` | raw |
| Market config | `PerpsMarket.marketById[market]` | not sampled; see the audit's "not covered" |
| Funding accumulator and rate | `CompactFundingRate.marketState[market]` | `getFundingPayments(uint16)` |
| Funding premium window | same struct: `lastPremium`, `activeWeightedPremiumSum`, `totalSnapshots`, `lastSnapshotAt` | raw |
| Trusted makers' margin scale (contracts v0.1.32) | `perps.market.TrustedMaker.makers[user].marginScale` in the perps manager, one word per user with the trusted flag; 0 is the full margin | `getMakerMarginScale(uint32)` |
| Mark-price inputs | `oracles.Perps.markets[market].price` (its `delisted` and `tradingHalted` flags included), `.ema`; `oracles.Feed.feeds[·]`; Stork `plain+3[id]` | the risk bot's `replica/layout.rs` already reads these |
| Fee tiers | `shared.fee.Fee{P}.feeTiers[user].maker` / `.taker`, plus default and market tiers and `growthDiscountBps[market]` (v0.1.33) in the same struct | raw |
| Order metadata | `BOOK.orderById.metadataByOrderId[orderId]` | raw. Keep `claimedStepsPlusOne` and `flags` as stored: raw 0 means nothing claimed on an order older than the plus-one encoding, raw `2^32 - 1` is a sentinel |
| Level queue | `BOOK.queue.tickLevel[tick]`: `orderIds[]` (packed, tombstones included), `liveOrders`, `totalClaimableSteps`, `totalSettledSteps`, `segmentHead`, `segmentTail`, `segmentOffset` | raw. The FIFO is `orderIds[]`, not the slot bitmaps: an entry whose metadata has `sizeSteps == 0` (left by older code) cannot be found by tick through its metadata, only by reading the array |
| Fill segments | `BOOK.queue.tickLevel[tick].fillSegmentByIndex[i]` | raw; `getProjectedFillChunksV2` gives the per-user projection, not the segments |
| Match sequence | `BOOK.queue.nextMatchSeq` | raw |
| Book grid | `BOOK.queue.config`: `stepSize`, `stepPrice` | `getBookConfig`. No event carries it |
| Epoch grid | `risex.storage.registry.OrdersManager`: `epochInterval`, `epochBucketSize` | `getEpochInterval`. Needed only to reproduce `epochId` and `queueIndexInEpoch` |
| Expiry buckets | `BOOK.orderById.expiryQueue.*` | raw; needed only if the reducer mirrors expiry (audit open item) |
| Address to user id | `AccountRegistry.s_userIdByAccount[address]`, `s_packedAddresses[·]` | raw |

Not imported although derivable: protocol fee totals (`Fee{P}.feeBalances[·].totalCollected`) and builder fee
balances. They are protocol accounting, not account or book state; import them only if the indexer is to report
fee totals.

Not in this inventory and not imported: `PerpsMarket.marketById[market].pendingMakerUpper`, which rises at each
taker level and falls at each maker chunk. It feeds only the open-interest limit check.

Not imported (classed Not needed): order-risk aggregation tree, tick index sums, side aggregates, the settlement
heap, withdrawal rate-limit buckets, permit nonces, deferred-fee accounting, authorization storage.

## Size of the import

Not measured. The dominant terms are positions (users × their active markets) and order metadata (open orders).
Each is one or two slots, read in batches at one pinned block hash.

## Consistency

All reads must be at one block hash. The first block the reducer applies after the import is the next one, and the
import is validated by shadowing storage changes from there (design section 12).
