# Order-book queue and deferred settlement of RISEx perps, per event (contracts v0.1.30)

Date: 2026-11-11. Audience: the author of the Rust reducer that mirrors the order-book queue and predicts maker
settlement, bit-exactly. Companion to `2026-11-settled-state-transitions.md`, cited below as "R§x".

Source: risex-contracts at tag `v0.1.30` (read-only export). Every `file:line` is a path under that tree's `src/`
(prefix omitted) and was opened for this document, unless the sentence says "search hit only". After its first
mention a file is cited by name. Two documents of the tag are cited with their own path:
`docs/deferred-settlement/state-machine.md` (read in full) and `docs/formal/DeferredProjectionFormalSpec.md`
(lines 1-60, 81-105, 168-200, 362-399 only). `docs/formal/DeferredProjectionProofPlan.md` was not opened.

Scope: the queue state a reducer needs to (a) predict every `OnSettleMakerChunk`, (b) compute the three runs of a
flipping taker level, (c) compute the contract's projected position. Units, order-id layouts, fill quote rounding,
`applyFill` and event ordering are in R§1, R§2.0, R§4 and are not repeated.

Not analysed, and assumed not to change observable queue results: `LibPackedSumTree`, `LibPackedMinTree`,
`LibTickBitmap`, `LibLiquidityAggregate`, `LibDirtyTickIndexedHeap` internals, `LibImpactPricePush`, the perps
order-risk hooks (`onAddToBook`, `onRemoveFromBook`), `LibDeferredPortfolioProjection`, spot. Section 7 lists what
that leaves open.

Conventions:

- "steps" are size steps (`size = steps * stepSize`, R§1.2). All queue arithmetic is in steps.
- `sat(a - b) = max(a - b, 0)` (`libraries/order-book/LibStepMath.sol:27-33`).
- `overlap(frontier, before, width) = min(sat(frontier - before), width)` (`LibStepMath.sol:17-24`).
- `BOOK` = `risex.storage.orderbook.MarketBook{P}.bookByMarketId[market]`, as in `docs/audit/bootstrap-fields.md`.
- "derived, not tested" marks a conclusion drawn from the cited lines that no test or chain data confirmed.

## Summary of what a reducer must get right

1. A taker fill writes nothing per maker. It adds the taken steps to one level counter and appends one fill
   segment (`libraries/order-book/price-level-queue/LibPriceLevelQueue.sol:420-444`). Which maker was filled is
   derived later from FIFO prefix sums. `filledSteps` of a resting order does not grow when it is filled; it grows
   when the order is cancelled (section 2.3).
2. `CancelOrder` is not removal. A cancelled order whose matched steps are unclaimed stays in the FIFO, keeps its
   id slot, and still receives `OnSettleMakerChunk`. A fully claimed order is removed with no event at all.
3. Expiry needs no clock in the reducer. Every placement first cancels all expired orders and each cancel emits
   `CancelOrder`; matching and views never compare a timestamp (section 2.5).
4. `PerpsManager.getPosition` returns the projected position, not the stored one (section 4.3).
5. A settlement call for one user settles other makers that are ahead in fill order. Its budgets are not in any
   event; `SettlementProgressed` carries the counters that bound what it did (section 2.7).

## 1. Queue state model

### 1.1 Storage tree

One book per `(protocol, marketId)`: `mapping(address protocol => MarketBookStorage)` at the ERC-7201 root, then
`bookByMarketId[marketId]` (`libraries/storages/order-book/MarketBookStorage.sol:21-30`, `:38-48`,
`protocols/order-book/OrdersManagerBase.sol:74-79`). A book is two structs (`MarketBookStorage.sol:10-13`):

```solidity
struct MarketBook {
    LibPriceLevelQueue.PriceLevelQueue queue;
    LibOrderById.OrderById orderById;
}
```

### 1.2 `PriceLevelQueue` (`LibPriceLevelQueue.sol:85-121`)

| Field | Type | Meaning | Class |
|---|---|---|---|
| `config.stepSize`, `config.stepPrice` | `uint64` each | Book copy of the grid (R§1.1) | Primary. No event (R§5.3) |
| `nextMatchSeq` | `uint32` | Last match sequence assigned. Pre-incremented, so the first segment gets 1 (`:434`) | Primary |
| `dirtyLevelCount` | `uint32` | Number of ticks in the scheduler | Derived: count of levels with `segmentHead < segmentTail` (section 1.7) |
| `deferredEnabled` | `bool` | Deprecated, never read (`:94-96`) | Ignore |
| `impactBidEndRank`, `impactAskEndRank`, `impactNotionalUsdc` | `uint24`, `uint24`, `uint72` | Impact-price cache | Out of scope |
| `tickLevel[tick]` | `TickLevel` | One level per tick (1.3) | Primary |
| `sideLevel[side]` | bitmap | Ticks with open depth, per side | Derived (1.8) |
| `sideLiquidityAggregate[side][tick >> 8]` | packed | Open steps per 256-tick group | Derived (1.8) |
| `dirtyHeadHeap` | heap | Scheduler (1.7) | Derived |

`setConfig` requires an exact grid (`LibPriceLevelQueue.sol:148-156`):

```solidity
uint256 quotePerStepNumerator = uint256(config.stepSize) * config.stepPrice;
require(
    quotePerStepNumerator != 0 && quotePerStepNumerator % (1e18 * LibConstant.BPS_DENOMINATOR) == 0,
    IOrdersManager.InvalidBookConfig(config.stepSize, config.stepPrice)
);
```

So on a book configured through this code every step-times-tick quote is an integer and a multiple of 1e6, and
both roundings of `quoteMakerFill` agree (R§1.2, R open question 1). Whether the mainnet books were configured
through this check was not verified.

### 1.3 `TickLevel` (`LibPriceLevelQueue.sol:58-77`)

A level is keyed by tick only, not by side (`:109`).

| Field | Type | Meaning | Class |
|---|---|---|---|
| `orderIds` | `RestingOrderId[]` | FIFO of resting orders. Index `i` holds the order with `seqId = i + 1`. A removed order leaves a zero entry (tombstone) | Primary for order; tombstones matter only for `seqId` equality (1.9) |
| `tickIndex` | sum tree | Sum of `queued` steps per 16-entry chunk. Leaves are not stored: they are read from order metadata (`libraries/order-book/LibPackedLeafScan.sol:53-62`) | Derived |
| `liveOrders` | `uint16` | Count of non-zero entries of `orderIds` | Derived |
| `totalClaimableSteps` (C) | `uint64` | Steps ever taken at this level since its last reset | Primary |
| `totalSettledSteps` (S) | `uint64` | Steps retired by removed orders since the last reset | Primary |
| `segmentHead`, `segmentTail` | `uint32` | Pending segments are indices `[head, tail)` | Primary |
| `segmentOffset` | `uint32` | Steps of the head segment already dispatched as chunks | Primary |
| `fillSegmentByIndex[i]` | `FillSegment` | 1.4 | Primary for `head <= i < tail` |

The live frontier is `L = sat(C - S)` (`getLiveClaimableSteps`, `:199-203`). It is the number of steps, counted
from the first live order, that takers have consumed and settlement has not yet retired.

### 1.4 `FillSegment` (`LibPriceLevelQueue.sol:50-55`)

| Field | Type | Meaning |
|---|---|---|
| `sizeSteps` | `uint32` | Steps one taker took at this level in one level visit |
| `matchSeq` | `uint32` | Book-wide sequence, strictly increasing over all ticks |
| `fundingSnapshotX128` | `int128` | Funding value of the taker's placement. WAD, not Q128 (R§1.1) |
| `takerFeeBps` | `int16` | Composite taker rate of the taker (base plus builder), parts per million |

A segment names no maker. One slot per segment; the head segment is deleted when it completes (`:448-454`).

### 1.5 `OrderMetadata` (`libraries/order-book/order-by-id/LibOrderById.sol:49-61`)

Stored in `orderById.metadataByOrderId[RestingOrderId]`.

| Field | Type | Meaning |
|---|---|---|
| `sizeSteps` | `uint32` | Order size. Zero means "no order" to every reader (`:437`, `protocols/order-book/OrdersManager.sol:447`) |
| `filledSteps` | `uint32` | Steps no longer queued: taker fills at placement, plus open steps removed by a cancel |
| `feeBps` | `int16` | Composite maker rate (base plus builder), fixed at placement |
| `builderFeeBps`, `builderId` | `uint16`, `uint16` | Builder data for the fee tail |
| `tick` | `uint24` | Level |
| `epochId` | `uint32` | Expiry bucket, 0 if none |
| `seqId` | `uint16` | 1-based index in `orderIds`. 0 after removal from the array |
| `queueIndexInEpoch` | `uint16` | 1-based index in the expiry bucket |
| `claimedStepsPlusOne` | `uint32` | Claimed steps plus one. A new order is written 1 (`:218`). Raw 0 reads as 0 claimed (`:418-422`) and occurs only on orders older than this code |
| `flags` | `uint8` | bit 0 reduce-only, bit 6 maker-fee lock (set on every new order), bit 7 terminal-claimed (`:25-27`, `:138-143`) |

Derived per order:

- `queued = sizeSteps - filledSteps` (`:349-354`). This is the order's weight in the level FIFO.
- `claimed = claimedStepsPlusOne - 1` (0 for raw 0). Raw `type(uint32).max` is a sentinel: it decodes to
  `2^32 - 1` with flag bit 7 set and to `2^32 - 2` without (`:371-377`, `:404-411`). It is reached only by an
  order of at least `2^32 - 2` queued steps; a rested order has `queued < 2^32 - 1` (`:187-189`).
- `fullyClaimed = (queued == claimed)` (`:425-429`).

### 1.6 Order registry and the 128-slot bitmap

`orderById.openOrdersByUserId[userId]` is `{ uint128 buyBitmap; uint128 sellBitmap }`
(`libraries/order-book/LibOpenOrders.sol:13-16`). Bit `slot` of a side is set while that slot holds metadata. Primary.

- Mint: the lowest clear bit of the order's side (`libraries/types/RestingOrderId.sol:36-44`):

```solidity
uint256 slot = LibBit.ffs(~uint256(bitmap) & type(uint128).max);
require(slot < 128, OpenOrdersOverflow());
```

  The id is `side | userId << 1 | slot << 33` (`RestingOrderId.sol:52-61`, R§1.4). The bit is set at mint and the
  total over both sides is capped at `MAX_OPEN_ORDERS = 256` (`LibOrderById.sol:153-163`,
  `libraries/misc/LibConstant.sol:24`).
- Free: only `LibOrderById.remove` clears the bit and deletes the metadata (`LibOrderById.sol:237-255`). It runs
  when an order leaves the FIFO for good (sections 2.3, 2.6), not when it is cancelled.

So a slot is reused by the next placement of that user and side after the final removal, and the same
`RestingOrderId` then names a different order.

### 1.7 Scheduler

`dirtyHeadHeap` is a min-heap with at most one key per tick, `key = (headMatchSeq << 24) | tick`
(`LibPriceLevelQueue.sol:118-120`, `libraries/order-book/price-level-queue/LibDirtyTickIndexedHeap.sol:10`, `:242`).
`headMatchSeq` of a tick is the `matchSeq` of `fillSegmentByIndex[segmentHead]`, or 0 when `head >= tail`
(`LibPriceLevelQueue.sol:351-359`). Membership is synchronised at three places: append to a clean tick (`:443`),
`syncDirtyTickHead` after a settlement visit or a peel (`:367-378`), and a level reset (`:495`).

The heap is a derived index: "the earliest dirty tick" is the tick whose head segment has the smallest `matchSeq`
(`:397-401`), and `matchSeq` values are unique in a book. A reducer can compute it from the levels. The cleaner
keeps no cursor of its own between calls; all progress is in `segmentHead`, `segmentOffset`, `claimedStepsPlusOne`
and S.

### 1.8 Derived indexes a reducer need not mirror

| Structure | Rebuilt from | Evidence |
|---|---|---|
| `tickIndex` sums | `queued` of each live entry | `libraries/order-book/LibTickIndex.sol:55-70`, `:109-126` |
| `liveOrders` | non-zero entries | `LibPriceLevelQueue.sol:585`, `:860` |
| `sideLevel[side]` bit of a tick | set when an order of that side is added (`:558`); cleared when open depth is 0 (`:478-481`) | not equal to "level has entries" |
| `sideLiquidityAggregate` | open depth per tick | `:432`, `:529`, `:583` |
| `dirtyHeadHeap`, `dirtyLevelCount` | 1.7 | |
| Reduce-only index | flag bit 0 of each order of the user | `libraries/order-book/LibReduceOnlyIndex.sol:17` (internals not read) |
| Expiry bitmap `activeEpochs` | non-empty buckets | `libraries/order-book/order-by-id/epoch-expiry-queue/LibEpochExpiryQueue.sol:80`, `:103-105` |

### 1.9 Derived quantities of a level

Let the live entries of a level in array order be `o_1 .. o_n` with weights `q_i = queued(o_i)`, and
`P_i = q_1 + .. + q_(i-1)` (`tickIndex.prefixSum(seqId - 1)`).

| Quantity | Formula | Evidence |
|---|---|---|
| `claimable_i` | `overlap(L, P_i, q_i)`; 0 if `q_i == 0` or `L == 0` | `LibPriceLevelQueue.sol:237-252` |
| `open_i` | `q_i - claimable_i`; 0 if `sizeSteps == 0` | `LibOrderById.sol:432-442` |
| `pending_i` | `sat(claimable_i - claimed_i)` | `LibOrderById.sol:445-454` |
| Level open depth | `sat(sum(q) - L)` | `LibPriceLevelQueue.sol:224-228` |
| Head | the first entry with `q > 0` | `:261-289` |

Consequences (derived, not tested):

- Matched steps are always a prefix of the FIFO. Every write that lowers a weight lowers only open steps or
  removes a whole fully claimed order while adding its weight to S, so the position of every other matched step
  relative to L is unchanged (sections 2.3, 2.4, 2.6).
- Every non-tombstone entry has `q > 0`, except pre-upgrade leftovers with `sizeSteps == 0` (section 2.8). So
  FIFO order of live entries is the only ordering fact; tombstones and `seqId` values matter only when comparing
  `orderIds` and `seqId` with storage.
- A level can hold both sides at once: matched, unsettled orders of one side at the front and new open orders of
  the other side behind them. Nothing in `add` (`:550-586`) prevents it. Each chunk and each boundary quote takes
  the side from the maker id, not from the level.

## 2. Per event: the queue transition

Common to all sections: the events of the order book are emitted by the OrdersManager with `protocol` = the perps
manager; `OnTakeLevel` and `OnSettleMakerChunk` are emitted by the perps manager inside the hook (R§2.1, R§2.2).
The hooks are dispatched only if the protocol registered them
(`libraries/shared/hooks/LibOrderBookHooks.sol:68-72`, `:80-84`); the perps registration was not checked.

### 2.1 `PlaceOrder`

Declaration `interfaces/order-book/IOrdersManager.sol:214-220`: `(address indexed protocol, uint16 indexed
marketId, WideOrderId indexed orderId, PlaceOrderParams orderParams, OrderFee fee)`. Emitted once per placement,
after matching and after any resting (`OrdersManager.sol:241-244`, `:561-576`).

What happens before it, in log order:

1. Expired orders are cleaned: `CancelOrder` per expired order (section 2.5; `OrdersManager.sol:98`, `:256`).
2. Matching: per level, self-trade `CancelOrder` events and one `OnTakeLevel` (section 2.2). Skipped for a
   post-only GTC/GTT order when the book has no dirty level and the best opposite tick does not cross
   (`OrdersManager.sol:381-397`); the outcome is the same as matching nothing.
3. `CancelOrder(ephemeral id)` if the remainder is dropped (below).

The remainder (`OrdersManager.sol:359-366`):

```solidity
require(!p.postOnly || m_taker.filledSize == 0, PostOnlyOrderMatched());
if (m_taker.filledSize >= m_taker.size) return;
require(p.timeInForce != TimeInForce.FillOrKill, FillOrKillOrderNotFilled(m_taker.size, m_taker.filledSize));
if (cancelled || p.timeInForce == TimeInForce.ImmediateOrCancel) {
    emit CancelOrder(msg.sender, p.marketId, m_taker.orderId);
    return;
}
_addToBook(s_book, m_taker, m_hook, m_cfg, p);
```

| Case | Result |
|---|---|
| Fully filled | Nothing rests, no `CancelOrder` |
| Post-only that would match | Reverts. No state |
| FOK not fully filled | Reverts |
| IOC with a remainder, or taker cancelled by self-trade prevention (any time in force) | `CancelOrder` with the ephemeral id. No queue state changes at that log |
| Market order | Must be FOK or IOC (`libraries/order-book/order-by-id/params/LibPlaceOrderParams.sol:41-45`), so it never rests. Its tick is 0 and sets no price limit (`OrdersManager.sol:335-342`, `:426`) |
| GTC / GTT with a remainder | Rests (below) |

How the reducer knows the order rested: `PlaceOrder.orderId` has the rest flag (bit 0 of the wide id, R§1.4).
`_addToBook` replaces the ephemeral id by the resting one before the event (`OrdersManager.sol:553-554`), so the
event id gives owner, side and slot directly.

The rested size. `PlaceOrder.orderParams.sizeSteps` is the request as the OrdersManager received it. For a
reduce-only order that is already the clipped size: the perps manager lowers `sizeSteps` before it calls the
book (`libraries/exchanges/perps/engine/trade/LibPerpsReduceOnly.sol:63-65`,
`libraries/exchanges/perps/engine/trade/LibPerpsOrders.sol:58-60`, `:183-187`). The stored values are
(`OrdersManager.sol:524-528`):

```solidity
sizeSteps: uint32(taker.size / m_cfg.stepSize),
filledSteps: uint32(taker.filledSize / m_cfg.stepSize),
```

So with `T` = the `OnTakeLevel` events of this placement:

- `sizeSteps = orderParams.sizeSteps`
- `filledSteps = sum over T of (matchedSize / stepSize)`; each `matchedSize` is an exact multiple of `stepSize`
  (`libraries/order-book/LibMatchingEngine.sol:339`)
- `queued = sizeSteps - filledSteps`, which is greater than 0 or the call reverts (`LibOrderById.sol:187-189`)

`T` is every `OnTakeLevel` of the market logged in the same transaction after the previous `PlaceOrder` of the
same protocol (or the transaction start) and before this one. The placement is one non-reentrant call of the OrdersManager (`OrdersManager.sol:93`) and the cleaner
shares that guard (`protocols/order-book/extensions/PendingSettlementCleaner.sol:48`), so no other placement and
no maker chunk can interleave. In a post-only batch no order fills (`OrdersManager.sol:359`).

Writes of a rest, in order (`OrdersManager.sol:501-555`):

1. Slot minted, bitmap bit set (1.6).
2. Metadata written (`LibOrderById.sol:211-219`): `sizeSteps`, `filledSteps`, `feeBps = fee.makerFeeBps +
   fee.builderFeeBps` of the event (the event carries the base rate, `OrdersManager.sol:566-575`),
   `builderFeeBps`, `tick = priceTicks`, `builderId`, `claimedStepsPlusOne = 1`,
   `flags = 0x40 | (reduceOnly ? 1 : 0)`.
3. Expiry, GTT only: `epochId` and `queueIndexInEpoch` (section 2.5).
4. Appended to the level FIFO (`LibPriceLevelQueue.sol:550-586`): the side bit of the tick is set; trailing
   tombstones are trimmed first if the last entry is a tombstone; then `orderIds.push(id)`,
   `seqId = orderIds.length`, weight `queued` added. Position: last in the FIFO of its tick.

If the array is at `MAX_SEQ_ID = 32,768` entries, `tryMakeRoom` compacts it: live entries are moved down in order
and get new `seqId`s (`libraries/order-book/price-level-queue/LibPriceLevelCompaction.sol:37-49`, `:88-124`).
FIFO order is preserved.

Trailing-tombstone trim (`LibPriceLevelCompaction.sol:57-76`): if the level's weight sum is non-zero, the array
length becomes the `seqId` of the last entry with non-zero weight. With a zero sum nothing is trimmed.

### 2.2 `OnTakeLevel`

Event and taker-side settlement: R§2.1. Queue side: one event is one call of `_settleTakeLevel`
(`LibMatchingEngine.sol:332-349`), which calls `appendFillSegment` and then the hook.

The matching loop (`LibMatchingEngine.sol:102-111`): while not cancelled, size remains and the opposite side has a
tick in its bitmap, take the best tick; stop if its price is outside `[minMatchPrice, maxMatchPrice]`; match at
the level; then `clearTickLevelIfEmpty`. A level is visited at most once per placement (derived: after a visit
either the taker is done or cancelled, or the level has no open depth and its bit is cleared).

Per level (`LibMatchingEngine.sol:134-164`), with `remainingSteps = remaining / stepSize`:

1. Self-trade precompute and, in `ExpireMaker` mode, cancellation of the taker's own orders in reach (below).
   Each cancel is a full `LibOrderRemoval.remove` (section 2.3) and emits `CancelOrder` with the resting id,
   before the level's `OnTakeLevel`.
2. If `safeFillableSteps > 0`: the take.
3. If size remains and a self order blocks (`firstSelfSeqId != 0`): in `ExpireBoth` mode that maker is cancelled
   (`CancelOrder`, after the level's `OnTakeLevel`); in `ExpireTaker` and `ExpireBoth` the taker is cancelled,
   which ends matching and later emits `CancelOrder(ephemeral id)` (2.1).

The take (`LibPriceLevelQueue.sol:428-443`):

```solidity
fromClaimableStep = s_level.totalClaimableSteps;
toClaimableStep = fromClaimableStep + takeSteps;
s_level.totalClaimableSteps = toClaimableStep;
...
matchSeq = ++$.nextMatchSeq;
uint32 segTail = s_level.segmentTail;
bool cleanToDirty = segTail == s_level.segmentHead;
s_level.fillSegmentByIndex[segTail] = FillSegment({
    sizeSteps: takeSteps, matchSeq: matchSeq, fundingSnapshotX128: fundingSnapshotX128, takerFeeBps: takerFeeBps
});
s_level.segmentTail = segTail + 1;
```

Queue transition for `OnTakeLevel(marketId, takerOrderId, tick, matchedSize, ..)`, with
`takeSteps = matchedSize / stepSize`:

- `C[tick] += takeSteps`. Hence `L += takeSteps`: the frontier moves over the next `takeSteps` steps of the FIFO.
- `nextMatchSeq += 1`; a segment `{takeSteps, nextMatchSeq, funding, takerFeeBps}` is appended at `segmentTail`;
  `segmentTail += 1`.
- No order metadata is written. No order is removed. `orderIds` is unchanged.

Which orders were consumed: those whose range `(P_i, P_i + q_i]` intersects `(L_before, L_before + takeSteps]`,
in FIFO order. The first may already be partly consumed by earlier takes (`P_i < L_before`); the last may be
consumed in part (`P_i + q_i > L_after`). Several takers can append several segments to one level before any
settlement; segment `k` then covers the next `sizeSteps_k` steps after segment `k - 1`.

Segment fields and the event:

- `fundingSnapshotX128` is the value the perps manager passed to `placeOrder`; `OnTakeLevel` emits
  `fundingForSettlement(marketId)` (`libraries/exchanges/perps/engine/trade/LibPerpsTradeSettlement.sol:89`,
  `:131`). Both come from the same per-transaction cache (`libraries/exchanges/perps/engine/LibPerpsRiskState.sol:36-52`,
  `:88-96`; `LibPerpsOrders.sol:52`, `:58-60`; liquidation
  `libraries/exchanges/perps/engine/risk/LibPerpsLiquidation.sol:211`). Equal, derived, not tested: no path that
  clears the cache between the two reads was looked for.
- `takerFeeBps` is the composite rate, `PlaceOrder.fee.takerFeeBps + fee.builderFeeBps` of the same placement
  (`OrdersManager.sol:349`, `:566-575`), known only at the later `PlaceOrder` log. It feeds the fee tail of a
  chunk (`LibPerpsTradeSettlement.sol:206`), not the position.
- After the level: if open depth is 0 the side bit is cleared; the level is reset only if it has no weight and no
  live entry (section 2.8).

Self-trade prevention. The taker's resting orders on the opposite side are collected once, sorted by
`(tick, seqId)` (`LibMatchingEngine.sol:284-317`), and re-read per level (`libraries/order-book/LibSTPPrecompute.sol:65-90`).

- `ExpireTaker`, `ExpireBoth`, or no self order (`LibSTPPrecompute.sol:165-201`): `depth = total - L`;
  `safe = min(depth, remainingSteps)`; if a self order exists at or past the first order with open steps, `safe`
  is capped at the open steps in front of it.
- `ExpireMaker` (`LibMatchingEngine.sol:189-197`, `:223-242`): self orders whose steps lie inside the reach of the
  taker are cancelled in ascending `seqId` up to a cutoff (`LibSTPPrecompute.sol:213-245`); then
  `safe = min(non-self open steps, remainingSteps)`. A self order already fully matched is skipped, one partly
  matched is cancelled and keeps its matched part (`LibMatchingEngine.sol:248-278`).

The reducer does not need these formulas to follow the queue: the cancels and the take size are in the events.

### 2.3 `CancelOrder`

Declaration `IOrdersManager.sol:223`: `(address indexed protocol, uint16 indexed marketId, WideOrderId indexed
orderId)`. Three emit sites:

| Site | Id | Queue transition |
|---|---|---|
| `OrdersManager.sol:363` | ephemeral | None (2.1) |
| `libraries/order-book/LibOrderRemoval.sol:62` | resting | `remove` below. Used by user cancel (`OrdersManager.sol:439-452`), self-trade maker cancel (`LibMatchingEngine.sol:218`), expiry cleanup (`protocols/order-book/extensions/ExpiryOrderCleaner.sol:114`) |
| `libraries/order-book/LibReduceOnlyBook.sol:241` | resting | The order was already removed at the preceding `ReduceOnlyOrderAdjusted` (2.4) |

Every perps cancel goes through `OrdersManager.cancelOrders` (`LibPerpsOrders.sol:289-294`), including the
liquidation cancel-all (`LibPerpsOrders.sol:313-321`, `LibPerpsLiquidation.sol:83`), so it is the `remove` path.
The takeover, ADL and force-cancel callers were not re-read (R§4.4).

`LibOrderRemoval.remove` (`LibOrderRemoval.sol:34-63`):

```solidity
uint32 openSteps = s_meta.projectedOpenSteps(s_level, s_book.orderById);
if (openSteps != 0) {
    s_level.tickIndex.sub(s_meta.seqId, openSteps);
    LibLiquidityAggregate.subSteps({ ... steps: openSteps });
    s_meta.increaseFilledSteps(openSteps);
    notifyOpenReduction({ ... });
}
finalizeOrRetain(s_book, orderId, skipQueueDeregistration);
emit IOrdersManager.CancelOrder(address(m_hook.hooks), marketId, orderId.toWideOrderId());
```

Step 1, drop the open part: `open = q - overlap(L, P, q)`; `filledSteps += open`. The weight of the order becomes
its matched part. L, C, S and the segments are untouched.

Step 2, `finalizeOrRetain` (`LibOrderRemoval.sol:85-116`), with `q` the new weight:

```solidity
if (queuedSteps != 0 && LibOrderById.claimedSteps(s_meta) < queuedSteps) {
    if (skipQueueDeregistration) { s_meta.epochId = 0; s_meta.queueIndexInEpoch = 0; }
    s_book.queue.clearTickLevelIfEmpty(s_meta.tick, orderId.getSide());
    return false;
}
```

| State after step 1 | Outcome |
|---|---|
| `q > 0` and `claimed < q` (matched, not fully claimed) | Retained. The entry stays in `orderIds` with weight `q`, the slot bit stays set, metadata stays (`sizeSteps` unchanged, so `sizeSteps != 0`). It receives its chunks later and is removed at finalization (2.6). Expiry cleanup also zeroes `epochId` and `queueIndexInEpoch` |
| `q == 0` (nothing matched) | Removed now |
| `q > 0` and `claimed == q` (fully claimed, not yet finalized) | Removed now; first `S += q` and the weight is subtracted (`:104-108`) |

Removal (`LibOrderRemoval.sol:110-114`):

1. `queue.remove(.., unfilledSize: 0)` (`LibPriceLevelQueue.sol:513-536`): the array entry is zeroed, `seqId = 0`,
   `liveOrders -= 1` (`:847-861`); if the order was the last array entry, trailing tombstones are trimmed (2.1);
   then `clearTickLevelIfEmpty` (2.8).
2. `orderById.remove`: unless called from expiry cleanup, the order leaves its expiry bucket by swap-with-last
   and the moved order gets the freed index (`LibOrderById.sol:242-252`, `LibEpochExpiryQueue.sol:88-106`); the
   slot bit is cleared and the metadata deleted. The slot is reusable from here.
3. Peel: up to 16 times, if the level's head is finalizable it is finalized as in 2.6, with no event; then the
   scheduler entry of the tick is synchronised if anything was peeled
   (`libraries/order-book/defer-settlement/LibDeferredSettlementFinalizer.sol:46-62`, `LibOrderRemoval.sol:30`).

Facts that follow:

- Fills already matched are never lost by a cancel. Their chunks are dispatched later with the order's original
  `feeBps` and the segment's funding snapshot.
- A retained order is invisible to the open-order views (`open == 0`,
  `protocols/order-book/extensions/OpenOrderViews.sol:262-269`, `:33-48`) but still occupies its slot and is
  returned by `getAllOpenOrders` (`OpenOrderViews.sol:253-259`).
- A retained order passes the cancel guard `sizeSteps != 0` (`OrdersManager.sol:447`), so a second `CancelOrder`
  for the same id can be emitted (cancel-all uses the unfiltered id list, `LibPerpsOrders.sol:319-321`). The
  second `remove` finds `open == 0` and retains or removes by the table above. Derived, not tested.
- Rule for the reducer: a `CancelOrder` with a resting id whose metadata no longer exists changes nothing. That
  covers the reduce-only site.
- User cancels are preceded by a full settlement of that user in that market
  (`protocols/exchanges/perps/engine/PerpsManager.sol:143`, `:232`, `:393`;
  `protocols/exchanges/perps/engine/PerpsManagerBase.sol:166-181`). The retained case therefore arises mainly from
  expiry cleanup, which cancels other users' orders without settling them.

### 2.4 `ReduceOnlyOrderAdjusted`

Declaration `IOrdersManager.sol:226-232`: `(address indexed protocol, uint16 indexed marketId, RestingOrderId
indexed orderId, uint32 oldOpenSteps, uint32 newOpenSteps)`. Emitted at `LibReduceOnlyBook.sol:237-239`.

`_rebalanceOrder` (`LibReduceOnlyBook.sol:207-243`):

```solidity
s_book.queue.getTickLevel(s_meta.tick).tickIndex.sub(s_meta.seqId, actualReduced);
LibLiquidityAggregate.subSteps({ ... steps: actualReduced });
s_meta.reduceSizeSteps(actualReduced);
LibOrderRemoval.notifyOpenReduction({ ... });
emit IOrdersManager.ReduceOnlyOrderAdjusted(
    address(m_ctx.hook.hooks), m_ctx.marketId, orderId, openSteps, openSteps - actualReduced
);
if (LibOrderRemoval.finalizeOrRetain(s_book, orderId, false)) {
    emit IOrdersManager.CancelOrder(address(m_ctx.hook.hooks), m_ctx.marketId, orderId.toWideOrderId());
}
```

Transition, with `r = oldOpenSteps - newOpenSteps`:

- `sizeSteps -= r` (`LibOrderById.sol:357-365`). `filledSteps` is unchanged, so `queued -= r`. This differs from
  a cancel, which raises `filledSteps`.
- Only open steps shrink: `oldOpenSteps` is `open` of 1.9 at that moment and `r <= open`
  (`libraries/order-book/LibReduceOnlyPriority.sol:46-58`). Matched steps, L, C, S and segments are untouched.
- Then `finalizeOrRetain` with the table of 2.3. If the order is removed, `CancelOrder` follows immediately. If
  it is retained (open steps remain, or matched steps are unclaimed) no `CancelOrder` is emitted, even when
  `newOpenSteps == 0`.

The event's `oldOpenSteps` is a checkpoint for the mirror: it must equal the reducer's `open` of that order.

Which orders are adjusted and by how much is decided by the caller's close capacity and the priority order
`(tick priority, seqId)` (`LibReduceOnlyPriority.sol:71-104`, `LibReduceOnlyBook.sol:61-81`, `:187-204`). The
reducer does not need that: each adjusted order has its own event. Call sites found by search:
`LibPerpsOrders.sol:209`, `:219` (after the taker flush of every placement), `LibPerpsReduceOnly.sol:91`,
`OrdersManager.sol:285` (post-only batch). Other callers of `LibPerpsReduceOnly.rebalance` were not searched.

### 2.5 Expiry

Expiry is by epoch bucket, never by a per-order timestamp test.

- At placement (`LibPlaceOrderParams.sol:62-86`): `raw = block.timestamp + 300 * ttlUnits`
  (`LibConstant.sol:101`); with `E = floor((raw - genesis) / duration)` and `E > 0`,
  `expiry = genesis + E * duration - 1`. GTT requires `expiry > block.timestamp`; every other time in force
  requires `ttlUnits == 0` (`:46-48`).
- Bucket: `epochId = floor((expiry - genesis) / duration) + 1`
  (`libraries/order-book/order-by-id/epoch-expiry-queue/LibInterval.sol:37-44`, `LibOrderById.sol:204`), which
  is `E`. The order is pushed to `expiryQueue.expiringOrders[epochId]` and `queueIndexInEpoch` is its 1-based
  index (`LibEpochExpiryQueue.sol:67-81`). A full bucket reverts the placement (`:75`).
- An epoch is expired when `currentEpoch - 1 >= epochId`, with
  `currentEpoch = floor((uint32(block.timestamp) - genesis) / duration) + 1` (`LibEpochExpiryQueue.sol:180-190`,
  `LibInterval.sol:25-29`). That is `block.timestamp >= expiry + 1`.

Cleanup runs at two places:

1. At the start of every `placeOrder` and `batchPlacePostOnlyOrders`, before matching
   (`OrdersManager.sol:98`, `:256`; `LibOrderById.sol:267-281`). If the oldest expired non-empty epoch is more
   than `MAX_EPOCH_TO_CLEAN = 5` epochs behind, the placement reverts (`LibConstant.sol:36`); otherwise all
   expired epochs are cleaned.
2. `cleanExpiredEpochs(protocol, marketId, maxEpochs)`, callable by anyone
   (`ExpiryOrderCleaner.sol:30-49`).

Cleaning an epoch (`LibEpochExpiryQueue.sol:123-155`): for each id of the bucket in array order, if its metadata
still has `sizeSteps != 0`, `LibOrderRemoval.remove(.., skipQueueDeregistration: true)` (`ExpiryOrderCleaner.sol:106-121`),
which emits `CancelOrder`; then the bucket is deleted and `lastCleanedEpoch = epochId`.

Answers to the open item of the design (section 15):

- Is an expired order matched before its `CancelOrder`? No. Matching is reached only through the two placement
  entry points, and both clean first or revert. `LibMatchingEngine` reads no epoch and no timestamp (search for
  `epoch|expir` in the file finds only self-trade mode names).
- Is expiry visible in events? Yes, always as `CancelOrder` with the resting id, with the retain-or-remove rule
  of 2.3. Nothing distinguishes it from a user cancel.
- Views: none checks expiry. Between `expiry + 1` and the next cleanup the order is still reported open by
  `getOrder` and the open-order views, still counts in depth, checksum and impact price, and its pending fills
  are still projected. A mirror that follows events agrees with the views at every block.
- Timestamp compared: `uint32(block.timestamp)` of the cleaning transaction against the epoch grid
  `(genesisTimestamp, duration)` of `risex.storage.registry.OrdersManager`
  (`libraries/storages/registry/OrdersManagerRegistryStorage.sol:17-22`), copied into the book's
  `expiryQueue.interval` when the first GTT order is added (`LibOrderById.sol:193-202`).

The reducer needs the epoch grid only to reproduce `epochId` and `queueIndexInEpoch` for storage comparison.

### 2.6 `OnSettleMakerChunk`

Event, position and collateral writes: R§2.2. This section is the walk that produces the chunks.

Entry points (`PendingSettlementCleaner.sol:44-109`): `settleMarket(protocol, marketId, budget)` and
`settleUser(protocol, marketId, userId, budget)`, both callable by anyone, and the legacy `pumpDirtyLevels` and
`pumpForUser`, which map their arguments to a budget and set `stopAtFinalizationLimit`. The perps manager calls
`settleUser` in a loop with budget `(200, 200, 200)` until `done`, reverting if a call makes no progress
(`libraries/order-book/defer-settlement/LibAutomaticUserSettlement.sol:16-37`, `LibConstant.sol:41`), whenever
`hasUserDeferredWork` is true before a placement, cancel, withdrawal or risk action
(`PerpsManagerBase.sol:166-181`, `:212-218`; `PerpsManager.sol:333`, `:456`;
`protocols/exchanges/perps/collateral/CollateralManager.sol:278`, `:575-589`).

Budget (`interfaces/order-book/IPendingSettlementCleaner.sol:22-26`): `maxSegmentVisits`, `maxChunks`,
`maxFinalizedOrders`, each a ceiling for one call.

The outer loop (`PendingSettlementCleaner.sol:194-271`, `:273-289`):

```text
loop:
  done = (market scope) dirtyLevelCount == 0 | (user scope) target plan is empty
  if done or remainingVisits == 0: stop
  tick = earliest dirty tick (1.7); if none: stop
  visit = visitHeadSegment(tick)           # below
  syncDirtyTickHead(tick)
  remainingVisits -= 1; budgets -= what the visit used
  stop if done, or the visit hit a budget, or remainingVisits == 0, or the visit made no progress
emit SettlementProgressed if anything happened (2.7)
```

The user scope changes only when the loop stops. The target plan is the set of the user's orders that have
pending steps on a dirty tick, or are fully claimed and unfinalized on a dirty tick
(`libraries/order-book/defer-settlement/LibUserSettlementPlan.sol:23-39`, `:53-80`;
`libraries/order-book/defer-settlement/LibDeferredSettlementState.sol:59-98`). The walk itself always takes the
book's earliest segment, whoever its makers are. So chunks of other makers that are ahead in fill order are
settled by a user-scoped call. This confirms R§4.1 step 2.

One visit, `visitHeadSegment` (`libraries/order-book/defer-settlement/LibDeferredSettlementEngine.sol:73-135`).
`seg` is the level's head segment, `idx` its index. Repeat while `segmentHead == idx` and `segmentHead < segmentTail`:

1. Legacy pump only: if finalizations used equals the budget, stop (`:90-93`).
2. If `segmentOffset == seg.sizeSteps` (segment fully dispatched, kept because its last maker was not
   finalized): if the head is finalizable, finalize it (budget permitting; if the budget forbids, stop); then
   `advanceSegment` and end the visit (`:96-111`).
3. `head` = first entry with weight > 0. If there is none: `advanceSegment`, end the visit (`:113-119`).
4. If `head` is finalizable (`sizeSteps == 0`, or `seqId != 0` and `queued == claimed`,
   `LibDeferredSettlementFinalizer.sol:64-70`): if the finalization budget is used up, stop; else finalize it and
   repeat. In user scope, stop when the plan becomes empty (`:137-164`).
5. Otherwise a chunk (`:166-213`, `:235-274`). If the chunk budget is used up, stop. Then:

```solidity
m_chunk.queuedSteps = LibOrderById.queuedSteps(s_meta.sizeSteps, s_meta.filledSteps);
(m_chunk.claimedSteps, m_chunk.orderFlags) = LibOrderById.deferredState(s_meta);
uint64 pendingSteps = LibStepMath.saturatingSub(
    LibPriceLevelQueue.computeHeadClaimableSteps(s_level, m_chunk.queuedSteps), m_chunk.claimedSteps
);
if (pendingSteps == 0) return (false, false, false);
m_chunk.fillSteps =
    LibDeferredSettlementMath.segmentSliceSteps(pendingSteps, s_segment.sizeSteps, s_level.segmentOffset);
if (m_chunk.fillSteps == 0) return (false, false, false);
m_chunk.claimedSteps += m_chunk.fillSteps;
m_chunk.fullyClaimed = m_chunk.claimedSteps == m_chunk.queuedSteps;
```

   That is: `pending = sat(min(L, q) - claimed)`; `fill = min(pending, seg.sizeSteps - segmentOffset)`
   (`libraries/order-book/defer-settlement/LibDeferredSettlementMath.sol:9-17`). If either is 0 the visit stops
   with no dispatch.

   The hook is called (event below), then (`:267-272`):

```solidity
LibOrderById.setClaimedSteps(s_meta, m_chunk.claimedSteps);
s_level.segmentOffset += uint32(m_chunk.fillSteps);
bool segmentConsumed = s_level.segmentOffset == s_segment.sizeSteps;
completedSegment = segmentConsumed && (!m_chunk.fullyClaimed || canFinalize);
if (completedSegment) s_level.advanceSegment();
```

   with `canFinalize = finalizations used < budget`. Then:
   - `fullyClaimed` and `canFinalize`: finalize the head now (`:195-199`).
   - `fullyClaimed` and not `canFinalize`: stop; the order stays as a fully claimed head and, if the segment was
     consumed, the segment stays at `segmentOffset == sizeSteps` (case 2 of a later visit).
   - In user scope: stop if the plan became empty (`:204`, `:208-211`, `:215-233`).
   - Otherwise continue with the next head unless the segment completed.

A chunk is therefore the intersection of the head maker's unclaimed matched steps with the rest of the head
segment. The chunk fields (`LibDeferredSettlementEngine.sol:276-306`):

| Event field | Value |
|---|---|
| `makerOrderId` | the head's resting id |
| `tickLevel` | the visited tick |
| `claimSize` | `fill * stepSize` |
| `makerFee` | `tradingFee(Q, meta.feeBps)` with `Q = quoteMakerFill(maker side, claimSize, tick * stepPrice)`, per chunk (R§2.2) |
| `accumulatedFundingPayment` | `seg.fundingSnapshotX128` |
| `makerFullyClaimed` | `claimed + fill == queued`, with `queued` read at the chunk |

`makerFullyClaimed` means: after this chunk the order has no queued step left unclaimed. For a live order
`queued` includes its open steps, so the flag is true only when the whole remaining order was matched and is now
claimed. For a retained cancelled order `queued` is its matched part, so the flag is true at its last chunk. A
later take on a still-open order makes it not fully claimed again; the flag is a state at chunk time.

Finalization of a head (`LibDeferredSettlementFinalizer.sol:72-102`), no event:

```solidity
s_level.totalSettledSteps += queuedSteps;
s_level.orderIds[seqId - 1] = RestingOrderId.wrap(0);
s_meta.seqId = 0;
s_level.tickIndex.rebuildSumChunk(seqId, s_level.orderIds, s_book.orderById);
...
--s_level.liveOrders;
s_book.orderById.remove({ orderId: headOrderId, skipQueueDeregistration: skipQueueDeregistration });
s_book.queue.clearTickLevelIfEmpty(tick, side);
```

`S += q` and the entry leaves the FIFO, so `L` falls by `q` and the next order's prefix starts at 0. The slot bit
is cleared and the metadata deleted: this is when a filled or cancelled-and-retained maker's slot is freed. The
array is not trimmed here; the next `add` or a tail removal trims it (2.1, 2.3).

Emission order (derived from the loop, not tested): chunks come in ascending `matchSeq` of their segment over the
whole book; inside one segment in FIFO order of makers; a maker spanning several segments of a level gets one
chunk per segment. Per chunk the logs are those of R§4.2, ending with `OnSettleMakerChunk`.

State that persists between calls: a head segment partly dispatched (`0 < segmentOffset < sizeSteps`, when a
budget or the user scope stopped the visit), a head order partly claimed, and a fully claimed head not finalized.

`onSettleMakerChunk` reverts while the market is locked (`PerpsManager.sol:285-287`), which reverts the whole
settlement call.

### 2.7 `SettlementProgressed`

Declaration `IPendingSettlementCleaner.sol:57-68`. Emitted once at the end of a cleaner call that did anything,
after all its chunk events (`PendingSettlementCleaner.sol:254-266`, `:386-391`). The automatic loop makes one
call per 200-unit slice, so one protocol action can emit several.

| Field | Meaning | Evidence |
|---|---|---|
| `protocol` (indexed) | The hook address, i.e. the perps manager | `:256` |
| `marketId` (indexed) | Book | `:257` |
| `firstMatchSeq` | `matchSeq` of the head segment of the first visit of the call | `:343-350`, `LibDeferredSettlementEngine.sol:84` |
| `lastMatchSeq` | Same for the last visit | `:349` |
| `segmentVisits` | Number of `visitHeadSegment` calls | `:228-231` |
| `dispatchedChunks` | Number of `OnSettleMakerChunk` events of the call | `:372` |
| `completedSegments` | Visits that advanced their segment (at most one segment per visit) | `:374`, `LibDeferredSettlementEngine.sol:134` |
| `finalizedOrders` | Orders finalized by the engine in this call. Peel finalizations of 2.3 are not counted | `:373` |
| `completedTicks` | Visits after which the tick had no pending segment | `:288`, `:375` |
| `done` | Scope complete: no dirty tick (market scope) or empty plan (user scope) | `:241`, `:314-320` |

`stopReason` is returned to the caller but not emitted.

What the event determines (derived, not tested). The budgets and the target user are call inputs and appear in
no event. But every call executes a prefix of one deterministic sequence of operations on the book (finalize a
head, dispatch a chunk, advance a segment); the scope and the budgets decide only where the prefix ends. The
chunk events give the chunks. `finalizedOrders` and `completedSegments` give the operations after the last
chunk and tell whether the last chunk's maker, if fully claimed, was finalized: by 2.6 every fully claimed chunk
is followed by its finalization except, when the finalization budget ran out, the last chunk of the call.

A call that changed nothing emits nothing.

### 2.8 Transitions with no event

All are deterministic functions of the mirrored state.

- Finalization of fully claimed heads, by the cleaner (2.6) and by the peel after a removal (2.3).
- Level reset, `clearTickLevelIfEmpty` (`LibPriceLevelQueue.sol:465-496`): called after each matched level, after
  every removal, retain and finalization. If open depth is 0 the side bit is cleared. If in addition the weight
  sum is 0 and `liveOrders == 0`:

```solidity
delete s_tickLevel.orderIds;
s_tickLevel.totalClaimableSteps = 0;
s_tickLevel.totalSettledSteps = 0;
s_tickLevel.segmentHead = 0;
s_tickLevel.segmentTail = 0;
s_tickLevel.segmentOffset = 0;
if ($.dirtyHeadHeap.remove(tick)) --$.dirtyLevelCount;
```

  Segment indices restart at 0 after a reset. The segment mapping is not cleared by the reset; entries are deleted
  one by one by `advanceSegment`.
- Array trim and compaction (2.1).
- Legacy entries. A head whose metadata has `sizeSteps == 0` is finalized by a separate path that retires the
  weight difference from S and moves the segment cursor forward (`LibDeferredSettlementFinalizer.sol:105-172`).
  New code never creates such an entry (derived: every removal tombstones the array entry before deleting the
  metadata). Whether any exists on mainnet is open (section 7).
- `setBookConfig` (`protocols/order-book/extensions/OrderBookViews.sol:307-314`), R§5.3.

### 2.9 Marker events

- `ForceCancelOrders(account, operator, marketId)`: emitted after the cancellations it reports
  (`protocols/exchanges/perps/engine/extensions/PerpsRiskManagement.sol:183`, `:199`,
  `libraries/exchanges/perps/engine/risk/LibPerpsADL.sol:71`,
  `protocols/exchanges/perps/engine/extensions/PerpsRiskResolutionExecution.sol:87`; search hits only, bodies not
  read except `PerpsRiskManagement.sol:196-199`). The queue change is in the `CancelOrder` events before it.
- `OrderWithClientId`: emitted by the routers (`protocols/peripheries/RISExUniversalRouterBase.sol:145`,
  `protocols/peripheries/extensions/PerpsRouter.sol:230`; search hits only). No queue state.
- `RestingGapsBackfilled`: resting gaps, out of scope (R§5.2).

## 3. The flip split

`_replayFlip` (`LibPerpsTradeSettlement.sol:488-506`) runs inside the `OnTakeLevel` hook when the level takes the
taker's effective size through zero (R§2.1). It asks the order book for the boundary
(`LibPerpsTradeSettlement.sol:512-525`):

```solidity
uint256 closeSize = FixedPointMathLib.abs(effectiveSize);
uint256 triggerStep = effectiveSize < 0 ? (closeSize + stepSize - 1) / stepSize : closeSize / stepSize + 1;
...
.getCurrentFillBoundary(takeCtx.marketId, takeCtx.tick, takeCtx.matchSeq, uint32(triggerStep));
```

`effectiveSize` is the stored size plus the accumulated fill of the placement; it is 0 only when the accumulator
is non-empty, and then `triggerStep = 1` (`LibPerpsTradeSettlement.sol:462-484`).

The call happens after the segment was appended (`LibMatchingEngine.sol:343-347`) and after the self-trade
cancels of step 1 of 2.2. `getCurrentFillBoundary` requires the segment to be the level's tail segment with that
`matchSeq` and `1 <= triggerStep <= sizeSteps` (`OrderBookViews.sol:58-76`). The computation
(`OrderBookViews.sol:86-116`):

```solidity
cursor.netEnd = s_level.getLiveClaimableSteps();
cursor.netStart = cursor.netEnd - segmentSize;
uint64 target = cursor.netStart + triggerStep;
uint256 seqId = s_level.tickIndex.findIndexByCumulativeSum(target, s_level.orderIds, s_book.orderById);
...
cursor.makerEnd = s_level.tickIndex.prefixSum(seqId, s_level.orderIds, s_book.orderById);
cursor.makerStart = cursor.makerEnd - makerSteps;
uint64 sliceStart = cursor.makerStart > cursor.netStart ? cursor.makerStart : cursor.netStart;
uint64 sliceEnd = cursor.makerEnd < cursor.netEnd ? cursor.makerEnd : cursor.netEnd;
boundary.beforeSteps = uint256(sliceStart - cursor.netStart).toUint32();
boundary.makerSteps = uint256(sliceEnd - sliceStart).toUint32();
boundary.afterSteps = uint256(cursor.netEnd - sliceEnd).toUint32();
```

As an algorithm over the model of section 1, evaluated at the `OnTakeLevel` log with the level state the reducer
has after applying the logs before it (so `L0` is the frontier before this take):

1. `seg = matchedSize / stepSize`; `netStart = L0`; `netEnd = L0 + seg`; `target = L0 + triggerStep`.
2. Walk the live entries in FIFO order with running prefix `P`. The boundary maker is the first entry with
   `q > 0` and `P + q >= target` (`LibPackedLeafScan.sol:16-34`: the first entry whose cumulative weight reaches
   the target). `makerStart = P`, `makerEnd = P + q`.
3. `sliceStart = max(makerStart, netStart)`; `sliceEnd = min(makerEnd, netEnd)`.
4. `before = sliceStart - netStart`; `maker = sliceEnd - sliceStart`; `after = netEnd - sliceEnd`.

The three sum to `seg` or the call reverts (`OrderBookViews.sol:112-115`). `before` is 0 when the boundary maker
was already partly consumed before this take or is the first maker of the take. Weights are `queued`, so a maker
with claimed steps counts with its full weight, and a fully claimed unfinalized head still counts.

Run quotes (`OrderBookViews.sol:119-134`): each run is quoted on its own,
`quoteMakerFill(boundary maker's side, runSteps * stepSize, tick * stepPrice)`
(`libraries/order-book/LibOrderBookQuote.sol:83-92`, `:24-31`). On an exact grid (1.2) the three quotes are exact
and sum to the level quote. The taker then settles the non-empty runs in order as R§2.1 describes; the sum check
is at `LibPerpsTradeSettlement.sol:546-550`.

This closes R§5.1: the split is a function of the mirrored level state and `OnTakeLevel` alone. The alternative
in R§5.1 (recover the split from later chunk sizes) is not equivalent in general: chunks are cut by maker and by
segment, the runs only by the one boundary maker.

## 4. Projection

### 4.1 Projected chunks of a user

`OrdersManager.getProjectedFillChunksV2(protocol, marketId, userId)` (`OrderBookViews.sol:280-286`) returns the
chunks a complete settlement would dispatch for that user in that book, in dispatch order, without writing
(`libraries/order-book/projected-fill/LibProjectedFillQuery.sol:45-60`).

Algorithm over the model (the code has fast paths for one dirty tick and for one pending order,
`LibProjectedFillQuery.sol:99-144`, `libraries/order-book/projected-fill/LibProjectedFillReplay.sol:170-196`;
they produce the same list, derived, not tested):

1. If `dirtyLevelCount == 0` or the user has no slot bit set: empty (`LibProjectedFillQuery.sol:49-53`).
2. Candidate orders: each slot of the user, Buy bits then Sell bits, ascending, with `filledSteps < sizeSteps`,
   `seqId != 0`, `claimed < queued` (`LibDeferredSettlementState.sol:82-98`), on a dirty tick, with
   `pending = sat(overlap(L, P, queued) - claimed) > 0` (`LibProjectedFillQuery.sol:297-309`, `:312-350`).
3. Per tick with a candidate, `cutoff` = the largest `seqId` among its candidates. Start a cursor at
   `(segmentHead, segmentOffset)` (`:237-250`). Scan the array from `seqId = 1` to `cutoff`, skipping tombstones,
   with running prefix `P` (`LibProjectedFillReplay.sol:225-269`, `:425-444`):
   - compute the entry's `pending` as in step 2;
   - entry of another user: advance the cursor by `pending` steps;
   - entry of the user: cut `pending` along the cursor; each piece inside one segment is one chunk
     (`:350-386`, `:401-423`).
4. Merge the per-tick runs by ascending `matchSeq` (`libraries/order-book/projected-fill/LibProjectedFillMerge.sol:21-51`).

Chunk fields (`IOrdersManager.sol:621-630`, `LibProjectedFillReplay.sol:374-383`):

| Field | Value |
|---|---|
| `claimSize` | `pieceSteps * stepSize` |
| `claimQuoteAmount` | `quoteMakerFill(order side, claimSize, tick * stepPrice)`, per chunk |
| `fundingSnapshotX128` | of the segment the piece lies in |
| `feeBps` | `meta.feeBps` |
| `side` | order side |
| `packedOrderContext` | price, `meta.flags << 128`, and a fee prefix that is non-zero only for a Buy order with `feeBps > 0` (`libraries/order-book/projected-fill/LibProjectedFillChunk.sol:13-20`, `LibProjectedFillReplay.sol:359-370`). Perps does not read the prefix |

Limits: more than 8,192 chunks, or more than 8,192 skipped segments on the counting path, revert
(`LibProjectedFillQuery.sol:28-29`, `:180-191`; `LibProjectedFillReplay.sol:30`, `:136-155`).

These are the same intersections, in the same order, as the walk of 2.6 restricted to the user
(`docs/formal/DeferredProjectionFormalSpec.md:83-95`). A fully claimed unfinalized order yields no chunk.

### 4.2 Projected position

`LibDeferredMarketProjection`
(`libraries/exchanges/perps/engine/projection/LibDeferredMarketProjection.sol:54-75`, `:176-192`, `:246-257`):

1. Load the stored position into memory with `leverage` replaced by the effective leverage (stored value, or the
   market maximum when 0; `libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:52-64`, R§1.3).
2. If `mayHaveProjectedFills` (dirty level count non-zero and the user has a slot bit,
   `LibProjectedFillQuery.sol:81-88`): fetch the chunks of 4.1.
3. Read the account's resting gaps once, only if the position is Isolated (`:237-242`).
4. For each chunk in order (`:246-257`):

```solidity
int256 sizeBefore = position.size;
pnl = position.applyProjectedFill(chunk, leverage);
uint256 gap = chunk.side == IOrdersManager.OrderSide.Buy ? gaps.bid : gaps.ask;
uint256 credit = LibPerpsMarginMath.isolatedFillCredit(sizeBefore, position.size, chunk.claimSize, gap);
if (credit != 0) position.isolatedUsdcBalance += SafeCastLib.toUint112(credit);
```

`applyProjectedFill` (`LibPerpsPosition.sol:160-186`, `:302-325`) is `applyFill` of R§2.0 on the memory copy with:
`funding = chunk.fundingSnapshotX128`, `S = chunk.claimSize`, `Q = chunk.claimQuoteAmount`,
`fees = tradingFee(Q, chunk.feeBps)` (signed, truncated toward zero, R§1.3), `side = chunk.side`, the leverage of
step 1. Steps 1 to 6 of R§2.0 are identical; step 7 (open interest) is absent. The credit is the one of R§2.2
step 3 (`libraries/exchanges/perps/engine/LibPerpsMarginMath.sol:73-82`).

Outputs: the projected `Position` and `projectedPnl = sum of pnl` (`:189`). The PnL is not added to any stored
balance by this library; the portfolio projection uses it (`LibDeferredPortfolioProjection.sol:153`, search hit
only).

Differences from settling the same chunks (R§2.2):

- Settlement reads the maker's resting gap at each chunk (`LibPerpsTradeSettlement.sol:248-253`), after earlier
  chunks released order risk (`:191-197`). Projection reads the gaps once. Whether the stored gap can change
  between chunks of one drain was not analysed (section 7).
- Settlement moves `pendingMakerUpper` and open interest; projection does not.
- Projection can revert on the limits of 4.1 where settlement proceeds in slices.

### 4.3 Views for a differential test

| View | Contract | Returns |
|---|---|---|
| `getProjectedFillChunksV2(protocol, marketId, userId)` | OrdersManager | 4.1 (`OrderBookViews.sol:280-286`) |
| `getProjectedFillChunks(protocol, marketId, userId)` | OrdersManager | Same list without price and prefix (`:256-277`) |
| `getPosition(marketId, account)` | PerpsManager | The projected position of 4.2, with effective leverage (`protocols/exchanges/perps/engine/extensions/PerpsAccount.sol:72-82`) |
| `mayHaveProjectedFills`, `hasUserDeferredWork` | OrdersManager | Hint; exact work predicate including finalization-only work (`OrderBookViews.sol:289-304`, `LibProjectedFillQuery.sol:62-76`) |

`getPosition` does not return the stored struct when the user has pending chunks, and it returns the market
maximum for a stored leverage of 0. Other position getters were not searched for.

### 4.4 `pendingMakerUpper`

`PerpsMarket.pendingMakerUpper` rises by `matchedSize` at each `OnTakeLevel` (`LibPerpsTradeSettlement.sol:87`)
and is consumed by `claimSize` at each chunk (`:165`). It is added to open interest for the limit check
(`libraries/exchanges/perps/engine/record/LibPerpsMarket.sol:161`). The consume path (`:206-208`) was seen as
search hits only; whether it saturates was not read. It is not an input to chunks, the flip split or projection.

## 5. What events do not determine

### 5.1 Not determined by any event

| # | State | Why | Needed for |
|---|---|---|---|
| 1 | Everything in section 1 as of the first reduced block | Past events | Bootstrap (5.2) |
| 2 | `BOOK.queue.config` | `setBookConfig` emits nothing (R§5.3) | Every steps conversion |
| 3 | Epoch grid `(genesisTimestamp, duration)`, bucket size | Set at `initialize` (`OrdersManager.sol:60-70`); setters not searched | Only `epochId`, `queueIndexInEpoch`, bucket contents |
| 4 | Budgets and target user of a cleaner call | Call inputs | Nothing, if the prefix argument of 2.7 holds |
| 5 | The maker's resting gaps | R§5.2 | Isolated credit in settlement and projection |
| 6 | Pre-upgrade leftovers: raw `claimedStepsPlusOne == 0`, entries with `sizeSteps == 0`, flags without bit 6 | Created by older code | Bootstrap must copy raw values |

Present in events but at another log of the same transaction: the segment's `takerFeeBps` and the resting
order's `feeBps` (both from `PlaceOrder.fee`, logged after the `OnTakeLevel` events).

Block timestamp is needed only for item 3.

### 5.2 Bootstrap: cross-check of `docs/audit/bootstrap-fields.md`

Fields the queue mirror needs and where the inventory stands:

| Field | Path | Inventory |
|---|---|---|
| Level counters C, S, `segmentHead`, `segmentTail`, `segmentOffset` | `BOOK.queue.tickLevel[tick]` | Listed |
| FIFO `orderIds[]` with tombstones | `BOOK.queue.tickLevel[tick].orderIds` | Listed |
| Segments `[head, tail)` | `BOOK.queue.tickLevel[tick].fillSegmentByIndex[i]` | Listed |
| `nextMatchSeq` | `BOOK.queue.nextMatchSeq` | Listed |
| Order metadata, all 11 fields raw | `BOOK.orderById.metadataByOrderId[id]` | Listed; the row does not say that `claimedStepsPlusOne` and `flags` must be kept raw |
| Slot bitmaps | `BOOK.orderById.openOrdersByUserId[user]` | Listed (as enumeration source) |
| Expiry buckets, `lastCleanedEpoch`, `interval`, `bucketSize` | `BOOK.orderById.expiryQueue.*` | Listed |
| Book grid | `BOOK.queue.config` | Missing |
| Epoch grid | `risex.storage.registry.OrdersManager.epochInterval`, `.epochBucketSize` | Missing |
| Scheduler | `BOOK.queue.dirtyHeadHeap`, `.dirtyLevelCount` | Listed as not imported; correct, it is derived (1.7) |

Flags:

1. The inventory names `getPosition(uint16,address)` as the view of the stored position. It returns the projected
   position with defaulted leverage (4.3). The raw read in the same row is the correct source.
2. Enumeration of levels. "Ticks with resting depth" through `sideLevel` misses every level with no open depth:
   a fully consumed level with pending segments has its bit cleared (`LibPriceLevelQueue.sol:478-481`). The
   alternative in that row (the tick of every order found through the slot bitmaps) finds every level that has a
   live entry, because a retained order keeps its slot bit. A level with pending segments and no live entry
   (2.6 case 3) is found only through `dirtyHeadHeap`. Whether such a level can exist was not established.
3. An entry whose metadata has `sizeSteps == 0` cannot be located by tick through its metadata. Reading
   `orderIds[]` of every level found covers it.
4. `PerpsMarket.pendingMakerUpper` is not in the inventory. It is outside this scope (4.4).

## 6. Verification handles

Storage paths as in `docs/audit/bootstrap-fields.md`. Views are on the OrdersManager unless noted; `p` is the
perps manager address.

| Mirrored state | Storage | View |
|---|---|---|
| FIFO order and tombstones | `BOOK.queue.tickLevel[tick].orderIds[i]` | `getTickLevelInfo(p, m, tick)` gives array length, `liveOrders`, weight sum (`OrderBookViews.sol:227-233`); `getOrderSeqId(p, m, id)` (`:236-242`) |
| C, S, segment cursors | the packed slot of `tickLevel[tick]` after `tickIndex` | `peekNextSettlement(p, m)` gives earliest dirty tick, its head `matchSeq`, `sizeSteps - segmentOffset` (`PendingSettlementCleaner.sol:128-133`, `:300-312`); `peekDirtyLevel` gives `tail - head` (`:136-146`) |
| Segments | `tickLevel[tick].fillSegmentByIndex[i]` | none per segment |
| `nextMatchSeq` | `BOOK.queue.nextMatchSeq` | none |
| Dirty tick count | `BOOK.queue.dirtyLevelCount` | `dirtyTickCount(p, m)` (`:112-117`) |
| Order size, fills, fee, tick | `BOOK.orderById.metadataByOrderId[id]` | `getOrder(p, m, id)`: zero struct if `open == 0`; else `filledSteps = sizeSteps - open` (`OpenOrderViews.sol:33-48`) |
| Claimed and pending steps | `metadataByOrderId[id].claimedStepsPlusOne` | `getDeferredPending(p, m, id)` gives `pending`, tick, `feeBps` (`OrderBookViews.sol:205-219`) |
| Slot bitmaps | `BOOK.orderById.openOrdersByUserId[user]` | `getAllOpenOrders(p, m, user)` raw slots; `getOpenOrders`, `getTotalOpenOrders`, `hasOpenOrders` only orders with `open > 0` (`OpenOrderViews.sol:216-259`) |
| Open depth per level | derived | `getTotalSizeUntilPrice`, `computeOrderbookChecksum(p, m, levels)`, `getBestPrice` (`OrderBookViews.sol:35-55`, `:137-143`) |
| Expiry | `BOOK.orderById.expiryQueue.*` | `getExpiryQueueInfo`, `getEpochsBehind`, `getOrdersInEpoch`, `getEpochInterval` (`ExpiryOrderCleaner.sol:56-89`) |
| Projected chunks | none | `getProjectedFillChunksV2(p, m, user)` |
| Projected position | none | `PerpsManager.getPosition(m, account)` |
| Predicted next chunk | none | every `OnSettleMakerChunk`: id, tick, `claimSize`, `makerFee`, funding, `makerFullyClaimed` |
| Open steps of a reduce-only order | none | `ReduceOnlyOrderAdjusted.oldOpenSteps` |
| Flip runs | none stored | `getCurrentFillBoundary(m, tick, matchSeq, triggerStep)`: reads the book of `msg.sender`, so the call must be made as the perps manager, and only while the segment is the level's tail (`OrderBookViews.sol:58-76`) |
| Book grid | `BOOK.queue.config` | `getBookConfig(p, m)` (`OrderBookViews.sol:182-187`) |

## 7. Open questions

Blocking for an implementation plan:

1. The prefix argument of 2.7: that a cleaner call's effect is fixed by its chunk events plus the
   `finalizedOrders` and `completedSegments` counters. Derived from `LibDeferredSettlementEngine.sol:73-274`; not
   tested. If it fails, the budget of keeper calls would have to be read from transaction input.
2. Legacy state on mainnet: orders with raw `claimedStepsPlusOne == 0`, array entries whose metadata has
   `sizeSteps == 0`, and the orphan finalization path (`LibDeferredSettlementFinalizer.sol:105-172`). Not checked
   against chain data. If none exists at the bootstrap block the orphan path can be left out.
3. Equality of the segment's funding snapshot and `OnTakeLevel.accumulatedFundingPayment` (2.2). Derived; every
   `OnSettleMakerChunk` checks it after the fact.
4. Resting gaps during a multi-chunk drain of an Isolated maker (4.2): settlement reads per chunk, projection
   once. `LibPerpsOrderRiskBook.onRemove` was not read. Owner per the design: plan 5.
5. Whether the mainnet books satisfy the exact-grid check of 1.2 (R open question 1 and 2).

Not blocking, unverified:

6. A second `CancelOrder` for a retained order (2.3) and the mixed-side level (1.9) are read from the code; no
   test or transaction was looked at.
7. `clearTickLevelIfEmpty` can reset a level while `segmentHead < segmentTail` only if `L > 0` with no live
   entry. Whether that state is reachable was not established. Stale `fillSegmentByIndex` entries would then
   remain in storage.
8. The internals named at the top as not analysed. In particular the sum tree was treated as a per-16-entry sum
   index because every reader recomputes leaves from metadata (`LibTickIndex.sol:55-70`,
   `LibPackedLeafScan.sol:53-62`); `LibPackedSumTree.sol` itself was not read.
9. The fallbacks of `peekHeadWithSeqId` (`LibPriceLevelQueue.sol:278-288`) and the `StaleTickHead` revert were
   not analysed; the model assumes the head is the first entry with non-zero weight.
10. The fast paths of the projection query (4.1) were read but their equivalence to the general scan is derived.
11. `LibDeferredPortfolioProjection`, the portfolio views, and how `projectedPnl` reaches a projected balance
    were not read. Scope (c) of this document is the position only.
12. Setters of the epoch grid, and the callers of the legacy pump functions, were not searched.

Where the tag's documents and the code differ (the code wins):

- `state-machine.md:110-117` lists "finalize a newly completed maker" before "complete the segment". The code
  advances the segment first (`LibDeferredSettlementEngine.sol:271-272`) and finalizes after (`:196-199`). The
  end state is the same.
- `state-machine.md:193-195` and `:385` say projection uses the same ordered transition and the same credit as
  settlement. The transition is the same; the gap read differs in timing (item 4).
- `LibPriceLevelQueue.sol:59-60` says entries are tombstoned "on cancel/fill". A fill does not tombstone; only
  removal and finalization do (2.2, 2.3, 2.6).
- `LibPriceLevelQueue.sol:502-507` describes `remove` as decrementing "totalSize"; the field does not exist. The
  function subtracts weight from the sum tree.
- `OrdersManager.sol:532` passes `epochId: 0` in the `Order` struct; the stored epoch comes from the separate
  `expiry` argument (`LibOrderById.sol:204`, `:216`).
- No disagreement was found in the parts of `DeferredProjectionFormalSpec.md` that were read. The rest of that
  file and the proof plan were not read.

Relative to the indexer's own documents:

- Design section 7 asks the mirror to reproduce "expiry by TTL against block timestamp". By 2.5 the queue needs
  no timestamp: expiry reaches it as `CancelOrder`.
- Design section 7 asks for tombstones. By 1.9 they carry no behaviour; they are needed only to compare
  `orderIds` and `seqId` with storage.
- `docs/audit/bootstrap-fields.md`: the three flags of 5.2.
- R§5.1 is closed by section 3. R§4.1 step 2 and R§4.2 ("not verified in code") are confirmed by 2.6. R open
  question 5 is answered by 2.3 and 2.6: chunks of one segment are contiguous in FIFO order, and a cancelled
  maker with unclaimed fills still gets its chunks.
