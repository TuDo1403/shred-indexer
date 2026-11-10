# Settled-state transitions of RISEx perps, from events (contracts v0.1.30)

Date: 2026-11-10. Audience: the author of the Rust reducer that rebuilds stored perps state from logs, bit-exactly.

Source: risex-contracts at tag `v0.1.30`. Every `file:line` below is a path under that tree's `src/` (the prefix
`src/` is omitted) and was opened for this document. Solady is `0.1.26` at that tag (`foundry.toml:68`); its
helpers are cited as `solady/FixedPointMathLib.sol:line` (`dependencies/solady-0.1.26/src/utils/`).

Scope: stored (settled) state only. The order-book queue, order-risk summaries, resting gaps, pending-fill
projection, margin checks and the mark-price math are out of scope and were not analysed. Where a settled value
depends on one of them, section 5 says so.

Conventions used in formulas:

- `trunc0(a / b)`: signed division truncated toward zero (EVM `sdiv`). `floor`, `ceil`: unsigned division.
- "checked" means the EVM reverts on overflow, so a successful transaction never wrapped.
- `s, q, f, lev, mode, iso` are the stored `size`, `quoteAmount`, `lastFundingPayment`, `leverage`, `marginMode`,
  `isolatedUsdcBalance` of one position before the transition.

## Summary of what a reducer must get right

1. A fill moves the collateral balance only when it closes or flips the position. Fees, funding and trade cash
   flow otherwise accumulate in `position.quoteAmount`; a partial reduction realizes nothing
   (`libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:280-298`).
2. A taker's `OnTakeLevel` events are not applied one by one. The contract accumulates the levels and applies
   them once, after matching, as one fill (section 2.1). Only a level that crosses the position through zero is
   applied immediately, split in up to three slices whose boundaries come from the maker queue (section 5.1).
3. "Bps" is parts per million: `BPS_DENOMINATOR = 1_000_000` (`libraries/misc/LibConstant.sol:49`). And
   `fundingSnapshotX128` / `accumulatedFundingPayment` is a plain WAD `int128`, not a Q128 number (section 1).

## 1. Units and encodings

### 1.1 Scales

| Quantity | Type | Unit and scale | Evidence |
|---|---|---|---|
| `Position.size` | `int128` | Base asset, WAD (1e18 = 1 unit). Positive long, negative short | `interfaces/exchanges/perps/engine/extensions/IPerpsAccount.sol:134-143`; sign use `LibPerpsPosition.sol:123-129` |
| `Position.quoteAmount` | `int128` | Quote (USDC), WAD. Negative for a long (cost), positive for a short (proceeds) | `libraries/exchanges/perps/engine/LibPerpsMarginMath.sol:105-118` |
| `Position.lastFundingPayment` | `int128` | Same unit as funding `accumulated` (below) | `IPerpsAccount.sol:139`; `LibPerpsPosition.sol:118` |
| `Position.leverage` | `uint8` | Whole number (10 = 10x). 0 = unset: effective leverage is the market's `maxLeverage` | `IPerpsAccount.sol:140`; `LibPerpsPosition.sol:252-260` |
| `Position.marginMode` | enum | `Cross = 0`, `Isolated = 1` | `IPerpsAccount.sol:14-17` |
| `Position.isolatedUsdcBalance` | `uint112` | Quote, WAD | `IPerpsAccount.sol:142`; written with WAD values `LibPerpsPosition.sol:285-297` |
| Collateral `Token.balance[token][userId]` | `int256` | Quote, WAD, signed (can be negative) | `protocols/exchanges/perps/collateral/CollateralManager.sol:157`, `:231` |
| `PerpsMarket.openInterest` | `uint128` | Base, WAD: sum of `abs(size)` over all positions, longs and shorts both counted | `libraries/exchanges/perps/engine/record/LibPerpsMarket.sol:170-181` |
| Funding `accumulated` | `int128` | Quote per 1 base unit, WAD. Named `fundingSnapshotX128` / `accumulatedFundingPayment` in hooks and events; there is no 2^128 scaling | `libraries/exchanges/perps/funding-rate/LibFundingRateV2.sol:102-105` (rate WAD times index price WAD, `sMulWad`); consumed with `sMulWad` at `LibPerpsMarginMath.sol:135` |
| `currentFundingRate` | `int96` | WAD rate per settlement interval | `LibFundingRateV2.sol:106` |
| `stepSize` | `uint64` | Base WAD per size step | `interfaces/exchanges/perps/engine/extensions/IPerpsMarketConfig.sol:23`; `libraries/order-book/LibMatchingEngine.sol:339` |
| `stepPrice` | `uint64` | Quote WAD per price tick | `IPerpsMarketConfig.sol:24`; `libraries/order-book/price-level-queue/LibTick.sol:38-43` |
| `maxLeverage` | `uint8` | Whole number | `IPerpsMarketConfig.sol:17` |
| Fee rate "bps" (`int16` / `uint16`) | | Parts per 1,000,000 | `LibConstant.sol:49` |
| Liquidation surcharge rate | const | `LIQUIDATION_FEE_BPS = 10_000` of 1,000,000 = 1% | `LibConstant.sol:52` |
| Leverage in `UpdateLeverage` | `uint256` | WAD (`leverage * 1e18`) | `libraries/exchanges/perps/engine/margin/LibPerpsPositionMargin.sol:96-98` |
| Deposit / withdraw event `amount` | `uint256` | Token native decimals; ledger is WAD | `CollateralManager.sol:157-159`, `:275`, `:295-299` |

### 1.2 Conversions

- Tick to price: `price = tick * stepPrice` (WAD, exact, no rounding). `LibTick.sol:38-43`. Valid ticks are
  1 to 16,777,214; tick 0 is the market-order sentinel (`LibTick.sol:21-29`).
- Steps to size: `size = steps * stepSize` (WAD). `LibMatchingEngine.sol:339`,
  `libraries/order-book/defer-settlement/LibDeferredSettlementEngine.sol:285`.
  `OnTakeLevel.matchedSize` and `OnSettleMakerChunk.claimSize` are already sizes in WAD, not steps (same two
  lines: the hook contexts carry the product).
- Token amount to WAD: `amountWad = rawAmount * 1e18 / 10^decimals`, floor, with `decimals` read from the ERC-20
  (`libraries/misc/LibMathHelper.sol:20-26`).
- Fill quote from size and price, the one formula used for a taker level, a maker chunk and a flip slice
  (`libraries/order-book/LibOrderBookQuote.sol:24-31`):

```solidity
return
    (makerSide == IOrdersManager.OrderSide.Sell ? fillSize.mulWadUp(price) : fillSize.mulWad(price)).toUint128();
```

  So `quote = ceil(size * price / 1e18)` when the resting (maker) side is Sell, `floor(size * price / 1e18)` when
  it is Buy. The taker of a level uses the maker side of that level, which is the opposite of the taker's side
  (`LibMatchingEngine.sol:91-93`, `:340`). A market is an "exact grid" when `stepSize * stepPrice % 1e18 == 0`;
  then both roundings agree and the quote is exact.

### 1.3 Math helpers (Solady 0.1.26)

| Helper | Result | Definition |
|---|---|---|
| `mulWad(x, y)` | `floor(x * y / 1e18)`, reverts on overflow | `solady/FixedPointMathLib.sol:64-74` |
| `mulWadUp(x, y)` | `ceil(x * y / 1e18)` | `:109-120` |
| `sMulWad(x, y)` | `trunc0(x * y / 1e18)`, signed | `:79-88` |
| `divWad(x, y)` | `floor(x * 1e18 / y)` | `:133-141` |
| `fullMulDivUp(x, y, d)` | `ceil(x * y / d)` with a 512-bit product | `:548-556` |
| `mulDiv(x, y, d)` | `floor(x * y / d)`, reverts if `x * y` overflows 256 bits | `:595-604` |
| `divUp(x, d)` | `ceil(x / d)` | `:645-652` |
| `zeroFloorSub(x, y)` | `max(x - y, 0)` | `:657-660` |

Project formulas built on them:

- Trading fee (`libraries/exchanges/perps/engine/LibPerpsFee.sol:21-27`), signed, truncated toward zero:

```solidity
return int256(quote) * int256(feeBps) / int256(LibConstant.BPS_DENOMINATOR);
```

- Raw liquidation surcharge: `mulDiv(quote, 10_000, 1_000_000)`, floor (`LibPerpsFee.sol:34-39`).
- Funding payment of a position (`LibPerpsMarginMath.sol:130-136`):
  `trunc0((accumulated - lastFundingPayment) * size / 1e18)`. The subtraction is a checked `int128` operation.
  Positive means the position pays.
- Initial margin: `fullMulDivUp(size, price, leverageWad)` = `ceil(size * price / leverageWad)`
  (`LibPerpsMarginMath.sol:145-151`).
- Effective leverage in WAD: `(leverage != 0 ? leverage : market.config.maxLeverage) * 1e18`
  (`LibPerpsPosition.sol:29-34`, `:252-260`).

### 1.4 Order ids

`OrderSide`: `Buy = 0`, `Sell = 1` (`interfaces/order-book/IOrdersManager.sol:51-54`).

`WideOrderId` is `uint56` (`libraries/types/WideOrderId.sol:8-17`):

| Bits | Field | Accessor |
|---|---|---|
| 0 | rest flag: 1 = resting order, 0 = ephemeral | `isRestingOrder`, `WideOrderId.sol:57-61` |
| 1 | side (0 Buy, 1 Sell) | `getSide`: `(id >> 1) & 1`, `WideOrderId.sol:47-52` |
| 2 to 33 | owner `userId` (`uint32`) | `getOwner`: `uint32(id >> 2)`, `WideOrderId.sol:35-40` |
| 34 to 40 | slot (7 bits), resting only | |
| 34 to 53 | nonce (20 bits), ephemeral only | |

`RestingOrderId` is `uint40`, the wide id without the rest flag (`libraries/types/RestingOrderId.sol:10-17`):
bit 0 side, bits 1 to 32 owner, bits 33 to 39 slot. `getOwner = uint32(id >> 1)`, `getSide = id & 1`
(`RestingOrderId.sol:66-81`). `wide = (resting << 1) | 1` (`RestingOrderId.sol:87-91`).

`EphemeralOrderId` has the same low layout with a 20-bit per-market transient nonce at bits 33 to 52;
`wide = ephemeral << 1` (`libraries/types/EphemeralOrderId.sol:9-17`, `:67-71`).

Taker side and owner of an `OnTakeLevel` are read from its `takerOrderId` with the wide accessors
(`libraries/exchanges/perps/engine/trade/LibPerpsTradeSettlement.sol:106`, `:109`). Maker side and owner of an
`OnSettleMakerChunk` are read from its `makerOrderId` with the resting accessors
(`LibPerpsTradeSettlement.sol:162`, `:176`).

The id in `OnTakeLevel` is always the ephemeral id minted before matching
(`protocols/order-book/OrdersManager.sol:420-422`, `:345-349`). If the remainder of the order rests, the
`PlaceOrder` event of the same placement carries the new resting id instead (`OrdersManager.sol:242-245`,
`:553-554`). The two ids share owner and side but are not equal.

## 2. Per event: the state transition

### 2.0 `LibPerpsPosition.applyFill`, the only writer of size, quote and funding snapshot

`applyFill` (`LibPerpsPosition.sol:101-143`) is the only code that writes `size`, `quoteAmount` and
`lastFundingPayment`, and the only caller of the open-interest writer. It has five call sites:
`LibPerpsTradeSettlement.sol:169` (maker chunk), `:368` (taker accumulated fill), `:592` (taker flip slice), and
`libraries/exchanges/perps/engine/trade/LibPerpsOtc.sol:123`, `:127` (both OTC parties).

Inputs: `funding` (`int128`), `size` S > 0, `quote` Q, `fees` (signed), `side`.

```solidity
int256 fundingPayment =
    LibPerpsMarginMath.calculateFundingPayment(self.size, self.lastFundingPayment, funding);
self.lastFundingPayment = funding;
...
if (side == IOrdersManager.OrderSide.Buy) {
    newQuote = -matchedQuoteInt + self.quoteAmount - fundingPayment - fees;
    newSize = self.size + matchedSizeInt;
} else {
    newQuote = matchedQuoteInt + self.quoteAmount - fundingPayment - fees;
    newSize = self.size - matchedSizeInt;
}
```

(`LibPerpsPosition.sol:116-129`.) Then the transition (`LibPerpsPosition.sol:280-298`):

```solidity
if (position.size * newSize < 0) {
    uint256 price = matchedQuoteAmount.divWad(matchedSize);
    pnl = newQuote + newSize.sMulWad(price.toInt256());
    if (position.marginMode == IPerpsAccount.MarginMode.Isolated) {
        position.isolatedUsdcBalance =
            LibPerpsMarginMath.initialMargin(newSize.abs(), price, leverage).toUint112();
    }
} else if (newSize == 0) {
    pnl = newQuote;
    if (position.marginMode == IPerpsAccount.MarginMode.Isolated) {
        delete position.isolatedUsdcBalance;
    }
} else if (position.marginMode == IPerpsAccount.MarginMode.Isolated && position.size.abs() < newSize.abs()) {
    uint256 price = matchedQuoteAmount.divWad(matchedSize);
    position.isolatedUsdcBalance += LibPerpsMarginMath.initialMargin(matchedSize, price, leverage).toUint112();
}
```

and the commit (`LibPerpsPosition.sol:137-142`):

```solidity
self.quoteAmount = (newQuote - pnl).toInt128();
int128 committedSize = newSize.toInt128();
self.size = committedSize;
market.shiftOpenInterest(oldSize, committedSize);
```

Exact procedure, in order. All intermediates are `int256` / `uint256`; the stored casts are checked.

1. `fp = trunc0((funding - f) * s / 1e18)`.
2. `f := funding`. Always written, also when `s == 0`.
3. Buy: `nq = q - Q - fp - fees`, `ns = s + S`. Sell: `nq = q + Q - fp - fees`, `ns = s - S`.
4. `levWad = (lev != 0 ? lev : market.maxLeverage) * 1e18`. Read after step 2 and before the branch.
5. Exactly one branch, tested in this order:

| Case | Condition | `pnl` | `isolatedUsdcBalance` (Isolated only) |
|---|---|---|---|
| Flip | `s * ns < 0` | `price = floor(Q * 1e18 / S)`; `pnl = nq + trunc0(ns * price / 1e18)` | `:= ceil(abs(ns) * price / levWad)` |
| Close | `ns == 0` | `pnl = nq` | `:= 0` |
| Isolated increase | Isolated and `abs(s) < abs(ns)` (includes opening from flat) | `0` | `+= ceil(S * price / levWad)` with `price = floor(Q * 1e18 / S)` |
| Otherwise | Cross increase or open; any partial reduction | `0` | unchanged |

6. `q := nq - pnl`; `s := ns`. So after a flip `q = -trunc0(ns * price / 1e18)`, after a close `q = 0`, and
   otherwise `q = nq`.
7. Open interest: if `old s != 0` then `OI -= abs(old s)`; if `ns != 0` then `OI += abs(ns)`
   (`LibPerpsMarket.sol:170-181`).

`applyFill` returns `pnl` and does not touch collateral. Each caller adds `pnl` to
`balance[quoteToken][userId]` when it is non-zero (section 3). Consequences:

- Funding, fees and trade cash flow reach collateral only through `pnl`, hence only on a close or a flip. On an
  increase or a partial reduction the balance does not change and they stay in `quoteAmount`.
- A position that is flat still has its `lastFundingPayment` advanced by any fill applied to it.
- `isolatedUsdcBalance` is an earmark. No path in this section debits or credits collateral for it; it changes
  only through the branches above, the maker credit of 2.2, and `UpdateIsolatedPositionMarginBalance` (2.12).
  Writers listed by a search for assignments: `LibPerpsPosition.sol:247-248`, `:285`, `:292`, `:297`,
  `LibPerpsTradeSettlement.sol:254`.

### 2.1 `OnTakeLevel`

Declaration `interfaces/exchanges/perps/engine/extensions/IPerpsHooks.sol:93-101`:

```solidity
event OnTakeLevel(
    uint16 indexed marketId,
    WideOrderId indexed takerOrderId,
    Tick tickLevel,
    uint128 matchedSize,
    int256 takerFee,
    int256 liquidationFee,
    int128 accumulatedFundingPayment
);
```

Emitted at `LibPerpsTradeSettlement.sol:124-132`, once per price level a taker order matched (one fill segment
per level visit, `LibMatchingEngine.sol:153-155`, `:332-349`).

| Argument | Meaning | Carried or recomputed |
|---|---|---|
| `marketId`, `takerOrderId` | Market; taker owner and side (1.4) | Carried |
| `tickLevel` | Level tick; `price = tick * stepPrice` | Carried |
| `matchedSize` | S of the level, WAD | Carried |
| matched quote Q | Not in the event | Recompute: `quoteMakerFill(opposite of taker side, S, price)` (1.2), `LibMatchingEngine.sol:340` |
| `takerFee` | `tradingFee(Q, takerFeeBps)` for the level | Carried (`LibPerpsTradeSettlement.sol:93`) |
| `liquidationFee` | 0 outside a liquidation. In a liquidation, this level's share of the capped surcharge, which can be negative; it is not the raw surcharge the contract accumulates | Carried, but see below |
| `accumulatedFundingPayment` | Funding value used for every taker `applyFill` of this placement | Carried (`LibPerpsTradeSettlement.sol:89`, cached per market for the placement, `libraries/exchanges/perps/engine/LibPerpsRiskState.sol:88-96`) |
| `takerFeeBps` | Composite taker rate (base plus builder) | Not in the event. Equals `PlaceOrder.fee.takerFeeBps + PlaceOrder.fee.builderFeeBps` of the same placement (`OrdersManager.sol:561-575`). Needed only for flip slices |

State written in the hook itself, before the event is emitted:

- `pendingMakerUpper += S` (out of scope) at `LibPerpsTradeSettlement.sol:87`.
- Nothing else unless the level flips the taker (below). A non-flipping level only adds to a transient
  accumulator (`LibPerpsTradeSettlement.sol:113`).

#### The taker accumulator

Per placement the contract keeps, in transient storage, `acc = (size, quote, fees)`
(`libraries/exchanges/perps/engine/LibPerpsTakerScratch.sol:80-94`). Per level, with
`tf = takerFee`, `raw = liquidation ? mulDiv(Q, 10_000, 1_000_000) : 0`:

1. Flip test (`LibPerpsTradeSettlement.sol:462-484`). Let `E = s + acc.size` for a Buy taker, `s - acc.size` for
   a Sell taker (the stored size plus what is pending).

```solidity
if (effectiveSize == 0) return (accSize > 0, 0);
...
flips = (effectiveSize ^ newEffective) < 0;
```

   - `E == 0`: flips if and only if `acc.size > 0`.
   - `E != 0`: with `E' = E + S` (Buy) or `E - S` (Sell), flips if and only if `E` and `E'` have different sign
     bits. `E' == 0` counts as non-negative, so a short bought exactly to zero flips and a long sold exactly to
     zero does not.
2. Not a flip: `acc.size += S; acc.quote += Q; acc.fees += tf + raw` (`LibPerpsTradeSettlement.sol:113`).
3. Flip: the level is replayed as slices and settled now (below).

#### Flush, after matching

Normal placement, `flushPlacement` (`LibPerpsTradeSettlement.sol:263-279`), called from
`libraries/exchanges/perps/engine/trade/LibPerpsOrders.sol:218`:

```solidity
if (fillSize > 0) {
    int128 funding = LibPerpsRiskState.fundingForSettlement(account.marketId);
    (uint256 context,) = LibPerpsTakerScratch.CONTEXT.keyOf();
    int256 pnl = _settleAccumulated(s_position, s_market, funding, LibTakerContext.side(context), 0);
    LibPerpsCollateral.credit(account.userId, quote, pnl);
}
_distributeTakerFees(quote, accumulatedFees);
```

If `acc.size > 0`: one `applyFill(funding, acc.size, acc.quote, acc.fees, takerSide)` on the taker's position
(`LibPerpsTradeSettlement.sol:366-368`), then `balance[quote][taker] += pnl` if non-zero. `funding` is the value
in the events. The fee tail changes only fee-pool state (2.5).

So for a taker order that never flips: sum S, Q and `takerFee` over its `OnTakeLevel` events and apply one
`applyFill`. Applying levels one by one gives the same Cross result but a different `isolatedUsdcBalance`
(one rounding of `ceil(S * price / levWad)` on the aggregate, with `price = floor(acc.quote * 1e18 / acc.size)`).

Liquidation, `flushLiquidation` (`LibPerpsTradeSettlement.sol:303-352`):

- `cappedFee` is the capped total surcharge (`libraries/exchanges/perps/engine/LibPerpsFee.sol:59-72`),
  `excess = sum(raw) - cappedFee` (`LibPerpsTradeSettlement.sol:322`).
- If `acc.size > 0`: `applyFill(funding, acc.size, acc.quote, acc.fees - excess, side)`, credit `pnl`
  (`:326-338`).
- Else if `excess > 0`: `balance[quote][account] += excess` (`:339-344`).
- If `cappedFee > 0`: `collectLiquidationFees` (2.7).

The level events telescope: each `OnTakeLevel.liquidationFee` is the cumulative cap after the level minus the
cumulative cap before it (`LibPerpsTradeSettlement.sol:428-459`), and the flush computes the cap from the same
inputs, so `cappedFee = sum of OnTakeLevel.liquidationFee` over the liquidation order. Hence
`excess = sum(raw_i) - sum(event.liquidationFee_i)`, and the zero price is not needed. This identity is derived
from the code, not tested.

Derived shortcut, not tested: with no flip, `acc.fees - excess = sum(takerFee_i) + sum(event.liquidationFee_i)`,
so the liquidated position's final state is the one `applyFill` gives with the event fees. With a flip-close the
intermediate collateral differs (raw surcharge charged first, `excess` refunded at the flush) but the totals
agree.

#### A flipping level

`_replayFlip` to `_settleSlice` (`LibPerpsTradeSettlement.sol:488-597`). The level's steps are split in three
consecutive runs `[before, maker, after]` around one resting maker order, by
`OrdersManager.getCurrentFillBoundary` (`protocols/order-book/extensions/OrderBookViews.sol:58-134`). The trigger
step, 1-based within the level's segment (`LibPerpsTradeSettlement.sol:517-518`):

```solidity
uint256 closeSize = FixedPointMathLib.abs(effectiveSize);
uint256 triggerStep = effectiveSize < 0 ? (closeSize + stepSize - 1) / stepSize : closeSize / stepSize + 1;
```

The `maker` run is the part of the segment that belongs to the resting order whose FIFO range contains that
step; `before` and `after` are the rest of the segment on either side (`OrderBookViews.sol:86-116`).

For each non-empty run, in order (`LibPerpsTradeSettlement.sol:555-597`):

1. `sliceSize = steps * stepSize`; `sliceQuote = quoteMakerFill(makerSide, sliceSize, price)`
   (`LibOrderBookQuote.sol:83-92`).
2. Fees by cumulative difference over the level: `cumQ += sliceQuote`;
   `sliceFees = (tradingFee(cumQ, takerFeeBps) - prevTf) + (liquidationFee(cumQ) - prevLiq)`, the liquidation
   term only in a liquidation.
3. Flip test again with the current stored size and accumulator against `sliceSize`.
   - Not a flip: add the slice to `acc`.
   - Flip:

```solidity
int256 pnl = _settleAccumulated(s_position, s_market, ctx.accumulatedFundingPayment, ctx.takerSide, 0);
pnl += LibPerpsPosition.applyFill(
    s_position, s_market, ctx.accumulatedFundingPayment, matchedSize, matchedQuote, takerFees, ctx.takerSide
);
LibPerpsTakerScratch.resetFill();
LibPerpsCollateral.credit(ctx.account.userId, Currency.wrap(s_market.config.quote), pnl);
```

     That is: `applyFill(acc)` if `acc.size > 0`, then `applyFill(slice)`, reset `acc`, one collateral credit of
     the two PnLs.

The slices must sum to the level's size, quote and fees or the transaction reverts
(`LibPerpsTradeSettlement.sol:546-550`). The run lengths are not in any event (section 5.1).

When the split does not matter (derived, not tested): if the level ends with the position exactly flat, every
`applyFill` involved is a partial reduction or the close, quote arithmetic is additive and fees telescope, so one
aggregate `applyFill` gives the same position and the same collateral total. When the position ends on the other
side with a non-empty `after` run, the split decides how much fee is realized into collateral and how much stays
in `quoteAmount`, and for an Isolated position the margin rounding.

### 2.2 `OnSettleMakerChunk`

Declaration `IPerpsHooks.sol:104-112`:

```solidity
event OnSettleMakerChunk(
    uint16 indexed marketId,
    RestingOrderId indexed makerOrderId,
    Tick tickLevel,
    uint128 claimSize,
    int256 makerFee,
    int128 accumulatedFundingPayment,
    bool makerFullyClaimed
);
```

Emitted at `LibPerpsTradeSettlement.sol:221-229`, after all writes of the chunk. It is dispatched only from
`PendingSettlementCleaner` (`protocols/order-book/extensions/PendingSettlementCleaner.sol:286`,
`LibDeferredSettlementEngine.sol:286`), never from inside the matching loop.

| Argument | Meaning | Carried or recomputed |
|---|---|---|
| `makerOrderId` | Maker owner and side (1.4) | Carried |
| `tickLevel` | `price = tick * stepPrice` | Carried |
| `claimSize` | S, WAD | Carried |
| claim quote Q | Not in the event | Recompute: `quoteMakerFill(maker side, S, price)`, each chunk rounded on its own (`LibDeferredSettlementEngine.sol:285-293`) |
| `makerFee` | `tradingFee(Q, makerFeeBps)`, signed; negative is a rebate | Carried (`LibPerpsTradeSettlement.sol:156`) |
| `accumulatedFundingPayment` | The funding snapshot stored with the fill segment at match time, not the current value | Carried (`LibDeferredSettlementEngine.sol:300`) |

Writes, in this order (`LibPerpsTradeSettlement.sol:161-198`):

1. `pendingMakerUpper -= S` (out of scope).
2. `pnl = applyFill(funding = event value, S, Q, fees = makerFee, side = maker side)` on the maker's position.
3. Isolated maker only, and only if the position is not flat after step 2 (`LibPerpsTradeSettlement.sol:236-255`):

```solidity
uint256 credit = LibPerpsMarginMath.isolatedFillCredit(
    isBuy ? sizeAfter - claim : sizeAfter + claim,
    sizeAfter,
    claimSize,
    isBuy ? s_account.restingGaps.bid : s_account.restingGaps.ask
);
if (credit != 0) s_position.isolatedUsdcBalance += credit.toUint112();
```

   with (`LibPerpsMarginMath.sol:73-82`) `kept = (sizeBefore * sizeAfter < 0) ? abs(sizeAfter) : S` and
   `credit = ceil(gap * kept / 1e18)`, zero when `gap == 0`. `gap` is the maker's stored resting gap of its
   side, which is not settled state (section 5.2).
4. If `pnl != 0`: `balance[quote][maker] += pnl` (`LibPerpsTradeSettlement.sol:183-188`).
5. Order-risk release (out of scope), then the fee pool (2.5), then the event.

### 2.3 `MatchOtcOrder`

Declaration `interfaces/exchanges/perps/engine/extensions/IPerpsVaultManagement.sol:54-63`:
`(uint16 indexed marketId, address indexed maker, address indexed taker, OrderSide makerSide, uint256 size,
uint256 price, Fees fees, int128 accumulatedFundingPayment)`. Emitted at `LibPerpsOtc.sol:144-146`, after both
positions and both collateral credits are written. `fees` is always zero (`LibPerpsOtc.sol:143`). Parties are
addresses; map them through the account registry (2.15).

Transition (`LibPerpsOtc.sol:117-131`):

```solidity
uint256 matchedQuote = FixedPointMathLib.mulWad(ctx.size, ctx.price);
int256 pnl = LibPerpsPosition.applyFill(
    s_maker.position, s_market, funding, ctx.size, matchedQuote, 0, ctx.maker.side
);
LibPerpsCollateral.credit(ctx.makerUserId, Currency.wrap(s_market.config.quote), pnl);
pnl = LibPerpsPosition.applyFill(
    s_taker.position, s_market, funding, ctx.size, matchedQuote, 0, ctx.taker.side
);
LibPerpsCollateral.credit(ctx.takerUserId, Currency.wrap(s_market.config.quote), pnl);
```

- `Q = floor(size * price / 1e18)` for both parties, whatever the sides (not the directional rounding of 1.2).
- Maker first: `applyFill(event funding, size, Q, 0, makerSide)`, credit `pnl`. Then taker with the opposite side
  (`LibPerpsOtc.sol:98`), credit `pnl`.
- `funding` is the live accumulated value read without a funding snapshot (`LibPerpsOtc.sol:117`); the event
  carries it.
- No other in-scope write. This one path serves vault OTC (`LibPerpsOtc.sol:50-78`), takeover
  (`libraries/exchanges/perps/engine/risk/LibPerpsTakeover.sol:201-219`) and ADL
  (`libraries/exchanges/perps/engine/risk/LibPerpsADL.sol:133`, `:200`).
- The taker of a takeover or ADL may have no stored leverage in that market: OTC does not backfill it (no
  `backfillLeverageOf` call in `LibPerpsOtc.sol`), so an Isolated taker would use the market's `maxLeverage`.

### 2.4 `Liquidate`, `Takeover`, `ADL`, `RiskResolution`

None of the four writes in-scope state by itself. Each is a marker emitted after the events that carry the
change.

| Event | Declaration | Emit site | State change comes from |
|---|---|---|---|
| `Liquidate(account, liquidator, marketId, orderId)` | `interfaces/exchanges/perps/engine/extensions/IPerpsRiskManagement.sol:163` | `libraries/exchanges/perps/engine/risk/LibPerpsLiquidation.sol:138` | The `OnTakeLevel` events of `orderId` and the liquidation flush (2.1), plus `CollectedLiquidationFees` (2.7). `orderId` is the IOC taker id, equal to the `takerOrderId` of those events (IOC never rests, `LibPerpsLiquidation.sol:191-214`) |
| `Takeover(account, rlp, marketIds)` | `IPerpsRiskManagement.sol:166` | `LibPerpsTakeover.sol:127` (cross), `:173` (isolated) | One `MatchOtcOrder` per market with a position (`LibPerpsTakeover.sol:116-126`, `:169`) |
| `ADL(account, marketId, counterparties, sizes, price)` | `IPerpsRiskManagement.sol:169-171` | `LibPerpsADL.sol:139`, `:204` | One `MatchOtcOrder` per counterparty with non-zero size (`LibPerpsADL.sol:186-202`) |
| `RiskResolution(account, operator, outcome, blocker, marketId, liquidatedSize, balance, maintenanceMargin)` | `IPerpsRiskManagement.sol:180-189` | `protocols/exchanges/perps/engine/extensions/PerpsRiskResolutionBase.sol:279` | Its steps call the same liquidation, ADL and takeover code (`protocols/exchanges/perps/engine/extensions/PerpsRiskResolutionExecution.sol:47`, `:175`, `:240`, `:266`). The mapping from `outcome` to steps was not analysed |

A liquidation always produces at least one `OnTakeLevel`: it reverts unless an order was placed and the position
shrank (`LibPerpsLiquidation.sol:127`, `:136`). The liquidation order does not take a funding snapshot; it uses
the current accumulated value (`LibPerpsLiquidation.sol:211`), which the events carry.

### 2.5 `CollectedFees`, `DeductedFees`

Declarations `interfaces/fee/IFeeManager.sol:126`, `:132`: `(address indexed protocol, address indexed token,
uint256 amount)`, amount in WAD. Emit sites `protocols/fee/FeeManager.sol:298`, `:311`.

State: `feeBalances[token].totalCollected += amount` (`FeeManager.sol:297`) or `-= amount` (`:309`) for
`protocol`. No position, collateral or fee-tier state changes. They are emitted by the fee tail
`LibBuilderFee.settleFill` (`libraries/fee/LibBuilderFee.sol:50-81`), which runs at a taker flush
(`LibPerpsTradeSettlement.sol:379-397`) and in every maker chunk (`:204-219`). The fee the trader pays is already
in `takerFee` / `makerFee`; these events are not an input to position or collateral math.

### 2.6 `CollectedBuilderFees`

Declaration `IFeeManager.sol:198`: `(uint16 indexed builderId, address indexed token, uint256 amount)`. Emit site
`FeeManager.sol:325`. State: builder fee ledger only (`FeeManager.sol:323-324`). Not an input to in-scope state.

### 2.7 `CollectedLiquidationFees`

Declaration `IFeeManager.sol:157-159`: `(address indexed protocol, address indexed token, address indexed
receiver, uint256 amount)`. Emit site `FeeManager.sol:473`.

```solidity
if (receiverId != 0) {
    collateralManager.creditLiquidationFee(receiverId, token, amount);
    receiver = _accountRegistry().getAddress(receiverId);
} else {
    $.feeBalances[token].totalCollected += SafeCastLib.toUint128(amount);
    receiver = address(0);
}
```

(`FeeManager.sol:464-471`.) If `receiver != address(0)`: `balance[token][userId(receiver)] += amount` (WAD,
`CollateralManager.sol:235-243`). Otherwise the amount goes to the protocol fee pool and no collateral changes.
The event carries the amount directly. It is emitted from the liquidation flush
(`LibPerpsTradeSettlement.sol:347-350`).

### 2.8 `DepositedCollateral`

Declaration `interfaces/exchanges/perps/collateral/ICollateralManager.sol:23`: `(address indexed payer, address
indexed receiver, address indexed token, uint256 amount)`. Emit site `CollateralManager.sol:159`.

`balance[token][userId(receiver)] += floor(amount * 1e18 / 10^decimals(token))` (`CollateralManager.sol:157`,
`LibMathHelper.sol:20-26`). `amount` is the amount actually received. The receiver is registered first if new
(`CollateralManager.sol:150`), which emits `AccountRegistered` earlier in the same transaction.

### 2.9 `WithdrawnCollateral`

Declaration `ICollateralManager.sol:30`: `(address indexed sender, address indexed to, address indexed token,
uint256 amount)`. Emit site `CollateralManager.sol:299`.

`balance[token][userId(sender)] -= floor(amount * 1e18 / 10^decimals(token))` (`CollateralManager.sol:275`,
`:294-295`). The debited account is `sender`, not `to`. The same body serves `withdraw` and both permit
withdrawals (`CollateralManager.sol:178`, `protocols/securities/extensions/TokenCustodyUpgradeable.sol:85-87`,
`:107-109`). Pending maker fills of the account are settled first (`CollateralManager.sol:278`), so
`OnSettleMakerChunk` events can precede it.

### 2.10 `CollateralTransferred`

Declaration `interfaces/peripheries/ICollateralTransfer.sol:21-23`: `(address indexed fromAccount, address
indexed toAccount, address indexed token, uint256 amount, uint256 fee)`. Emit site
`protocols/peripheries/CollateralTransfer.sol:126`.

It writes no ledger state itself. The transfer is a permit withdrawal of `amount + fee` from `fromAccount`
(`CollateralTransfer.sol:142-149`) followed by a deposit of `amount` to `toAccount` (`CollateralTransfer.sol:123`),
which emit `WithdrawnCollateral` and `DepositedCollateral`. Applying this event as well would count the transfer
twice. No transaction with this event was seen since the upgrade (audit section 4).

### 2.11 `UpdateLeverage`, `UpdateMarginMode`

`UpdateLeverage(address indexed account, uint16 indexed marketId, uint256 oldLeverage, uint256 newLeverage)`,
`IPerpsAccount.sol:220`. Emit sites `LibPerpsPositionMargin.sol:97` (user change) and `:156` (backfill of an
unset leverage with the market maximum, on first placement, `protocols/exchanges/perps/engine/PerpsManager.sol:339`,
`:462`, or by the admin batch).

State: `position.leverage := newLeverage / 1e18` (`LibPerpsPosition.sol:220`, `:234`). Both arguments are
effective leverage in WAD; a backfill reports them equal (`LibPerpsPositionMargin.sol:155-158`), so `oldLeverage`
does not reveal whether the stored value was 0.

`UpdateMarginMode(address indexed account, uint16 indexed marketId, MarginMode oldMarginMode, MarginMode
newMarginMode)`, `IPerpsAccount.sol:215-217`. Emit site `LibPerpsPositionMargin.sol:62`. State:
`position.marginMode := newMarginMode` (`LibPerpsPosition.sol:204`). Only allowed on a flat position with no open
orders (`LibPerpsPosition.sol:202-203`, `LibPerpsPositionMargin.sol:54-55`). `isolatedUsdcBalance` is not written
here.

### 2.12 `UpdateIsolatedPositionMarginBalance`

Declaration `interfaces/exchanges/perps/engine/extensions/IPerpsIsolatedMargin.sol:41-43`: `(address indexed
account, uint16 indexed marketId, uint256 oldBalance, uint256 newBalance)`. Emit site
`LibPerpsPositionMargin.sol:218-223`.

State: `position.isolatedUsdcBalance := newBalance` (`LibPerpsPositionMargin.sol:216`,
`LibPerpsPosition.sol:243-249`). The collateral balance is not changed in this function
(`LibPerpsPositionMargin.sol:175-224` has no collateral write). The event is not emitted for the changes made by
fills (2.0, 2.2).

### 2.13 `SettleFundingRate`, `SnapshotPremiumIndex`, `SetDividendYield`

Stored state per market (`libraries/storages/perps/market/CompactFundingRateStorage.sol:5-23`): `accumulated`,
`currentFundingRate`, `lastUpdatedAt`, `lastSnapshotAt`, `activeWeightedPremiumSum`, `lastPremium`,
`totalSnapshots`, plus config (`floor`, `cap`, `interestRate`, `dampener`).

`SnapshotPremiumIndex(uint16 indexed marketId, int256 premiumIndex, uint256 indexPrice, uint256 impactBidPrice,
uint256 impactAskPrice, uint256 startTimestamp, uint256 endTimestamp)`,
`interfaces/exchanges/perps/funding-rate/IFundingRate.sol:51-59`, emitted at `LibFundingRateV2.sol:74-82`.
`startTimestamp` is the previous `lastSnapshotAt`, `endTimestamp` the observation time.

`SettleFundingRate(uint16 indexed marketId, int256 fundingRate, int256 newAccumulated, uint256 indexPrice,
uint256 startTimestamp, uint256 endTimestamp)`, `IFundingRate.sol:41-48`, emitted at
`LibFundingRateV2.sol:108-115`, once per crossed hourly boundary, at most two per call
(`LibFundingRateV2.sol:53`). `endTimestamp` is the boundary; `startTimestamp` the previous `lastUpdatedAt`.

One call (`LibFundingRateV2.sol:63-135`) either observes (emits `SnapshotPremiumIndex` first, then any
settlements) or retries a stored tail (settlements only). The writes at `:123-134` reduce to this incremental
rule, which needs no grouping of events by call (derived from the code, not tested):

- On `SnapshotPremiumIndex`: `activeWeightedPremiumSum += premiumIndex * (endTimestamp - startTimestamp)`;
  `lastSnapshotAt := endTimestamp`; `lastPremium := premiumIndex`; `totalSnapshots += 1`.
- On `SettleFundingRate`: `accumulated := newAccumulated`; `currentFundingRate := fundingRate`;
  `lastUpdatedAt := endTimestamp`; `activeWeightedPremiumSum := lastPremium * (lastSnapshotAt - endTimestamp)`.

Check of the rule against the code: in an observing call the sum is reset to 0 at each boundary
(`LibFundingRateV2.sol:117-119`) and then `premium * (processTimestamp - lastBoundary)` is added (`:123`), with
`premium` and `processTimestamp` being the new observation; in a retry `premium = lastPremium`,
`processTimestamp = lastSnapshotAt` and the sum starts at 0 (`:87-91`).

`SetDividendYield(uint16 indexed marketId, uint256 dividendYield)`,
`interfaces/exchanges/perps/funding-rate/IFundingRateV2.sol:20`, emitted at
`protocols/exchanges/perps/funding-rate/FundingRateV2.sol:124`. State: `accumulated -= dividendYield`
(`LibFundingRateV2.sol:163`). Nothing else.

Positions are not touched by any funding event. A position pays funding only inside `applyFill`, against the
`accumulatedFundingPayment` its own fill event carries.

### 2.14 Fee-tier events

Storage is per `protocol` address. All rates are in parts per million (1.1).

| Event | Declaration | Emit site | State |
|---|---|---|---|
| `UpdateFeeTier(protocol, account, oldFeeTier, newFeeTier)` | `IFeeManager.sol:107` | `FeeManager.sol:147` | `feeTiers[userId(account)] := newFeeTier` (`:145`). Registers the account if new (`:142`) |
| `UpdateRelayerFeeTier(protocol, relayer, old, new)` | `IFeeManager.sol:110-112` | `FeeManager.sol:161` | `relayerFeeTiers[relayer] := new` (`:159`), keyed by address |
| `UpdateMarketFeeTier(protocol, marketId, old, new)` | `IFeeManager.sol:115-117` | `FeeManager.sol:175` | `marketFeeTiers[marketId] := new` (`:173`) |
| `UpdateDefaultMakerFee(protocol, old, new)` | `IFeeManager.sol:101` | `FeeManager.sol:117` | `defaultMakerFeeBps := new` (`:115`) |
| `UpdateDefaultTakerFee(protocol, old, new)` | `IFeeManager.sol:104` | `FeeManager.sol:132` | `defaultTakerFeeBps := new` (`:130`) |

`FeeTier` is `{ maker: {int16 feeBps, bool isSet}, taker: {int16 feeBps, bool isSet} }`
(`IFeeManager.sol:36-44`). Resolution order for an order's rate: account tier, then the tier of `tx.origin` as
relayer, then market tier, then default, each side independently, plus the builder rate
(`FeeManager.sol:828-896`). The reducer does not need to resolve rates: the fees charged are in the fill events.
These writers also lower the recorded fee minima (`FeeManager.sol:754-755`), which is outside the listed scope.

### 2.15 `AccountRegistered`

Declaration `interfaces/account/IAccountRegistry.sol:15`: `(address indexed account, uint32 indexed userId)`.
Emit site `protocols/account/AccountRegistry.sol:53`.

State (`AccountRegistry.sol:50-52`): `s_currentUserId := userId` (ids are assigned by increment),
`s_userIdByAccount[account] := userId`, address vector slot `userId - 1 := account`. Every event keyed by address
in this document resolves to a `userId` through this mapping.

### 2.16 `OpenMarket`, `UpdateMarketConfig`, `SetMarketLock`

`PerpsMarketConfig` (`IPerpsMarketConfig.sol:11-27`): `name`, `quote`, `unlocked`, `maxLeverage`,
`maintenanceMarginFactor`, `minOrderStep`, `maxOrderStep`, `oiLimitSteps`, `stepSize`, `stepPrice`,
`matchPriceBandBps`. The formulas of this document read `stepSize`, `stepPrice`, `maxLeverage` and `quote`.

`OpenMarket(uint16 indexed marketId, PerpsMarketConfig perpsConfig)`, `IPerpsMarketConfig.sol:73`, emitted at
`protocols/exchanges/perps/engine/extensions/PerpsMarketConfig.sol:28`. State: `marketCount := marketId`
(`LibPerpsMarket.sol:36-41`) and the config. The stored `stepSize` and `stepPrice` are taken from
`params.bookConfig`, not from `perpsConfig` (`LibPerpsMarket.sol:44-47`), while the event emits `perpsConfig` as
the caller supplied it (section 5.3).

`UpdateMarketConfig(uint16 indexed marketId, PerpsMarketConfig oldConfig, PerpsMarketConfig newConfig)`,
`IPerpsMarketConfig.sol:79`, emitted at `LibPerpsMarket.sol:81`. State: `config := newConfig`. Both arguments are
stored values: `newConfig` already has `stepSize` / `stepPrice` preserved from the old config
(`LibPerpsMarket.sol:76-79`). `maxLeverage` can only stay or rise (`LibPerpsMarket.sol:70-73`); a change re-rates
every position whose stored leverage is still 0.

`SetMarketLock(uint16 indexed marketId, bool unlocked)`, `IPerpsMarketConfig.sol:76`, emitted at
`LibPerpsMarket.sol:103`. State: `config.unlocked := unlocked` (`:102`).

Related events not in the requested list: `SetOpenInterestLimit` (`LibPerpsMarket.sol:132-135`) changes
`config.oiLimitSteps`; `SetFundingClamp`, `SetInterestRate`, `SetFundingDampener` (`FundingRateV2.sol:84-116`)
change funding config. Neither is read by a formula here.

## 3. Collateral balance: every writer

`balance[token][userId]` has exactly four write sites (search for `.balance[` over `src/`, spot excluded):
`CollateralManager.sol:157`, `:231`, `:242`, `:295`. `:231` is `updateTokenBalanceByUserId`, callable only by the
perps manager, and is reached from six places.

| # | Call path | Amount added (WAD) | Event(s) that carry or determine it |
|---|---|---|---|
| 1 | Deposit, `CollateralManager.sol:157` | `+floor(amount * 1e18 / 10^dec)` | `DepositedCollateral.amount` |
| 2 | Withdraw and both permit withdrawals, `CollateralManager.sol:295` | `-floor(amount * 1e18 / 10^dec)` | `WithdrawnCollateral.amount` |
| 3 | Liquidation surcharge to the receiver, `CollateralManager.sol:242` via `FeeManager.sol:465` | `+amount` | `CollectedLiquidationFees.amount`, when `receiver != 0` |
| 4 | Maker chunk, `LibPerpsTradeSettlement.sol:183-188` | `pnl` of the chunk's `applyFill` | `OnSettleMakerChunk` (recompute, 2.2) |
| 5 | Taker flush of a placement, `LibPerpsTradeSettlement.sol:276` | `pnl` of the accumulated `applyFill` | The order's `OnTakeLevel` events (recompute, 2.1) |
| 6 | Taker flip slice, `LibPerpsTradeSettlement.sol:596` | `pnl(accumulated) + pnl(slice)` in one write | `OnTakeLevel` plus the slice split (5.1) |
| 7 | Liquidation flush with a pending fill, `LibPerpsTradeSettlement.sol:338` | `pnl` of `applyFill` with fees `acc.fees - excess` | `OnTakeLevel` events (2.1) |
| 8 | Liquidation flush with no pending fill, `LibPerpsTradeSettlement.sol:343` | `+excess` | `OnTakeLevel` events: `sum(raw) - sum(liquidationFee)` (2.1) |
| 9 | OTC maker and taker, `LibPerpsOtc.sol:126`, `:130` | `pnl` of each party's `applyFill` | `MatchOtcOrder` (2.3) |

Rows 5 to 9 go through `LibPerpsCollateral.credit` (`libraries/exchanges/perps/engine/LibPerpsCollateral.sol:59-69`),
which skips a zero amount; row 4 calls the manager directly and also skips zero. None of rows 4 to 9 emits an
event at the write. In every row the PnL is in the market's quote token (`config.quote`), which must be USDC
(`LibPerpsMarket.sol:217`).

`UpdateIsolatedPositionMarginBalance`, `CollateralTransferred` and the fee events `CollectedFees`,
`DeductedFees`, `CollectedBuilderFees` do not write this balance.

## 4. Event ordering within one transaction

"Write" below means the position and collateral writes of section 2. The reducer can apply each write at the log
named, in log order.

### 4.1 Taker order filling several levels (`PerpsManager.sol:322-348`, `LibPerpsOrders.sol:50-63`)

1. `AccountRegistered`, if the sender is new (`PerpsManager.sol:310-319`).
2. Settlement of the taker's own pending maker fills in this market (`PerpsManager.sol:333`): the chunk
   sequence of 4.2. Chunks of other makers ahead in the same FIFO are settled too (per the state-machine
   document, "Bounded keeper settlement"; not verified in code).
3. `UpdateLeverage`, if the stored leverage was unset (`PerpsManager.sol:339`).
4. Funding snapshot (`LibPerpsRiskState.sol:36-52`): `SnapshotPremiumIndex` and / or `SettleFundingRate` if due.
5. Matching, per level in price order: `CancelOrder` for self-trade makers removed first
   (`LibMatchingEngine.sol:148-150`), then the hook. For a flipping level the slice writes happen inside the
   hook; then `OnTakeLevel` is emitted (`LibPerpsTradeSettlement.sol:105-132`).
6. After the last level: `CancelOrder` for an IOC remainder or a self-trade-cancelled taker
   (`OrdersManager.sol:362-364`), or the remainder rests. Then `PlaceOrder` (`OrdersManager.sol:241-244`).
7. Flush (`LibPerpsOrders.sol:218`): the write of the accumulated fill, then `CollectedFees` or `DeductedFees`,
   then `CollectedBuilderFees`, each only if non-zero (`LibBuilderFee.sol:59-80`).
8. Reduce-only rebalancing events (`LibPerpsOrders.sol:219`).

Rule for the reducer: keep one accumulator per placement; on each `OnTakeLevel` either accumulate or, on a flip,
apply the slices at that log; apply the accumulated fill at the `PlaceOrder` log of the same placement (the
first `PlaceOrder` from the perps protocol after those `OnTakeLevel` logs, same market, same owner and side; the
id itself can differ, 1.4). No other event that touches the taker's position or collateral lies between the last
`OnTakeLevel` and the flush: maker chunks are dispatched only by the settlement cleaner (2.2). In a batch each
item is a separate placement with its own step 2 to 8 (`PerpsManager.sol:419-422`, `:433-443`).

### 4.2 Maker settlement of several chunks

Per chunk (`LibPerpsTradeSettlement.sol:150-230`): write (position, isolated credit, collateral), then
`CollectedFees` or `DeductedFees`, then `CollectedBuilderFees`, then `OnSettleMakerChunk`. After the chunks of
one cleaner call: `SettlementProgressed` (`PendingSettlementCleaner.sol:254-266`). Chunks run in fill order per
market book (`matchSeq`), FIFO within a level (state-machine document, "Chronology"); the ordering code itself was
not re-verified here.

### 4.3 Liquidation (`protocols/exchanges/perps/engine/extensions/PerpsRiskManagement.sol:44-50`, `LibPerpsLiquidation.sol:58-150`)

1. Settlement of the account's pending fills in the target market and its other active markets
   (`protocols/exchanges/perps/engine/PerpsManagerBase.sol:212-218`): chunk sequences of 4.2.
2. `CancelOrder` for every open order of the account in the market (`LibPerpsLiquidation.sol:83`).
3. The IOC: `OnTakeLevel` per level as in 4.1 step 5, then `CancelOrder` if unfilled remainder, then `PlaceOrder`.
4. Liquidation flush (`LibPerpsLiquidation.sol:130-134`): the write (rows 7 or 8 of section 3), then
   `CollectedLiquidationFees` with its collateral credit to the receiver, then `CollectedFees` /
   `DeductedFees` / `CollectedBuilderFees`.
5. `Liquidate` (`LibPerpsLiquidation.sol:138`).

No funding snapshot is taken (no `beginPlacement` on this path).

### 4.4 Takeover (`PerpsRiskManagement.sol:53-77`, `LibPerpsTakeover.sol:107-174`)

1. Settlement of pending fills of the account, `AccountRegistered` for the RLP if new, settlement of the RLP's
   pending fills (`PerpsRiskManagement.sol:59-61`, `:72-75`).
2. Per market in ascending id (cross) or the one market (isolated): `CancelOrder` events, then for a non-flat
   position the writes of both parties followed by `MatchOtcOrder` (maker = the account, taker = the RLP).
3. `Takeover`.

ADL has the same shape: settlements, optional `ForceCancelOrders` after cancellations
(`LibPerpsADL.sol:70-71`), one `MatchOtcOrder` per counterparty, then `ADL`.

## 5. What events do not determine

### 5.1 The slice split of a flipping taker level

- Fields: taker `quoteAmount`, `isolatedUsdcBalance`, and the collateral credit of row 6.
- Formula: 2.1, "A flipping level". The run lengths `beforeSteps`, `makerSteps`, `afterSteps` come from
  `getCurrentFillBoundary` (`OrderBookViews.sol:86-116`), which reads the level's FIFO of resting orders and its
  consumed-steps cursor.
- Missing input: the position of the boundary maker order inside the level's fill segment. No event in the
  transaction carries it. It is order-book queue state (out of scope here).
- Two ways to obtain it: mirror the level's FIFO queue; or wait for the `OnSettleMakerChunk` events of that
  segment, whose `claimSize` values in order are the maker partition of the segment (a chunk is the intersection
  of one maker with one segment, `LibDeferredSettlementEngine.sol:250-256`). The second arrives later, so state
  would be provisional until then. That reconstruction was not verified.
- Not affected (derived, not tested): a level after which the position is exactly flat, on a Cross position.

### 5.2 The isolated maker credit

- Field: `isolatedUsdcBalance` of an Isolated maker, `+= ceil(gap * kept / 1e18)`
  (`LibPerpsTradeSettlement.sol:248-254`, `LibPerpsMarginMath.sol:73-82`).
- Missing input: `restingGaps.bid` / `.ask` of the maker. It is set at placement as the largest adverse distance
  between the order's limit price and the mark price at that moment
  (`libraries/exchanges/perps/engine/margin/LibPerpsMargin.sol:583-591`, stored at `LibPerpsOrders.sol:115`,
  `:201`), so it needs the exact mark price of every placement transaction. It is emitted only by the keeper path
  `RestingGapsBackfilled` (`PerpsRiskManagement.sol:144-145`).

### 5.3 `stepSize` and `stepPrice` at market creation

- Fields: `config.stepSize`, `config.stepPrice`, read by every tick and step conversion.
- Stored value: `params.bookConfig` (`LibPerpsMarket.sol:44-47`). Emitted value: `params.perpsConfig`
  (`PerpsMarketConfig.sol:28`). The order book's `setBookConfig` emits no event
  (`OrderBookViews.sol:307-314`).
- Missing input: `bookConfig`, unless the caller passed the same numbers in `perpsConfig`. A later
  `UpdateMarketConfig` shows the stored values in both of its arguments.

### 5.4 Token decimals

- Field: collateral balance on deposit and withdrawal.
- Formula: `floor(amount * 1e18 / 10^decimals)` (`LibMathHelper.sol:20-26`).
- Missing input: `decimals()` of the collateral token, a constant per token that no event carries.

### 5.5 Funding seed

- Fields: `lastUpdatedAt`, `lastSnapshotAt` of a market.
- The first funding call of a market sets both to `block.timestamp` and emits nothing
  (`FundingRateV2.sol:228-233`, `LibFundingRateV2.sol:146-152`).
- Missing input: the block timestamp of that call, and the fact that it happened. Both values appear later as
  `startTimestamp` of the first `SnapshotPremiumIndex` and of the first `SettleFundingRate`.

### 5.6 Inputs that are present but not in the fill event itself

Not gaps, but the reducer has to look elsewhere in the same transaction:

- `takerFeeBps` for flip slices: from the placement's `PlaceOrder.fee` (base plus builder,
  `OrdersManager.sol:561-575`), which is logged after the `OnTakeLevel` events.
- Whether an order is a liquidation, needed only to price the raw surcharge of flip slices: the `Liquidate` event
  at the end of the same transaction names the order id.
- Effective leverage when the stored value is 0: the market's current `maxLeverage` (in-scope config).

## 6. Open questions

1. Are the deployed markets exact grids (`stepSize * stepPrice % 1e18 == 0`)? Not checked against mainnet
   config. It decides whether maker chunk quotes can differ from the taker's level quote by rounding.
2. Did every deployed `openMarket` call pass `perpsConfig.stepSize` / `stepPrice` equal to `bookConfig`? Not
   checked (5.3).
3. `RiskResolution`: only the call sites of its execution steps were read
   (`PerpsRiskResolutionExecution.sol:47`, `:175`, `:240`, `:266`). Which steps each `outcome` implies, and the
   event order inside a resolution, were not analysed. The claim that it writes no in-scope state by itself rests
   on the search showing `applyFill` has only the five call sites of 2.0.
4. The three "derived, not tested" identities: the liquidation shortcut (2.1), the flat-after-level equivalence
   (2.1, 5.1) and the incremental funding rule (2.13). Each follows from the cited lines but should be confirmed
   by the differential tests.
5. Recovering the slice split from later `OnSettleMakerChunk` events (5.1) assumes chunks of one segment are
   emitted contiguously in FIFO order and that cancelled makers with unclaimed fills still produce their chunk.
   The state-machine document says so; the code was not traced.
6. Portfolio active-market bitmaps (`LibPerpsOrders.sol:397-408`), reduce-only rebalancing
   (`LibPerpsOrders.sol:219`) and `pendingMakerUpper` were not analysed (outside the seven listed state items).
7. State that existed before the v0.1.30 upgrade block (positions, balances, funding state) has to be seeded from
   storage; nothing here covers earlier contract versions.
8. Whether a position can reach `applyFill` with stored leverage 0 in practice (an OTC taker that never placed an
   order in the market) was not checked against mainnet data; the code allows it (2.3).
