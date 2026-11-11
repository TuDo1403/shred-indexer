# Mark price, resting gaps and margin of RISEx perps, from events (contracts v0.1.30)

Date: 2026-11-12. Audience: the author of the Rust mirror that adds the mark price, the resting gaps and the
contract's margin numbers to the event-sourced state. Companion to `2026-11-settled-state-transitions.md` ("R§x")
and `2026-11-order-book-queue.md` ("Q§x").

Source: risex-contracts at tag `v0.1.30`. Every `file:line` is a path under that tree's `src/` (prefix omitted) and
was opened for this document, unless the sentence says "search hit only". After its first mention a file is cited
by name. Solady is `0.1.26`, cited as `solady/FixedPointMathLib.sol:line`. Stork is a third-party contract whose
source is not in the tree; what is said about it comes from the interface the oracle calls
(`interfaces/externals/IStork.sol`), from mainnet storage reads, and from the recorded blocks.

Scope: (a) the mark price as the oracle computes it, (b) `restingGaps` and the Isolated maker credit, (c) the
margin numbers a risk bot needs: initial and maintenance margin, balances, the liquidation condition. Units,
`applyFill`, fill quote rounding and event ordering are in R§1, R§2.0, R§4; the queue and the projected position
are in Q§1 to Q§4 and are not repeated.

Not analysed, and named where it matters: `LibPerpsReduceOnly` (how a placement gets its `AdmissionKind` and
`releasedCloseSize`), the risk-resolution planner (`LibPerpsRiskCandidates`, `LibPerpsPartialSizing`,
`LibPerpsRiskResolutionPlan`, `PerpsRiskResolution*`), `LibPerpsTakeover`, `LibPerpsADL`, the walk that computes an
impact price (`LibPriceLevelQueue._walkImpactPrice`), spot.

Conventions:

- `trunc0`, `floor`, `ceil`, "checked" as in R. `now` is `block.timestamp` in seconds.
- `P` = the oracle's ERC-7201 root `risex.storage.oracles.Perps`, `F` = `risex.storage.oracles.Feed`,
  `TA` = `risex.storage.perps.market.TradingAccount` (`TA[m][u]` is the first slot of one trading account).
- "derived, not tested" marks a conclusion drawn from the cited lines that no test or chain data confirmed.
  "Checked on mainnet" names a read made for this document through the archive RPC; section 2.10 lists them.

## Summary of what a reducer must get right

1. The mark needs no EMA arithmetic. `mark = median(index + premiumEma, impact mid, external mark)` and every one
   of the five inputs is announced by an event: two Stork `ValueUpdate` feeds, `PerpsImpactPricesUpdated`,
   `PerpsPremiumEmaUpdated`. The only input no event carries is `block.timestamp`, and it is used for one thing:
   deciding whether a feed observation is still fresh (section 2.2).
2. Oracle "bps" are parts per 10,000 (`ORACLE_BPS`, `libraries/misc/LibConstant.sol:55`), not the parts per
   million of fees and of `matchPriceBandBps` (`LibConstant.sol:49`).
3. A resting gap is written only when an order rests (and by the keeper backfill). It is not reduced or cleared by
   a cancel, a fill or a settlement. It falls only when a later order rests while that side had no resting size:
   the whole two-sided struct is overwritten (section 4).
4. The gap of a resting order uses the mark fetched at the start of its placement, before the order touched the
   book, and the account's resting sizes at that same moment. Both are recoverable from the logs that precede the
   order's `PlaceOrder` (section 4.5).
5. Settlement reads the maker's gap per chunk, but nothing in a settlement call writes it, so the gap is constant
   over a drain. Q open question 4 is closed (section 4.8).
6. Margin counts open orders through skew, `max(|pos + buy|, |pos - sell|)`, for Cross initial and maintenance
   margin, and adds an execution-loss reserve `gap * size` to Cross initial margin and to Isolated usage. The
   maintenance margin of an Isolated position ignores its orders (section 5).
7. No view returns an account's liquidatable flag, an Isolated position's balance or its maintenance margin
   (section 5.8). They have to be checked through their parts.

## 1. Units and helpers used here

| Quantity | Type | Unit and scale | Evidence |
|---|---|---|---|
| Stork `quantizedValue` | `int192` | Price, WAD. Accepted only if `0 < v <= 2^88 - 1` | `libraries/oracles/LibStorkFeed.sol:431-437`; used as the price with no rescaling `:452-463` |
| Stork and fallback `timestampNs` | `uint64` | Unix time in nanoseconds | `LibStorkFeed.sol:460` |
| `impactBidPrice`, `impactAskPrice` | `uint88` | Price, WAD; 0 = empty side | `interfaces/oracles/IRISExOracle.sol:60-67` |
| `premiumEma` | `int96` | Price difference, WAD, signed | `IRISExOracle.sol:70-76` |
| `timeConstantSeconds`, `minUpdateInterval` | `uint32` | Seconds | `IRISExOracle.sol:73-74` |
| `maxPremiumBps`, `sourceDeviationBps`, `emaDeviationBps`, `alphaBps` | `uint16` | Parts per 10,000 | `LibConstant.sol:55`; `libraries/oracles/LibMarkPrice.sol:101` |
| `maxAgeSeconds`, read limits | `uint16` | Seconds; 0 selects 150 s | `LibStorkFeed.sol:28`, `:466-470` |
| `RestingGaps.bid`, `.ask` | `uint128` | Price per unit size, WAD | `interfaces/exchanges/perps/engine/extensions/IPerpsAccount.sol:158-165` |
| `maintenanceMarginFactor` | `uint80` | WAD divisor (market 1: `75e18`) | `interfaces/exchanges/perps/engine/extensions/IPerpsMarketConfig.sol:18`; `libraries/exchanges/perps/engine/LibPerpsMarginMath.sol:162-168` |
| `matchPriceBandBps` | `uint24` | Parts per 1,000,000 | `IPerpsMarketConfig.sol:25-26`; `libraries/exchanges/perps/engine/trade/LibPerpsOrders.sol:513-516` |
| `OrderRisk.notional` | `uint160` | Quote, WAD: sum of `size * limit price` | `IPerpsAccount.sol:150-156` |
| `OrderRisk.buyOpenSteps`, `.sellOpenSteps` | `uint40` | Size steps | same |
| `CLOSEOUT_MARGIN_FACTOR` | const | `0.666666666666666666e18` (not 2/3 exactly) | `LibConstant.sol:58` |

Solady helpers not already in R§1.3:

| Helper | Result | Line |
|---|---|---|
| `avg(uint x, uint y)` | `(x & y) + ((x ^ y) >> 1)` = `floor((x + y) / 2)`, no overflow | `solady/FixedPointMathLib.sol:1073-1077` |
| `clamp(x, lo, hi)` | `min(max(x, lo), hi)`, signed and unsigned | `:1142`, `:1155` |
| `mulDiv(x, y, d)` | `floor(x * y / d)`, reverts if the product overflows 256 bits | `:595` |
| `fullMulDiv`, `fullMulDivUp` | `floor` / `ceil` of `x * y / d` with a 512-bit product | `:455`, `:548` |
| `divWad(x, y)` | `floor(x * 1e18 / y)` | `:133` |
| `sMulWad(x, y)` | `trunc0(x * y / 1e18)` (EVM `sdiv`) | `:79-90` |
| `sDivWad(x, y)` | `trunc0(x * 1e18 / y)` | `:146` |
| `expWad(x)` | `e^(x / 1e18) * 1e18`, fixed-point rational approximation; 0 for `x <= -41446531673892822313` | `:207` |
| `zeroFloorSub(x, y)` | `max(x - y, 0)` | `:657` |
| `dist(x, y)` | `|x - y|` | `:1094` |

## 2. Mark price

### 2.1 State

Oracle, per market (`libraries/storages/oracles/OraclePerpsStorage.sol:7-11`, root `:15`; struct
`IRISExOracle.sol:60-82`). `markets` is a fixed array of two-slot structs, so market `m` is at `P + 2m` (price
word) and `P + 2m + 1` (EMA word).

| Field | Word, bits | Written by | Event that announces the write |
|---|---|---|---|
| `impactBidPrice` | price, 0-87 | `onPerpsImpactPriceUpdate` (`protocols/oracles/extensions/OraclePusher.sol:35-45`); migration (`libraries/oracles/LibOracleMigration.sol:73`) | `PerpsImpactPricesUpdated(marketId, bid, ask)`: both stored values after the write (`OraclePusher.sol:46`, `LibOracleMigration.sol:75`) |
| `impactAskPrice` | price, 88-175 | same | same |
| `externalIndexFeedSlot` | price, 176-191 | `setPerpsFeeds` (`libraries/oracles/LibPerpsFeed.sol:39`) | `PerpsFeedsConfigured(marketId, markPriceId, indexPriceId)` (`:43`). The slot number is not emitted; the price id is, and it is all a mirror needs |
| `externalMarkFeedSlot` | price, 192-207 | same (`:40`) | same |
| `externalIndexReadLimit` | price, 208-223 | `_mirror` (`LibPerpsFeed.sol:66-77`) | None of its own. It is a function of the feed's `halted`, `maxAgeSeconds`, `fallbackOnly` (`LibStorkFeed.sol:346-352`), each of which has an event (below) |
| `externalMarkReadLimit` | price, 224-239 | same | same |
| `premiumEma` | EMA, 0-95 | sample (`LibMarkPrice.sol:65-67`); reset to 0 when the index feed is rebound (`LibPerpsFeed.sol:34-38`); migration (`LibOracleMigration.sol:66`) | `PerpsPremiumEmaUpdated(marketId, premiumEma)` at all three (`LibMarkPrice.sol:68`, `LibPerpsFeed.sol:37`, `LibOracleMigration.sol:67`) |
| `lastPremiumUpdate` | EMA, 96-159 | sample: `now` (`LibMarkPrice.sol:66`); reset: 0 (`LibPerpsFeed.sol:36`) | Not emitted. Equals the block timestamp of the `PerpsPremiumEmaUpdated` log, or 0 when a `PerpsFeedsConfigured` for the market follows in the same call. Not an input of the mark |
| `timeConstantSeconds`, `minUpdateInterval`, `maxPremiumBps` | EMA, 160-191, 192-223, 224-239 | `configurePerpsMarkOracle` (`protocols/oracles/extensions/OraclePerps.sol:245-248`) | `SetMarkOracleConfig` (`:249`). Not inputs of the mark; inputs of the next sample |

Oracle, per feed (`libraries/storages/oracles/OracleFeedStorage.sol:7-13`, root `:17`; struct
`IRISExOracle.sol:26-53`). Feed slot `s` is at `F + 2 + 2s` (price id) and `F + 3 + 2s` (policy word).

| Field | Policy word bits | Written by | Event |
|---|---|---|---|
| `priceId`, `registered` | own slot; 168-175 | `register` (`LibStorkFeed.sol:71-74`) | `FeedRegistered(priceId)` (`:75`) |
| `fallbackPrice`, `fallbackTimestampNs` | 0-87, 88-151 | `onFallbackPriceUpdate` (`OraclePusher.sol:64-65`) | `FallbackPriceUpdated(priceId, price, timestampNs)` (`:67`) |
| `halted` | 176-183 | `updateHalt` (`LibStorkFeed.sol:182`) | `FeedHaltUpdated(priceId, halted)` (`:183`), on every flip |
| `maxAgeSeconds`, `sourceDeviationBps` | 200-215, 152-167 | `configure` (`LibStorkFeed.sol:89-91`) | `FeedConfigured(priceId, config)` (`:94`) |
| `fallbackOnly` | 216-223 | `setFallbackOnly` (`LibStorkFeed.sol:127`) | `FeedFallbackOnlyUpdated(priceId, fallbackOnly)` (`:129`) |
| `emaDeviationBps` and the breaker config in `emas[s]` | 184-199; `F + 131074 + s` | `configureEma` (`LibStorkFeed.sol:112-114`) | `FeedEmaConfigured` (`:117`) |
| `emas[s].ema`, `.lastBlock`, `.updateCount` | `F + 131074 + s` (from the struct layout; not read on chain) | `_emaVerdict` (`LibStorkFeed.sol:216`), on each fallback publication that does not trip | None. The breaker's only output is `halted`, which is emitted. Not an input of the mark |

Stork, per feed: the latest `(timestampNs, quantizedValue)`, read with `getTemporalNumericValueUnsafeV1` /
`getTemporalNumericValuesUnsafeV1` (`interfaces/externals/IStork.sol:72`, `:102-107`; `LibStorkFeed.sol:299-307`,
`:418-428`). The tag declares no Stork event. The indexer decodes `ValueUpdate(bytes32 indexed id, uint64
timestampNs, int192 quantizedValue)` (`crates/risex-abi/src/lib.rs:36`), and the event audit classed the Stork
value slot as Emitted by it (`docs/audit/2026-11-event-completeness.md:98`). Whether Stork can change a stored
value without that event was not established from source (section 8, item 5).

### 2.2 Reading one feed

`price(feed, now)`, the same for the index feed and the external mark feed (`LibStorkFeed.sol:261-295`):

1. Feed slot 0 (market not bound): revert `FeedNotRegistered` (`:267`, `:288`).
2. Read limit 0 (`:268`, `:289`, `:400-413`):
   - `halted`: revert `FeedHalted`. A halt wins over fallback-only (`_isFallbackOnly` is `fallbackOnly &&
     !halted`).
   - `fallbackOnly` and not halted: the fallback if fresh, else revert `InvalidPrice`. Stork is not consulted.
3. Otherwise the primary observation `(v, t)` is the Stork value. It is valid when `0 < v <= 2^88 - 1` (`:431-437`)
   and `t + limit * 1e9 >= now * 1e9` (`:452-463`), with `limit = maxAgeSeconds`, 150 if that is 0. If valid, the
   price is `v`.
4. Else the fallback `(fallbackPrice, fallbackTimestampNs)` under the same two tests with the feed's own limit
   (`:382-387`). If valid, the price is `fallbackPrice`. Else revert `InvalidPrice` (`:370-379`).

Freshness compares the observation's own timestamp with `now`. A fallback publication is accepted only if its
stamp is not older than the stored one and at most 60 s ahead of the block (`OraclePusher.sol:18`, `:62-63`).

The transaction pin. A state-changing read (`fetchPrice`, `tryFetchPrice`) stores the Stork observation it saw in
transient storage, and every later read of that feed in the same transaction, view or not, uses the pinned
observation instead of Stork (`LibStorkFeed.sol:356-367`, `:390-396`, `:290-292`). The fallback and the policy are
not pinned. Consequences:

- Within one transaction the Stork input of a market is constant from its first state-changing read. A
  `ValueUpdate` logged later in the same transaction would not be seen by later reads. In the 240 recorded blocks
  (26,708,334 to 26,708,573) no transaction carries both a Stork log and any of `PlaceOrder`,
  `SnapshotPremiumIndex`, `OracleData`, `PerpsImpactPricesUpdated`, `PerpsPremiumEmaUpdated`, so the case did not
  occur; Stork is updated by its own transactions.
- An `eth_call` of a view at a block has no pin and reads Stork's value at the end of that block.

Halt logic (`updateHalt`, `LibStorkFeed.sol:147-185`) decides `halted` from the source deviation between Stork
and the fallback and from the block-EMA breaker (`libraries/oracles/LibFeedEma.sol:37-73`). It runs on a fallback
publication and on the three feed configuration calls (`OraclePusher.sol:66`, `LibStorkFeed.sol:93`, `:116`,
`:128`). A mirror does not need to reproduce it: the result is the `FeedHaltUpdated` event. On mainnet both
triggers are off for the two feeds of market 1 (`getFeedConfig` = `(0, 0)`, `getFeedEma` deviation 0), so no halt
can occur there until that changes.

### 2.3 The mark

`OraclePerps.sol:66-97`, `:171-206`; `LibMarkPrice.sol:82-89`, `:119-125`:

```solidity
uint256 p1 = uint256(FixedPointMathLib.max(int256(indexPrice) + s_market.ema.premiumEma, 0));
uint256 p2 = FixedPointMathLib.avg(impactBidPrice, impactAskPrice);
return LibMarkPrice.median3(p1, p2, externalPrice);
```

With `I = price(index feed, now)` and `E = price(external mark feed, now)`:

- `bid = storedBid == 0 ? I : storedBid`, `ask = storedAsk == 0 ? I : storedAsk`.
- `p1 = max(I + premiumEma, 0)`, `p2 = floor((bid + ask) / 2)`, `p3 = E`.
- `mark = clamp(p3, min(p1, p2), max(p1, p2))`, the median of the three.

No rounding other than the floor of `p2`. If either feed read reverts, the mark reverts; there is no partial
answer. `fetchPerpsPrices` returns `(I, mark, bid, ask)` with the normalized impact prices (`OraclePerps.sol:171-181`).

`fetchPerpsMarkPrice` / `fetchPerpsPrices` pin both feeds and write nothing else; `getPerpsMarkPrice` /
`getPerpsPrices` are the same computation as views (`OraclePerps.sol:59-97`). Neither samples the EMA.

### 2.4 The premium EMA sample

Needed only to predict or to audit `PerpsPremiumEmaUpdated`; the stored value is in the event.

`syncPremiumEMA` (`LibMarkPrice.sol:41-69`) runs from an impact push with `samplePremium` and from the keeper call
`syncPerpsOracleData` (`OraclePusher.sol:48`, `OraclePerps.sol:225-231`). It writes only if all of:

1. Due (`:72-78`): `timeConstantSeconds != 0` and (`lastPremiumUpdate == 0` or `now > lastPremiumUpdate` and
   `now - lastPremiumUpdate >= minUpdateInterval`).
2. `ordersManager.getEpochsBehind(perps, marketId) == 0`: the book has no uncleaned expired epoch (`:50`).
3. The index is available: `tryFetchPrice` (`LibStorkFeed.sol:324-332`), which is section 2.2 returning "no price"
   instead of reverting. A halted or unbound index skips the sample.

Then (`LibMarkPrice.sol:55-66`, `:93-109`), with `bid`, `ask` normalized as in 2.3 from the stored impact prices
at that moment:

```
premium  = floor((bid + ask) / 2) - I                                   (signed)
maxDev   = floor(I * maxPremiumBps / 10_000)
sample   = clamp(premium, -maxDev, +maxDev)
if lastPremiumUpdate == 0:  value = sample
else:
    dt     = now - lastPremiumUpdate                                    (> 0 by condition 1)
    decay  = expWad(-floor(dt * 1e18 / timeConstantSeconds))
    value  = trunc0((premiumEma * decay + sample * (1e18 - decay)) / 1e18)
premiumEma := int96(value);  lastPremiumUpdate := now;  emit PerpsPremiumEmaUpdated(marketId, value)
```

Condition 2 depends on the expiry queue and on `now`; it is not announced. A mirror cannot predict that a sample
will happen, only verify one that did.

### 2.5 Impact prices

The order book computes them and pushes them to the oracle; the oracle only stores what it is given.
`impact price of a side = floor(filledNotional * 1e18 / filledSize)` over a walk from the best price until
`impactNotional` of quote is consumed, 0 when the side is empty
(`libraries/order-book/price-level-queue/LibPriceLevelQueue.sol:708-722`; the walk itself was not read).
`impactNotional = (impactNotionalBaseUsdc == 0 ? 500e18 : impactNotionalBaseUsdc * 1e18) * maxLeverage`
(`libraries/order-book/LibImpactPricePush.sol:158-165`, `LibConstant.sol:62`); on mainnet market 1 the pair is
`(50, 50)`, so 2,500 USDC.

Two kinds of push (`LibImpactPricePush.sol:39-74`):

| Kind | Call sites | Samples the EMA | Oracle call when no side moved | On oracle failure |
|---|---|---|---|---|
| `push` | end of `placeOrder` (`protocols/order-book/OrdersManager.sol:111-113`), end of a post-only batch (`:298`), reduce-only rebalance (`:467`), expiry cleanup (`protocols/order-book/extensions/ExpiryOrderCleaner.sol:45`), config sync (`protocols/order-book/extensions/OrderBookViews.sol:165`, `:313`) | Yes | Yes, with `sides = 0` | Revert |
| `flush` | `cancelOrders` (`OrdersManager.sol:165`), settlement (`protocols/order-book/extensions/PendingSettlementCleaner.sol:269`) | No | No call | `ImpactPricePushFailed(protocol, marketId)`; the oracle keeps the old value (`LibImpactPricePush.sol:69-73`) |

The call sites outside `OrdersManager.sol:84-166` and `:249-299` are search hits only.

`PerpsImpactPricesUpdated` is emitted only when `sides != 0` (`OraclePusher.sol:35-47`), and then with both stored
prices, the unpublished side unchanged. So a placement that did not move the top of the book emits no oracle
event at all, unless it sampled the EMA. Order inside one push: the impact write and its event, then the sample
and its event (`OraclePusher.sol:35-48`); the sample sees the new impact prices.

A side is recomputed only when the transaction touched a level at or better than where the last walk ended
(`LibImpactPricePush.sol:79-108`, `:150-155`). The stored price is therefore the exact walk result at all times,
by the argument in the library header (`:18-23`); that argument was not re-derived here. A mirror takes the
values from the event and does not need the walk.

### 2.6 Order of oracle events around a placement

One single placement (`protocols/exchanges/perps/engine/PerpsManager.sol:322-348`,
`LibPerpsOrders.sol:43-63`, `libraries/exchanges/perps/engine/LibPerpsRiskState.sol:36-52`):

1. Settlement of the user's pending fills in the market (`PerpsManager.sol:333`): chunk events, then a `flush`,
   which may emit `PerpsImpactPricesUpdated`.
2. `UpdateLeverage` if unset (`:339`).
3. `beginPlacement`: funding snapshot (may emit `SnapshotPremiumIndex`, `SettleFundingRate`; it reads the oracle
   through `fetchPerpsPrices` and pins the feeds, `libraries/exchanges/perps/funding-rate/LibFundingObservation.sol:23`),
   then `fetchPerpsMarkPrice`, cached for the placement (`LibPerpsRiskState.sol:46-50`). This is the placement
   mark. No event.
4. Admission, then the book: expiry cleanup, matching, `PlaceOrder` (R§4.1 steps 5 and 6).
5. `push` (`OrdersManager.sol:111-113`): `PerpsImpactPricesUpdated` if a side moved, `PerpsPremiumEmaUpdated` if
   sampled.
6. Back in the perps manager: the gap write if the order rested (`LibPerpsOrders.sol:201`), flush events,
   reduce-only rebalance (another `push`).

No oracle write lies between step 3 and the `PlaceOrder` log: the only writers of the price and EMA words are
`onPerpsImpactPriceUpdate`, `setPerpsFeeds`, `configurePerpsMarkOracle`, the feed policy mirror and
`syncPerpsOracleData`, and the book calls the first only at step 5. So:

> The placement mark of an order is the mark of 2.3 computed from the mirrored oracle state as it stands at that
> order's `PlaceOrder` log, with `now` = the block's timestamp and the Stork values as of the transaction's first
> read.

Derived from the call order above, and confirmed on 16 traced single placements (2.10). By the same call order
it holds for the post-only batch path: the batch fetches one mark before the first order and pushes once after
the last (`LibPerpsOrders.sol:101`, `OrdersManager.sol:266-298`), so the oracle state at each of its `PlaceOrder`
logs is the pre-batch state. No batch was available to test that.

### 2.7 What depends on the clock, and what no event carries

| Input | Depends on | Carried by an event |
|---|---|---|
| Stork value of a feed | Stork | `ValueUpdate` |
| Which observation is served (Stork, fallback, none) | `now` against `timestampNs` and the feed's limit | No. Needs the block timestamp, which the indexer has per block |
| The Stork value pinned in a transaction | Position of the first read in the transaction | No. Equal to the latest `ValueUpdate` before the transaction unless one transaction carries both (2.2) |
| Fallback observation, halt, fallback-only, limit | Oracle state | `FallbackPriceUpdated`, `FeedHaltUpdated`, `FeedFallbackOnlyUpdated`, `FeedConfigured` |
| Feed binding of a market | Oracle state | `PerpsFeedsConfigured` |
| Impact prices | Book | `PerpsImpactPricesUpdated` |
| `premiumEma` | Sample time, book, index | `PerpsPremiumEmaUpdated` (value); the sample time is the log's block timestamp |
| Whether a sample happens | `now`, `getEpochsBehind`, index availability | No (not needed for the mark) |
| The placement mark | All of the above at step 3 of 2.6 | No. `OracleData(marketId, markPrice, indexPrice)` is emitted only by `syncPerpsOracleData` (`OraclePerps.sol:230`) |

State as of the first reduced block (bootstrap): both words of each market, the policy word and price id of each
bound feed, the Stork word of each bound feed. `docs/audit/bootstrap-fields.md:52` lists them.

### 2.8 Views

All on the oracle (`config/mainnet.toml` `oracle`).

| View | Returns | Line |
|---|---|---|
| `getPerpsMarkPrice(marketId)` | The mark of 2.3 | `OraclePerps.sol:90-97` |
| `getPerpsMarkPrices(uint256[] marketBitmaps)` | Marks of the set bits, ascending market id, one Stork query | `:100-120` |
| `getPerpsPrices(marketId)` | `(index, mark, bid, ask)`, impact prices normalized (empty = index) | `:80-87` |
| `getPerpsImpactPrices(marketId)` | Stored impact prices, 0 = empty; never reverts | `:209-214` |
| `getPerpsIndexPrice(marketId)`, `getPerpsExternalMarkPrice(marketId)` | `I`, `E` of 2.2 | `:43-48`, `:217-222` |
| `getPerpsMarkEMAState(marketId)` | `(premiumEma, lastPremiumUpdate)` | `:261-266` |
| `getPerpsMarkOracleConfig(marketId)` | `(timeConstantSeconds, minUpdateInterval, maxPremiumBps)` | `:253-258` |
| `getPerpsIndexPriceId`, `getPerpsMarkPriceId` | Bound price ids | `:20-31` |
| `getFallbackPrice(priceId)`, `getFeedConfig(priceId)`, `isFallbackOnly(priceId)`, `getFeedEma(priceId)` | Feed policy | `protocols/oracles/extensions/OracleFeed.sol:47-76` |
| `getMarkPrice`, `getIndexPrice`, `getMarkEMAState`, `getMarkOracleConfig` | Pre-V3 names, forwarding | `protocols/oracles/extensions/OracleLegacy.sol:14-57` (search hit only) |

A view called at block `N` uses `N`'s timestamp and the state at the end of `N`. It answers "the mark at the end
of block N", not the mark any transaction of `N` saw.

### 2.9 Prior art: the risk bot replica

`risex-risk-bot`, branch `tudo/riskbot-rust`, `riskbot/src/replica/`, written against contracts `82b1a5421`
(v0.1.29).

`git diff 82b1a5421 v0.1.30` over the oracle paths (`src/libraries/oracles`, `src/protocols/oracles`,
`src/interfaces/oracles`, `src/libraries/storages/oracles`, `src/libraries/order-book/LibImpactPricePush.sol`)
changes six files (`IRISExOracle.sol`, `LibFeedSlots.sol`, `LibPerpsFeed.sol`, `LibStorkFeed.sol`, `OracleFeed.sol`,
`OraclePerps.sol`). `LibMarkPrice.sol`, `LibFeedEma.sol`, `LibImpactPricePush.sol`, `OraclePusher.sol`,
`LibOracleMigration.sol` and both storage files are identical; in `OraclePerps.sol` only a comment of `_queryPair`
changed.

| Change in v0.1.30 | Where | Effect on the replica |
|---|---|---|
| Default freshness limit 15 s to 150 s | `LibStorkFeed.sol:28` | `layout.rs:67` has `DEFAULT_MAX_AGE_SECS = 15`: stale. Also its tests (`layout.rs:556-557`, `:588`) and comments (`core.rs:208`, `:250`). It matters on mainnet: the feeds of market 1 are configured `(0, 0)` and the price word holds limits of 150 |
| Fallback-only feeds: `FeedState.fallbackOnly`, `setFallbackOnly`, `isFallbackOnly`, `FeedFallbackOnlyUpdated`; a zero read limit now means halted or fallback-only; `tryFetchPrice` serves the fallback for a fallback-only feed | `IRISExOracle.sol:38-40`, `:107`; `LibStorkFeed.sol:122-130`, `:268`, `:289`, `:329`, `:346-352`, `:400-413` | Already handled in `core.rs:64`, `:253-255`, `:557-560`, `:593`, `:601-611` and `layout.rs:45`, although both file headers still say v0.1.29. Not checked: that the replica's EMA-sample check serves the fallback for a fallback-only index |
| Compiled feed slots 74 to 96 | `libraries/oracles/LibFeedSlots.sol:19` | None for a replica keyed by price id |

`model.rs` itself (the EMA update, the gate, `median3`, `mark`, `exp_wad`) matches v0.1.30 line for line:
`ema_update` is `LibMarkPrice.sol:93-109` with the gate of `:72-78`, `mark` is `OraclePerps.sol:196-206` with
`LibMarkPrice.sol:82-89`. Nothing in it is stale. Two properties worth keeping: it takes the sample time from the
event instead of predicting the gate (`core.rs:25-29`), and it reads the Stork value at mapping slot 3
(`layout.rs:63-65`, word = `quantizedValue << 64 | timestampNs`).

### 2.10 Checks made on mainnet for this document

Archive RPC, block 26,812,400 unless noted.

| Check | Result |
|---|---|
| `getPerpsMarkPrice` and `getPerpsPrices(...).markPrice` against `median(max(I + ema, 0), floor((bid + ask) / 2), E)` from `getPerpsPrices`, `getPerpsMarkEMAState`, `getPerpsExternalMarkPrice`, markets 1, 2, 16 | Equal, all three (the median was `p1` each time) |
| Mark config of markets 1, 2, 16 | `(480, 10, 50)`: time constant 480 s, interval 10 s, clamp 0.5% |
| Price word of market 1 at `P + 2` | `bid`, `ask` equal `getPerpsImpactPrices`; feed slots 1 and 2; both read limits 150 |
| EMA word of market 1 at `P + 3` | Fields equal `getPerpsMarkEMAState` and the config |
| Feed 1 at `F + 4`, `F + 5` | Price id `keccak256("BTCUSDC")`; fallback price and timestamp equal `getFallbackPrice`; `registered` set |
| Stork word `keccak256(id . 3)` for the BTC index id | Low 64 bits equal the getter's `timestampNs`, the rest its value; `getPerpsIndexPrice(1)` equals that value (age 2 s) |
| Fallback feed | Published continuously: the stored stamp was 15 s before the block |

Replay of the 240 recorded blocks 26,708,334 to 26,708,573 (`recordings/`), with a throwaway script that keeps
the oracle state of 2.1 from `ValueUpdate`, `PerpsImpactPricesUpdated` and `PerpsPremiumEmaUpdated` only, in log
order, and starts with no state:

| Check | Result |
|---|---|
| `OracleData.markPrice` and `.indexPrice` against 2.3 at that log | 23,987 equal, 0 different |
| `PerpsPremiumEmaUpdated.premiumEma` against 2.4 (with a port of `expWad`), `dt >= minUpdateInterval` | 1,180 equal, 0 different |
| Not checked | 1,453 `OracleData` and 68 samples that came before every input of their market had appeared in the window; 504 events of market 24, whose feed ids were not fetched; market 13 has an unset mark config and never samples |
| Placement mark: the value the oracle returned to the perps manager's `fetchPerpsMarkPrice` call (`callTracer`) against 2.3 at the order's `PlaceOrder` log, 16 transactions sampled at random | 16 equal, 0 different |
| Stored `restingGaps` after a resting placement (prestate tracer, pre and post) against 4.3, sizes not mirrored so either outcome of the re-base was accepted, 40 placements sampled at random | 40 consistent, 0 different. 30 orders had no adverse gap and left their side unchanged; 9 had one smaller than the gap already stored, which was kept; 1 had one larger, and the slot holds exactly `price - mark`. No re-base to zero occurred in the sample |

Margin, at block 26,708,573, for five Cross accounts taken from small makers of the window (user ids 15400,
15989, 17463, 19136, 19806): `im`, `mm`, `unsettled` and `usage` of 5.1 folded by hand from `getPosition`,
`getLeverage`, `getMarketConfig`, `getPerpsMarkPrice`, `getRestingGaps` and the book's `getOpenOrders` /
`getOrder` / `getOrderFlags`, against `getTotalCrossInitialMargin`, `getTotalCrossMaintenanceMargin`,
`getTotalCrossUnsettledUsdc`, `getTotalIsolatedMarginUsage`. All twenty numbers equal. The sample covers a position
with no order, orders with no position in two markets, positions in two markets, and one account with a
position, 19 open orders and a non-zero ask gap (skew and reserve both in play). It does not cover an Isolated
market (`usage` was 0 for all five), pending chunks, the balances of 5.2 or the liquidation predicates.

Limits of the replay: each of the 20,127 transactions with a checked `PlaceOrder` has exactly one, so bundles and
the post-only batch path were not exercised; the script always served the Stork value and never differed, so no
mark of the window came from the fallback and that branch of 2.2 was not exercised. The script is not kept in the
repository.

## 3. Where the mark is consumed

"Carried" means the event of the path already holds the result, so a reducer of settled state does not need the
mark there.

| Path | What reads the mark | Result in an event | Mark needed to reduce |
|---|---|---|---|
| Funding snapshot | Not the mark: index and normalized impact prices from `fetchPerpsPrices` (`LibFundingObservation.sol:19-38`); `fundingPayment = sMulWad(rate, index)` | `SnapshotPremiumIndex` (premium, index, both impact prices), `SettleFundingRate` (rate, new accumulated, index) (R§2.13) | No |
| Placement: match band | `minMatchPrice`, `maxMatchPrice = floor(mark * (1e6 -/+ band) / 1e6)` (`LibPerpsOrders.sol:503-528`) | The fills (`OnTakeLevel`) | No |
| Placement: admission and the check after the trade | `markForValuation`, live marks of other markets (`libraries/exchanges/perps/engine/margin/LibPerpsMargin.sol:393-455`, `:147-214`) | Success or revert only | No |
| Placement: resting gap | The placement mark (`LibPerpsMargin.sol:586-589`) | Not carried | Yes (section 4) |
| Maker settlement of an Isolated position | The stored gap, not the mark (`libraries/exchanges/perps/engine/trade/LibPerpsTradeSettlement.sol:236-255`) | Not carried | Through the gap |
| Liquidation: eligibility and zero price | Live mark (`libraries/exchanges/perps/engine/risk/LibPerpsLiquidation.sol:66-79`) | The order's limit and the surcharge allocation reach the state through `OnTakeLevel.liquidationFee` (R§2.1, R§2.7) | No |
| Takeover, ADL | Live mark for the zero price | `MatchOtcOrder.price` (R§2.3) | No |
| `updateIsolatedPositionMarginBalance` | Live mark for the free-margin check (`libraries/exchanges/perps/engine/margin/LibPerpsPositionMargin.sol:196-212`, search hit only) | `UpdateIsolatedPositionMarginBalance.newBalance` | No |
| `updateLeverage` | Live mark for the coverage check (`LibPerpsMargin.sol:227-271`) | `UpdateLeverage` | No |
| Force-cancel of stale orders | Live mark and the stored gap (`protocols/exchanges/perps/engine/extensions/PerpsRiskManagement.sol:203-237`) | `CancelOrder`, `ForceCancelOrders` | No |
| `backfillRestingGaps` | `fetchPerpsMarkPrice` (`PerpsRiskManagement.sol:122`) | `RestingGapsBackfilled.gaps` | No |
| Risk resolution | Live marks; an adverse mark for partial sizing (`libraries/exchanges/perps/engine/risk/LibPerpsRiskCandidates.sol:273-288`, search hit only) | `RiskResolution.balance`, `.maintenanceMargin`, and the fill events | No |
| Withdrawal | Marks of Cross markets through the withdrawable amount (`protocols/exchanges/perps/collateral/CollateralManager.sol:284`, `:545-555`) | `WithdrawnCollateral.amount` | No |

The only settled-state field that needs the mark is `restingGaps`, and through it the Isolated maker credit. The
rest of the mark's use is for what the risk bot wants to predict: margin and liquidatability (section 5).

## 4. Resting gaps

### 4.1 Definition and storage

```solidity
struct RestingGaps { uint128 bid; uint128 ask; }
struct TradingAccount { Position position; OrderRisk orderRisk; RestingGaps restingGaps; }
```

(`IPerpsAccount.sol:158-171`.) One per (market, user), at `TA[m][u] + 3`, `bid` in the low 128 bits. Checked on
mainnet: for user 2400 in market 1 the slot holds `0x1ab57ff03e7c5f28` and `getRestingGaps` returns
`(1924585085587971880, 0)`.

Meaning: per side, the largest adverse distance between a resting order's limit price and the mark at the time
that order was placed, since the side last had no resting size. `adverseGap` (`LibPerpsMarginMath.sol:47-53`):

```
buy :  gap = max(price - mark, 0)        a bid above the mark
sell:  gap = max(mark - price, 0)        an ask below the mark
```

Exact integers, no rounding. `price = priceTicks * stepPrice` (`LibPerpsOrders.sol:426`).

### 4.2 Writers

Every write of `restingGaps` in `src/` (search for `restingGaps` over the tag: three assignments):

| # | Site | When | Event |
|---|---|---|---|
| 1 | `LibPerpsOrders.sol:201` | A single placement whose order rested (`orderId.isRestingOrder()`, `:198`) | None |
| 2 | `LibPerpsOrders.sol:115` | A post-only batch in which at least one order rested | None |
| 3 | `PerpsRiskManagement.sol:144` | `backfillRestingGaps(account, marketId)`, keeper | `RestingGapsBackfilled(account, marketId, gaps)` (`:145`), the stored struct |

Nothing else writes it. In particular: cancel, expiry, reduce-only adjustment, taker fill, maker settlement,
liquidation, takeover, ADL, margin-mode change and leverage change leave it as it is. A gap can stay non-zero
with no order on the book: user 2400 above has `bid = 1.92e18` and an order-risk summary with zero open steps and no
reduce-only flag (`TA[1][2400] + 2` = `0xc0 << 248`), at block 26,812,400.

### 4.3 Single placement

Admission stages the struct; completion stores it if the order rested.

Staging runs whenever the order may rest, that is `timeInForce` is GTC or GTT (`LibPerpsOrders.sol:433-434`), in
both margin modes (`LibPerpsMargin.sol:406-408` Cross; `:515`, `:525-528` Isolated; a post-only IOC is staged too
but never rests). `_stage` and `_liveGaps` (`LibPerpsMargin.sol:575-618`):

```solidity
stage.staged = _liveGaps(s_account, buySize, sellSize);
bool isBuy = admission.side == IOrdersManager.OrderSide.Buy;
uint256 storedSide = isBuy ? stage.staged.bid : stage.staged.ask;
uint256 stagedSide = FixedPointMathLib.max(
    storedSide,
    LibPerpsMarginMath.adverseGap(isBuy, admission.price, LibPerpsRiskState.markForValuation(account.marketId))
);
if (isBuy) stage.staged.bid = stagedSide.toUint128();
else stage.staged.ask = stagedSide.toUint128();
```

As a rule, with `B`, `S` the account's effective resting buy and sell size in the market before this order (4.6),
`g` the stored struct, `mark` the placement mark (2.6):

```
bid' = (B != 0 ? g.bid : 0)
ask' = (S != 0 ? g.ask : 0)
if order is a buy :  bid' = max(bid', max(price - mark, 0))
else              :  ask' = max(ask', max(mark - price, 0))
if the order rested:  restingGaps := (bid', ask')          both sides, one SSTORE
```

Points that are easy to get wrong:

- The other side is written too. A resting buy placed while the account has no resting sell sets `ask := 0`.
- "Rested" is the id returned by the book (R§1.4): a GTC order that fills completely, or a post-only order that
  would cross, writes nothing, and the stored struct keeps its old value, stale sides included.
- `mark` is the placement mark even if the order first traded as a taker and moved the book. `B` and `S` are
  from before the order too (4.6).
- The write is at completion (`LibPerpsOrders.sol:198-201`), after the `PlaceOrder` log and the push events,
  before the taker flush events. No settlement chunk can lie between the admission and the write.

### 4.4 Post-only batch

Taken only when every order is a post-only, non-reduce-only GTC limit with no builder, the batch has no builder
fee, the position is Cross, and one margin bound covers the batch (`PerpsManager.sol:412-431`, `:458-461`;
`LibPerpsOrders.sol:66-81`, `:104-109`). Otherwise the orders run as single placements. An Isolated account never
takes this path, so it never affects the Isolated credit.

`stagePostOnlyBatchGaps` (`LibPerpsMargin.sol:107-130`): start from `_liveGaps` at the pre-batch sizes
(`:486`), then for each order of the batch that rested, ratchet its side with `adverseGap(side, price, mark)` at
the one pre-batch mark; store once if any rested (`LibPerpsOrders.sol:113-115`).

Difference from running the same orders one by one: a side that becomes empty in the middle of the batch (the
source names self-trade prevention, `LibPerpsMargin.sol:117-118`) keeps its pre-batch gap instead of restarting
from zero. Otherwise the two give the same struct when the mark does not move between orders. A mirror that
applies 4.3 at each `PlaceOrder` log reproduces the batch except in that corner; telling the two paths apart from
logs alone was not solved here (section 8, item 6).

### 4.5 Which mark and which sizes: the rule in log terms

For a `PlaceOrder` log with a resting id, owner `u`, market `m`:

- `mark`: the quote of 2.6. Apply every oracle and Stork event up to this log, then compute 2.3 with the block
  timestamp. The `PerpsImpactPricesUpdated` / `PerpsPremiumEmaUpdated` that follow the log belong to the push
  after the order and must not be applied first.
- `B`, `S`: the account's sizes at admission, which is before the book call. Logs of the same book call that
  precede `PlaceOrder` have already changed the mirror: `CancelOrder` of expired orders (the cleanup at
  `OrdersManager.sol:98`) and of self-trade makers (R§4.1 step 5). If any of them removed an order of `u` in `m`,
  its open steps have to be added back for this computation. The orders of other users do not matter.

The second point is derived from the call order (`LibPerpsOrders.sol:57-58`: `admit` precedes `submit`) and was
not tested. It only changes the result when the removed order was the last one on its side.

### 4.6 Effective resting size

`B` and `S` come from the admission fold's load of the target market with full order risk
(`LibPerpsMargin.sol:452-453`, `:527`, `:662`;
`libraries/exchanges/perps/engine/projection/LibDeferredMarketProjection.sol:54-141`):

- ordinary (non-reduce-only) orders: the order-risk summary's open steps times `stepSize`, less the pending
  fills of ordinary orders (`:84-95`, `:196-225`), or, without a summary, the book's projected open steps
  (`protocols/order-book/extensions/OpenOrderViews.sol:287-309`);
- plus reduce-only orders: their projected open size (`LibDeferredMarketProjection.sol:139-140`).

Both routes count the same thing: the sum, over the user's orders on that side, of the steps still open after
the pending fills, times `stepSize`, reduce-only orders included. The queue mirror has that number (Q§1.9,
Q§4.1). At a placement the user's pending fills in the target market were settled a moment earlier
(`PerpsManager.sol:333`), so projected and stored coincide. The equality of the summary route and the book route
is derived (section 5.7 describes the summary); for the gap only "zero or not" matters.

An Isolated account whose target market is not active (no position, no order) is not visited by the fold, and
`B = S = 0` (`LibPerpsMargin.sol:493-498`); that agrees with the book.

### 4.7 Backfill

`backfillRestingGaps` (`PerpsRiskManagement.sol:111-146`): settle the account's pending fills, fetch the mark,
then start from the stored struct (no rebase) and ratchet each side with `adverseGap` of every order that still
has open steps. The event carries the struct that was stored. A mirror assigns it. No such event was seen since
the upgrade (`docs/audit/2026-11-event-completeness.md:198`).

### 4.8 The Isolated maker credit, end to end

At each maker chunk (`LibPerpsTradeSettlement.sol:169-178`, `:236-255`), after `applyFill` of the chunk (R§2.2):

```
if position.marginMode != Isolated: nothing
sizeAfter = position.size                                   (after the chunk)
if sizeAfter == 0: nothing                                  (a close keeps nothing)
sizeBefore = maker bought ? sizeAfter - claimSize : sizeAfter + claimSize
gap  = maker bought ? restingGaps.bid : restingGaps.ask     (stored value, read now)
if gap == 0: nothing
kept = (sizeBefore * sizeAfter < 0) ? |sizeAfter| : claimSize
isolatedUsdcBalance += ceil(gap * kept / 1e18)              (checked, toUint112)
```

(`LibPerpsMarginMath.sol:73-82`; `mulWadUp`.) An increase or a partial reduction credits the whole chunk, a flip
only the new leg, a close nothing. `sizeBefore * sizeAfter < 0` is false when `sizeBefore == 0`, so an opening
chunk credits `claimSize`. The collateral balance is not touched: the isolated balance is an earmark (R§2.0), and
the amount was already counted in Isolated usage as reserve (5.3).

Multi-chunk drain (Q open question 4). Settlement reads the gap at each chunk; projection reads it once before
the loop (`LibDeferredMarketProjection.sol:187`, `:207`, `:237-242`). The three writers of 4.2 are reachable only
from a placement's completion and from the keeper backfill. A cleaner call runs
`PendingSettlementCleaner` to `PerpsManager.onSettleMakerChunk` to `LibPerpsTradeSettlement.onSettleMakerChunk`,
whose writes are the position, the collateral credit, the order-risk release (`LibPerpsOrderRiskBook.onRemove`,
which writes `orderRisk` and the account root only,
`libraries/exchanges/perps/engine/margin/LibPerpsOrderRiskBook.sol:80-98`) and the fee pool. None is a gap
write. So the gap does not change between the chunks of one call, and per-chunk reading equals reading once.
Across calls in one transaction a gap write can lie between two drains of the same maker (two items of a
batch); applying each write at its `PlaceOrder` log orders them correctly, because every item settles before it
admits (`PerpsManager.sol:333`, `:456`).

What the mirror needs to make `Inexact::IsolatedMakerCredit` exact (`crates/risex-state/src/reduce.rs:314-316`):
the maker's stored struct at the chunk, that is the result of the last write before it. With 4.3 to 4.7 mirrored,
that is a lookup.

### 4.9 Recoverability from events: summary

| Value | From events | How |
|---|---|---|
| Gap after a backfill | Carried | `RestingGapsBackfilled.gaps` |
| Gap after a resting placement | Recomputed | 4.3 with the mark of 2.6 and the sizes of 4.5 |
| Gap at a chunk | Lookup | Last written value |
| The credit | Recomputed | 4.8 |

The placement mark is the only input not present in any log of the transaction. The write itself reveals it
after the fact: when the order has an adverse gap larger than what its side kept, the stored gap equals
`|price - mark|`, so the storage diff of `TA[m][u] + 3` gives the mark exactly (section 6).

## 5. Margin

### 5.1 The portfolio fold

Every margin number is one fold over an account's markets,
`libraries/exchanges/perps/engine/projection/LibDeferredPortfolioProjection.sol:142-198`. A caller names the facts
it wants (`:33-52`); the sums are (`IPerpsAccount.sol:62-70`):

| Fact | Summed over | Per market |
|---|---|---|
| `pnl` | all active markets | PnL realized by replaying the pending maker chunks (Q§4.2) |
| `funding` | Cross markets | `sMulWad(accumulated - lastFundingPayment, size)` (`LibPerpsMarginMath.sol:130-136`) |
| `unsettled` | Cross markets | `sMulWad(size, mark) + quoteAmount` (`:114-119`) |
| `usage` | Isolated markets | `isolatedUsdcBalance + floor(orderNotional * 1e18 / levWad) + reserve` (`LibDeferredPortfolioProjection.sol:155-162`) |
| `im` | Cross markets | `ceil(skew * mark / levWad) + reserve` (`:177-184`) |
| `mm` | Cross markets | `ceil(skew * mark / maintenanceMarginFactor)` (`:185-189`) |
| `positionMm` | Cross markets | `ceil(|size| * mark / maintenanceMarginFactor)` (`:191-197`) |

with, per market:

- the position: the projected one, pending chunks applied, credit included, leverage defaulted to the market
  maximum when unset (Q§4.2; `LibDeferredMarketProjection.sol:62`);
- `levWad = leverage * 1e18`;
- `skew = max(|size + buy|, |size - sell|)`, written out by sign in `skewSize` (`LibPerpsMarginMath.sol:173-191`),
  `buy`, `sell` the effective resting sizes of 4.6;
- `reserve = ceil(gap.bid * buy / 1e18) + ceil(gap.ask * sell / 1e18)`, each side rounded on its own, zero when
  both sizes are zero (`LibPerpsMarginMath.sol:59-65`, `LibDeferredPortfolioProjection.sol:201-208`). It uses the
  stored gaps as they are, not the re-based ones of 4.3;
- `orderNotional`: the sum over the user's ordinary open orders of `floor(openSize * price / 1e18)` (5.7).

`ceil` here is `fullMulDivUp` (`LibPerpsMarginMath.sol:145-168`). `sMulWad` truncates toward zero, so a negative
unrealized PnL is rounded toward zero.

Market sets (`LibDeferredPortfolioProjection.sol:214-251`): the account's active markets are the union of two
bitmaps in `Portfolio` storage; "Cross markets" and "Isolated markets" are that union filtered by the stored
margin mode of each position. A market is active when its stored position is non-zero or it has an open order
(`LibPerpsOrders.sol:397-408`); the bit can lag (a maker fill that closes a position does not clear it). A lagging
market adds zero to every fact as long as a flat Isolated position has a zero isolated balance (R§2.0); that
last condition was not re-verified.

Prices: a read-only fold reads every mark and funding live (`LibPerpsRiskState.sol:100-103`): `getPerpsMarkPrice`
and the stored `accumulated` (`protocols/exchanges/perps/funding-rate/FundingRateV2.sol:128-133`). The folds
inside a placement mix the cached placement mark of the target with live marks of the other markets
(`LibPerpsRiskState.sol:115-149`); they only decide whether the placement reverts.

### 5.2 Balances

`libraries/exchanges/perps/engine/projection/LibMarginTotals.sol:29-68`, with `stored` the sum of the user's
collateral token balances, WAD (`CollateralManager.sol:559-568`; R§3):

```
collateral     = stored + pnl - funding              total collateral; Cross funding only
crossBalance   = collateral + unsettled - usage      the Cross margin balance
freeCross      = max(crossBalance - im, 0)
withdrawable   = max(min(collateral - usage, freeCross), 0)        (CollateralManager.sol:545-555)
equity         = collateral + sum over all active markets of (sMulWad(size, mark) + quoteAmount)
                            - sum over Isolated markets of sMulWad(accumulated - lastFundingPayment, size)
                                                                   (CollateralManager.sol:596-625)
```

All signed, checked. `equity` values every position at the mark, Isolated ones too, and is not used by any
margin check; `crossBalance` is.

One Isolated position (`LibPerpsMarginMath.sol:202-258`):

```
isolatedBalance = isolatedUsdcBalance + sMulWad(size, mark) + quoteAmount
                  - sMulWad(accumulated - lastFundingPayment, size)
isolatedMm      = ceil(|size| * mark / maintenanceMarginFactor)             orders not counted
isolatedIm      = ceil(|size| * mark / levWad)
healthFactor    = size == 0 ? int256.max : trunc0(isolatedBalance * 1e18 / isolatedMm)
freeIsolated    = max(min(isolatedUsdcBalance, isolatedBalance - isolatedIm), 0)
```

### 5.3 How open orders count

| Scope | Orders enter as | Evidence |
|---|---|---|
| Cross initial margin | `skew` (so an order that offsets the position can lower it) plus `reserve` | `LibDeferredPortfolioProjection.sol:177-184` |
| Cross maintenance margin `mm` | `skew`, no reserve | `:185-189` |
| Cross `positionMm` | Not at all | `:191-197` |
| Isolated usage | `orderNotional / leverage` at the orders' own limit prices, ordinary orders only, plus `reserve` on all resting size, reduce-only included | `:155-162`, `LibDeferredMarketProjection.sol:78-140` |
| Isolated maintenance margin, health, zero price | Not at all | `LibPerpsMarginMath.sol:221-231` |

Reduce-only orders count in `buy` / `sell` (skew and reserve) but not in `orderNotional`.

### 5.4 The liquidation condition

`liquidate` settles the account's pending fills in all its markets first (`PerpsRiskManagement.sol:44-50`,
`protocols/exchanges/perps/engine/PerpsManagerBase.sol:212-218`), then
(`LibPerpsLiquidation.sol:66-79`,
`libraries/exchanges/perps/engine/risk/LibPerpsForcedClose.sol:91-102`, `:138-148`, `:193-205`,
`libraries/exchanges/perps/engine/risk/LibPerpsRiskResolution.sol:62-76`):

| | Balance | Gate margin |
|---|---|---|
| Position in Cross mode | `crossBalance` of 5.2, whole account | `mm` of 5.1: all Cross markets, open orders counted through skew |
| Position in Isolated mode | `isolatedBalance` of that position | `isolatedMm` of that position |

```
unhealthy  :  balance < margin
closeout   :  balance <= trunc0(margin * 666666666666666666 / 1e18)
liquidatable by liquidate()  =  unhealthy and not closeout
```

Not unhealthy reverts `HealthyAccount` / `HealthyPosition`; closeout reverts `AccountMustBeTakenOverByRLP` /
`PositionMustBeTakenOverByRLP`: below two thirds of the margin the path is a takeover, not a liquidation. A flat
Isolated position has margin 0 and a non-negative balance, so it is never unhealthy.

The Cross balance here is built in two passes, total collateral first and then the Cross facts on top
(`LibPerpsForcedClose.sol:193-205`); the number is the same `crossBalance`.

Zero (bankruptcy) price, computed after the gates (`LibPerpsMarginMath.sol:296-312`,
`LibPerpsForcedClose.sol:114-129`), with `w` = `isolatedMm` for an Isolated position and the account's
`positionMm` for a Cross one:

```
term      = floor(mark * floor(|balance| * 1e18 / floor(w * maintenanceMarginFactor / 1e18)) / 1e18)
zeroPrice = clamp((isLong != (balance < 0)) ? mark - term : mark + term, 1, 2^128 - 1)
```

It bounds the liquidation order's limit price (`LibPerpsLiquidation.sol:184-186`) and caps the surcharge (R§2.1).

Other thresholds, for completeness:

- Opening an Isolated position requires `healthFactor >= 1e18` (`LibPerpsMargin.sol:534-549`, `LibConstant.sol:21`).
- Account-wide force-cancel of ordinary orders is allowed when `crossBalance <= im`
  (`PerpsRiskManagement.sol:243-250`).
- A keeper may cancel one resting order when it is stale:
  `adverseGap(side, price, mark) > sideGap + floor(mark * 1e18 / (4 * levWad))`
  (`LibPerpsMarginMath.sol:95-103`).
- Risk resolution works toward `balance >= ceil(margin * (1e6 + buffer) / 1e6)` (`LibPerpsMarginMath.sol:267-272`,
  `LibPerpsRiskResolution.sol:91-96`); its planner was not analysed.

### 5.5 Admission checks at a placement

They decide revert or success and write nothing a mirror needs except the gap (4.3). Outline only; the kinds
(`AddOpenDepth`, `ReducePosition`, `ReplaceCloseDepth`) are assigned in code that was not read.

- Cross (`LibPerpsMargin.sol:393-421`): `incrementalIm = max(IM(skew after) - IM(skew before), 0)` at the
  placement mark (`LibPerpsMarginMath.sol:20-44`), plus the reserve increase for a post-only order; required
  `max(crossBalance - im, 0) >= incrementalIm`, and for a post-only order `crossBalance >= 0`.
- Isolated, opening (`LibPerpsMargin.sol:502-564`): the health factor above, then
  `freeCross >= ceil(size * price / levWad) + reserveIncrease`, then `max(collateral, 0) >= usage + that`.
- After the trade (`LibPerpsOrders.sol:229-243`, `LibPerpsMargin.sol:147-214`): `crossBalance >= 0`, or for a
  Cross account that held or just rested orders `crossBalance - im >= -allowedDeficit`; for Isolated,
  `isolatedBalance >= 0`, collateral covers usage, and the Cross side is not pushed further below `im`. The
  target market is valued at the live mark, which already includes the order's own impact push
  (`LibPerpsRiskState.sol:142-149`).

### 5.6 Inputs of the fold and the events that determine them

| Input | Events |
|---|---|
| Stored position (size, quote, last funding, isolated balance, mode, leverage) | R§2 |
| Pending chunks and the projected position | Q§2, Q§4 |
| Stored collateral | R§3 |
| `accumulated` funding per market | `SettleFundingRate`, `SetDividendYield` (R§2.13) |
| Mark per market | Section 2 |
| `maintenanceMarginFactor`, `maxLeverage`, `stepSize`, `stepPrice` | `OpenMarket`, `UpdateMarketConfig` (R§2.16, R§5.3) |
| Effective resting sizes `buy`, `sell` per market | The queue mirror: `PlaceOrder`, `OnTakeLevel`, `CancelOrder`, `ReduceOnlyOrderAdjusted`, `OnSettleMakerChunk` (Q§2) |
| `orderNotional` of Isolated markets | Same, ordinary orders only (5.7) |
| Resting gaps | Section 4 |
| Active-market set | Derived from positions and orders (5.1) |

### 5.7 Order-risk summaries

What they are: a cache, so that a margin fold does not have to ask the book.

- Leaf, per (market, user), one slot at `TA[m][u] + 2` (`IPerpsAccount.sol:145-156`): `notional` (bits 0-159),
  `buyOpenSteps` (160-199), `sellOpenSteps` (200-239), `flags` (248-255: initialized `0x80`, reduce-only known
  `0x40`, may have reduce-only `0x20`, recheck `0x10`;
  `libraries/exchanges/perps/engine/record/LibPerpsOrderRisk.sol:21-26`). It describes ordinary orders only: the
  rested size not yet released by a removal or a settled chunk. Matched but unsettled steps are still in it.
- Root, per user: the sum of leaf notionals plus one, 0 = unknown
  (`libraries/storages/perps/market/TradingAccountStorage.sol:10-21`, a mapping at root slot `TA + 1`).
- Dirty set, global, not per user: one bit per market with unsettled fills (root slots `TA + 2`, `TA + 3`), set at every
  `OnTakeLevel` (`LibPerpsTradeSettlement.sol:83`) and cleared after a settlement that leaves the market with no
  dirty level (`PerpsManagerBase.sol:178`, `:202`; `LibPerpsOrderRiskBook.sol:166-175`).

Writes of the leaf:

| Write | Site | Trigger in the logs |
|---|---|---|
| Add `unfilledSize / stepSize` steps and `floor(unfilledSize * price / 1e18)` notional | `onAdd`, `LibPerpsOrderRiskBook.sol:47-68`; `LibPerpsOrderRisk.sol:113-126` | `PlaceOrder` with a resting id, ordinary order |
| Release the removed open size and its notional, saturating at 0; all three fields zeroed when both step counts reach 0 | `onRemove`, `LibPerpsOrderRiskBook.sol:80-98`; `LibPerpsOrderRisk.sol:132-157`; called from `libraries/order-book/LibOrderRemoval.sol:76-80` (search hit only) | `CancelOrder` of an ordinary order |
| Release `claimSize` and `floor(claimSize * price / 1e18)` | same `onRemove`, from `LibPerpsTradeSettlement.sol:191-197` | `OnSettleMakerChunk` of an ordinary order |
| Flag changes for reduce-only orders | `LibPerpsOrderRisk.sol:93-110` | `PlaceOrder` / `CancelOrder` / chunk of a reduce-only order |
| Seed from the live book on the first add (only when the user has no deferred work), or seed empty | `LibPerpsOrderRiskBook.sol:233-246` | None of its own |
| Flag learning during a margin walk | `classify`, `LibPerpsOrderRiskBook.sol:189-228`; `LibPerpsOrderRisk.sol:161-167` | None |

A mirror does not need the summary for sizes: `buy` and `sell` are the open steps of the user's orders, which the
queue mirror holds, and the contract falls back to exactly that read when the summary is missing (4.6). It
matters for one number: `orderNotional`. The cached notional is a running sum of per-add and per-release floors;
the live one is a sum of per-order floors (`OpenOrderViews.sol:287-309`). They are equal on an exact grid
(`stepSize * stepPrice` a multiple of 1e18, Q§1.2), where no floor ever rounds. On another grid they can differ
by dust, and the contract uses the cached one while the summary is initialized and the user has no deferred work
(`LibPerpsOrderRiskBook.sol:107-119`, `LibDeferredMarketProjection.sol:82-137`). Markets 1, 2 and 16 are exact
grids (`docs/audit/2026-11-queue-verification.md:117`); the others were not read.

The event audit classed the root and dirty set "Not needed" (`docs/audit/2026-11-event-completeness.md:61`). That
stands. The leaf is needed only for the dust case above and as a storage handle for tests.

### 5.8 Views

`p` = perps manager, `c` = collateral manager. All take the account address; each folds with live prices and
projected positions.

| Number | View | Line |
|---|---|---|
| `stored` | `c.getStoredTotalTokenBalanceInUSDCByUserId(userId)` | `CollateralManager.sol:445-449` |
| `collateral` | `c.getTotalTokenBalanceInUSDC(account)` / `...ByUserId` | `:431-442` |
| `pnl`, `funding` | `p.getProjectedRealizedPnlAndFunding(account)` | `protocols/exchanges/perps/engine/extensions/PerpsCrossMargin.sol:30-36` |
| `unsettled` | `p.getTotalCrossUnsettledUsdc(account)` | `:46-50` |
| `im` (skew and reserve included) | `p.getTotalCrossInitialMargin(account)` | `:39-43` |
| `mm` (skew included) | `p.getTotalCrossMaintenanceMargin(account)` | `:83-87` |
| `crossBalance` | `p.getCrossMarginBalance(collateral, account)` | `:61-67` |
| `freeCross` | `p.getFreeCrossMarginBalance(collateral, account)` | `:70-80` |
| `usage` | `p.getTotalIsolatedMarginUsage(account)` | `protocols/exchanges/perps/engine/extensions/PerpsIsolatedMargin.sol:21-27` |
| `withdrawable` | `c.getWithdrawableUSDC(account)` | `CollateralManager.sol:452-466` |
| `equity` | `c.getAccountEquity(account)` | `:469-487` |
| Projected position, effective leverage | `p.getPosition(marketId, account)`, `p.getLeverage(marketId, account)` | `protocols/exchanges/perps/engine/extensions/PerpsAccount.sol:59-82` |
| Resting gaps | `p.getRestingGaps(marketId, account)` | `:85-91` |
| `orderNotional` of one market; account total | `p.getTotalMarginAccountableOrderNotional(marketId, account)`; `p.getTotalMarginAccountableAccountOrderNotional(account)` | `:94-121` |
| Active markets by mode | `p.getActiveCrossMarkets`, `p.getActiveIsolatedMarkets`, `p.getActiveMarkets` | `PerpsCrossMargin.sol:90-97`, `PerpsIsolatedMargin.sol:30-38`, `PerpsAccount.sol:51-56` |

Two arguments are caller-supplied: `getCrossMarginBalance` and `getFreeCrossMarginBalance` take the total
collateral as a parameter and do not check it. Pass the value of `getTotalTokenBalanceInUSDC` at the same block.

No view exists for: `positionMm`, an Isolated position's balance, maintenance margin or health factor, the
liquidatable flag, the zero price, the per-market parts of any sum. The health of a Cross account is checkable as
`getCrossMarginBalance < getTotalCrossMaintenanceMargin`. An Isolated position is checkable only through its
inputs (`getPosition`, the mark, `accumulated`, the config), or after the fact through
`RiskResolution.balance` / `.maintenanceMargin` (`interfaces/exchanges/perps/engine/extensions/IPerpsRiskManagement.sol:180-189`,
R§2.4).

## 6. Verification design

Same two instruments as the earlier plans: per transaction, `debug_traceTransaction` with the prestate tracer in
diff mode against the mirror after the transaction's logs; per block, views at the block against the mirror at
the end of the block.

### 6.1 Per transaction, from storage

| Mirrored value | Slot (contract) | Compare |
|---|---|---|
| Impact prices | `P + 2m` bits 0-175 (oracle) | Post value equals the mirror; a write with no `PerpsImpactPricesUpdated` is a finding |
| Read limits | `P + 2m` bits 208-239 | Post value equals `halted or fallbackOnly ? 0 : (maxAge or 150)` of each bound feed |
| `premiumEma`, `lastPremiumUpdate` | `P + 2m + 1` bits 0-159 | Value equals the event; timestamp equals the block's; and the sample recomputed by 2.4 equals the event |
| Fallback, halt, limit, fallback-only | `F + 3 + 2s` (oracle) | Post value equals the mirror |
| Stork value | `keccak256(id . 3)` (Stork) | Post value equals the last `ValueUpdate`; a write with no event is a finding (section 8, item 5) |
| Resting gaps | `TA[m][u] + 3` (perps manager) | Post value equals the mirror after 4.3 / 4.4 / 4.7. Pre value equals the mirror before. This is the test of the placement mark and of the size rule of 4.5 |
| Isolated balance | `TA[m][u] + 1` bits 144-255 | Already compared by the reducer verifier; with 4.8 the `IsolatedMakerCredit` exclusions go away |
| Order-risk leaf, if mirrored | `TA[m][u] + 2` | Post value equals the mirror |

`TA[m][u] = keccak256(u . keccak256(m . TA))`. Slots `P + 2`, `P + 3`, `F + 4`, `F + 5`, the Stork word and
`TA[1][2400] + 1..3` were read on mainnet and decode as described (2.10, 4.1).

The feed-slot number `s` of a price id is at `feedSlots[priceId]` (`F + 1` mapping) and in the price word; it is
needed only to locate the policy word.

### 6.2 Per transaction, values that are not storage

The placement mark is transient. Ways to observe it, strongest first:

1. A call trace (`callTracer`): the perps manager's call to `fetchPerpsMarkPrice(uint16)` on the oracle returns
   the placement mark; one call per placement, or one per post-only batch. Compare with the mirror at the
   `PlaceOrder` log. This is the direct test of the quote in 2.6.
2. `OracleData(marketId, markPrice, indexPrice)`: emitted by the keeper's `syncPerpsOracleData`, about 108 per
   block in the recorded window. Compare both values with the mirror at that log, after applying the
   `PerpsPremiumEmaUpdated` that may precede it in the same call.
3. `SnapshotPremiumIndex`: carries the index and the normalized impact prices at that log; `SettleFundingRate`
   carries the index.
4. A gap write whose side was empty before: `mark = price - gap` (buy) or `price + gap` (sell) when `gap > 0`.
5. `RestingGapsBackfilled`, `RiskResolution` when they occur.

### 6.3 Per block, against views

| Mirror at end of block `N` | View at block `N` |
|---|---|
| Mark, index, impact prices per market, with `now` = timestamp of `N` | `getPerpsPrices`, `getPerpsMarkPrices`, `getPerpsImpactPrices`, `getPerpsMarkEMAState` |
| Gaps | `getRestingGaps` |
| Each fact and balance of section 5 | The views of 5.8 |
| Liquidatable (Cross) | `getCrossMarginBalance < getTotalCrossMaintenanceMargin` and the closeout test on the same two numbers |

Only at a block, never per transaction: everything in section 5, because the margin numbers are not stored. A
revert of a mark view (`FeedHalted`, `InvalidPrice`, `FeedNotRegistered`) is itself a value to compare: the
mirror must say "no mark" for the same market at the same block.

Sampling for margin: accounts with an open order or a position in the block, plus every account the block's
events touched; the fold is cheap in the mirror and one `eth_call` per number on the chain.

## 7. What events do not determine

| # | State | Why | Needed for |
|---|---|---|---|
| 1 | The placement mark | Read into transient storage, never emitted (`LibPerpsRiskState.sol:46-50`) | Gap of a resting order; recomputed (2.6) |
| 2 | `restingGaps` after a placement | Written with no event (`LibPerpsOrders.sol:115`, `:201`) | Isolated credit, Cross `im`, Isolated `usage`; recomputed (4.3) |
| 3 | The Isolated credit | Added to `isolatedUsdcBalance` with no event (`LibPerpsTradeSettlement.sol:254`; `docs/audit/2026-11-event-completeness.md:165-166`) | Isolated balance; recomputed (4.8) |
| 4 | Block timestamp | Not in a log | Freshness of the two feeds (2.2); the indexer has it per block |
| 5 | Which Stork observation a transaction pinned | Transient | Only if one transaction updates Stork and reads the oracle (2.2) |
| 6 | Whether an EMA sample will happen | Depends on `getEpochsBehind` | Nothing for the mark |
| 7 | Block-EMA breaker state `emas[s]` | Written with no event (`LibStorkFeed.sol:216`) | Nothing: its output `halted` is emitted |
| 8 | Order-risk seeding and flag learning | Written with no event (5.7) | Nothing, except `orderNotional` dust off an exact grid |
| 9 | Everything in sections 2.1 and 4.1 as of the first reduced block | Past events | Bootstrap; note that a gap can be non-zero for an account with no order (4.2), so the gap slot has to be read for every trading account that is imported, not only for those with orders |

For the contracts team, in order of value to an event-sourced consumer:

1. Emit the stored struct when a placement writes `restingGaps`, with the existing shape
   `RestingGapsBackfilled(account, marketId, gaps)` or a new `RestingGapsUpdated`. Already suggested in the event
   audit (`docs/audit/2026-11-event-completeness.md:170-174`); this document adds that the value depends on two
   things no log carries, the placement mark and the pre-placement side sizes.
2. Emit the existing `UpdateIsolatedPositionMarginBalance` at the maker-settlement credit.
3. Emit the placement mark, for example as a field of `PlaceOrder` or as `OracleData` once per placement. It
   would make item 1 checkable without a trace.
4. `PerpsPremiumEmaUpdated` could carry `lastPremiumUpdate`; today a reset (value 0, time 0) and a sample that
   happens to be 0 (time `now`) emit the same log.

## 8. Open questions

Blocking for an implementation plan:

1. The Isolated credit end to end. Confirmed so far: the placement mark (16 traces) and the gap rule with the
   re-base outcome left free (40 placements, one of which pins the mark exactly). Not run: the full rule with
   mirrored sizes (4.5, 4.6) followed by the credit (4.8) on the 20 `IsolatedMakerCredit` transactions
   (`docs/audit/2026-11-queue-verification.md:29`). That run decides whether the last inexact case closes. No
   re-base to zero was observed, so the branch that lowers a gap is untested.
2. Start state. The oracle mirror and the gaps cannot start from events: each market's two oracle words, each
   bound feed's policy word and Stork word, and the gap slot of every imported trading account have to be read at
   the bootstrap block (section 7, item 9). The inventory lists them; no import exists. Not an unknown, but the
   plan cannot skip it: a maker whose chunks are pending at that block is credited with a gap written earlier.

Not blocking, unverified:

3. Block timestamp inside a shred. Freshness uses `block.timestamp`. If the indexer consumes shreds before the
   block is sealed, the timestamp a transaction saw must be the one the indexer uses. Not investigated. It can
   change a result only when a Stork observation is within one block of its limit (150 s on mainnet).
4. The size rule of 4.5 (add back the user's own orders removed by expiry cleanup or self-trade prevention inside
   the same book call). Derived. Wrong only when such an order was the last on its side.
5. Stork: that every change of a stored value emits `ValueUpdate`, and that a value is replaced only by a newer
   timestamp. Stork's source was not read. Evidence: 23,987 marks of the replay agree with a state built from
   `ValueUpdate` alone.
6. Telling a post-only batch from sequential single placements in the logs, for the corner of 4.4. It concerns
   Cross accounts only, so it affects `im`, never settled state.
7. Equality of the order-risk route and the book route for `buy` / `sell` (4.6), and the dust of `orderNotional`
   on markets that are not exact grids (5.7). Markets other than 1, 2, 16 were not read.
8. A lagging active-market bit adds zero to every fact (5.1): rests on a flat Isolated position having a zero
   isolated balance.
9. Risk resolution, takeover and ADL margin gates beyond the two predicates of 5.4 were not analysed; nor was how
   a placement is classified as `AddOpenDepth`, `ReducePosition` or `ReplaceCloseDepth` (5.5). Neither is needed to
   compute the numbers of 5.1 to 5.4.
10. The impact-price walk and the "untouched side keeps its price" argument (2.5) were not re-derived. A mirror
    that recomputed impact prices from its own book would need them; one that reads the event does not.
11. The halt logic was read but not modelled; the mirror relies on `FeedHaltUpdated`. A halt flips only inside
    calls that emit it, so no silent flip was found.
12. Whether the risk bot replica's EMA-sample check handles a fallback-only index (2.9).
13. Section 5 beyond the five-account check of 2.10: Isolated usage, the balances of 5.2 with pending chunks, the
    liquidation and closeout predicates and the zero price were read from source and not compared with chain
    values. The predicates have no view (5.8).
14. The fallback branch of a feed read, a halted feed and a fallback-only feed (2.2) were read from source; none
    occurred in the recorded window.

Relative to the earlier documents:

- R§5.2 is closed by section 4: the missing input is the placement mark, recoverable by 2.6, subject to open
  question 1.
- Q open question 4 is closed by 4.8: the gap cannot change between the chunks of one settlement call.
- Q§4.2's "Projection reads the gaps once" is therefore not a difference in value.
- `docs/audit/2026-11-event-completeness.md:100` says the risk bot's replica reproduces the mark at zero
  tolerance. Its default freshness limit is still the v0.1.29 one (15 s, 2.9), so on v0.1.30 that holds only
  while no Stork observation is between 15 s and 150 s old.
