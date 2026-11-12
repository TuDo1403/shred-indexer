# Views against the contract's views on mainnet

Date: 2026-11-12. Tools: `risex-views` (`account_view`, `sweep`, `unhealthy`, `market_view`,
`size_until_price`) and `risex-audit views` (plan 8). Chain: RISE mainnet (4153), contracts v0.1.30. The
chain's views were read from `https://archive.rpc.risechain.com` through Multicall3 `aggregate3` with
`allowFailure`, 250 calls per request, 16 requests in flight. Output files are not committed; regenerate them
with the commands in section 7.

Every number below is from the committed code (`5754b73`). Comparisons 1 and 2 were first run before the
review fixes on the 13,766 swept accounts with the same result; the runs below are the record.

The claim tested: what the risk bot reads from the chain per account and per market can be computed from
the local state alone, and equals the contract's own views at the same block, for every account.

## 1. What is compared

For every registered account, at the snapshot's block:

| Number | Local | Chain |
|---|---|---|
| `collateral` | `balances.collateral` | `getTotalTokenBalanceInUSDC` |
| `im` | `total.im` | `getTotalCrossInitialMargin` |
| `mm` | `total.mm` | `getTotalCrossMaintenanceMargin` |
| `unsettled` | `total.unsettled` | `getTotalCrossUnsettledUsdc` |
| `usage` | `total.usage` | `getTotalIsolatedMarginUsage` |
| `crossBalance` | `balances.cross_balance` | `getCrossMarginBalance(collateral just read, account)` |
| `unhealthy` | `cross_health != Healthy` | `getCrossMarginBalance < getTotalCrossMaintenanceMargin`, as the bot derives it |
| active markets (one set) | legs with a projected size or open resting size | the bits of `getActiveMarkets` |

For every market: the four prices of `getPerpsPrices`, `getPerpsExternalMarkPrice`, `getBestPrice` of each
side, the three fields of `getFundingPayments`, and `getTotalSizeUntilPrice` of each side to a bound one
percent inside the mark (so the bound cuts through the book): 12 numbers.

Rules:

- A number the view does not know (`None`) is not compared, and the account is counted by its reason. A
  number the view knows where the chain reverts is a difference. A market view the chain reverts on must be
  `None` locally.
- Accounts are the sweep's (a position with a size, an order or a collateral balance) plus every other
  registered account, whose view is flat and whose chain numbers must be zero. An account the state missed
  entirely is therefore still compared.
- **Active markets are compared as equal sets**, not as the plan wrote it. `getActiveMarkets` does not return
  the raw bitmap: it prunes it to the markets that are active after projected fills, a position with a size
  or an order with projected open steps (`PerpsAccount.sol:51-56`,
  `LibDeferredPortfolioProjection.pruneInactive`, `LibDeferredMarketProjection.isProjectedActiveMarket`). So
  it does not lag, and a market on either side only is a difference. A leg whose book or projection is
  unknown is left out of both sets.
- A call that fails inside a batch is asked again on its own before it counts as a revert, so a batch short
  of gas cannot read as reverts. None was needed.
- The command sets the state's block time to the snapshot's timestamp first. An imported snapshot does not
  carry it (the importer never sets it; the follower sets it with each block), and feed freshness is judged
  against it.

## 2. The three states

1. **Fresh import** at block 26,708,573 (`risex-audit bootstrap`: 30,581 requests, 1,308 s).
2. **Carried over the recorded window**: an import at block 26,708,333 (1,300 s), then `risex-audit shadow`
   over the 240 recorded blocks 26,708,334 to 26,708,573 (58,185 transactions, 0 reducer errors, 0 inexact).
3. **Followed live**: an import at block 26,872,197 (30,733 requests, 1,305 s), then `risex-indexer run` for
   900 seconds, whose sealed state at its last block 26,874,414 was written as a snapshot.

| Live run | |
|---|---|
| Blocks applied | 2,217 (26,872,198 to 26,874,414) |
| Caught up from receipts | 1,681 in 365 s |
| Sealed from shreds / from receipts | 519 / 1,698 |
| Transactions taken from shreds | 67,446 |
| Rollbacks, stream gaps | 8, 0 |
| Reducer errors, inexact positions | 0, 0 |
| Pending state equal to sealed at the end | yes |

## 3. Results

| | 1. Fresh import | 2. Carried, recorded window | 3. Followed live |
|---|---|---|---|
| Block | 26,708,573 | 26,708,573 | 26,874,414 |
| Accounts compared | 24,948 | 24,948 | 25,065 |
| Of those, found by the sweep | 13,766 | 13,766 | 13,833 |
| Account numbers compared | 199,584 | 199,584 | 200,520 |
| **Account numbers different** | **0** | **0** | **0** |
| Accounts with an unknown number, by reason | none | none | none |
| Accounts without an address | 0 | 0 | 0 |
| Markets | 54 | 54 | 54 |
| Market numbers compared | 648 | 648 | 648 |
| **Market numbers different** | **0** | **0** | **0** |
| Cross accounts below maintenance, local / chain | 5 / 5 | 5 / 5 | 5 / 5 |
| Isolated positions not healthy (local only) | 0 | 0 | 0 |
| Active markets (legs) | 6,521 | 6,521 | 6,546 |
| Isolated positions with a size | 1,129 | 1,129 | 1,130 |
| Pending maker chunks at the block | 0 | 0 | 0 |
| Markets without a mark / without a book | 0 / 0 | 0 / 0 | 0 / 0 |
| Calls asked again alone | 0 | 0 | 0 |
| Sweep of every account | 44 ms | 52 ms | 46 ms |
| Exit code | 0 | 0 | 0 |

Every compared number is equal in all three states: eight per account (seven numbers and the set of active
markets) and twelve per market. "Below maintenance" is itself one of the compared numbers, so the five
accounts are the same five on both sides.

**Control.** The fresh import of block 26,708,573 compared with the chain's views 27 blocks later
(`--block 26708600`): 10,930 account numbers of 2,755 accounts differ (2,754 `im`, 2,754 `mm`, 2,706
`crossBalance`, 2,704 `unsettled`, 6 active markets, 4 `collateral`, 2 `usage`) and 464 of the 648 market
numbers, and the command exits 1. So the comparison is not vacuous.

**Sweep time.** `sweep` alone on the loaded state, one thread, release build, on the development machine
(Apple silicon): 43 to 52 ms over the seven runs made for this document, for 13,766 to 13,833 accounts and 6,521 to 6,546 legs, with no
pending fills to project. That is under a twentieth of the bot's one-second block, so no incremental index
is needed for a full sweep per block. A single `account_view` was not timed.

## 4. What the three states contained, and what they did not

Contained:

- Every registered account (about 25,000), 54 markets, all with a book and a mark.
- Cross and Isolated positions: 1,129 Isolated positions with a size, whose `usage` (isolated balance, order
  notional at the orders' prices, reserve) equals `getTotalIsolatedMarginUsage`.
- Accounts with resting orders and no position, accounts with collateral only, registered accounts with
  nothing.
- Five Cross accounts below maintenance, equal on both sides. Whether each is in the liquidation band or the
  closeout band was not tabulated.
- A state carried by the reducer (240 recorded blocks) and one followed live through 8 rollbacks.

Not contained, so resting on unit tests only:

- **Pending maker chunks.** No book held an unsettled fill at any of the compared blocks, so the projected
  position and the profit realized by pending chunks were not exercised against the views here. (Plan 5
  compared the projection with the views for one user.)
- **A stale or missing mark**, and therefore the chain reverting where the view is `None`.
- **A market without a book**: `NoBook` legs, and the rule that such a market is a leg of every account.
- **An Isolated position below its maintenance margin.** The chain has no view of an Isolated position's
  balance or health in any case; `MarketLeg.isolated` is checked only through its inputs.
- An account holding a second collateral token (mainnet has one), unknown gaps, a failed projection.
- An account the sweep finds and the registry mirror does not know.

## 5. What the risk bot reads today

| Bot read | Answered by | Status |
|---|---|---|
| `getTotalTokenBalanceInUSDC` | `AccountView.balances.collateral` | Proven: equal for every account in 3 states |
| `getActiveMarkets` | `AccountView.markets` with a size or open resting size | Proven: equal sets for every account |
| `getTotalCrossMaintenanceMargin` | `AccountView.total.mm` | Proven |
| `getCrossMarginBalance` | `AccountView.balances.cross_balance` | Proven |
| Cross health (`balance < mm`) | `AccountView.cross_health` | Proven for healthy against not healthy; the two unhealthy bands have no view |
| `getTotalCrossInitialMargin`, `getTotalCrossUnsettledUsdc`, `getTotalIsolatedMarginUsage` | `AccountView.total.im`, `.unsettled`, `.usage` | Proven |
| `getPosition` | `MarketLeg.position` | Not compared here. With no pending chunk it is the stored position, which plan 7 compares with storage |
| `getTotalOpenOrders` | `MarketLeg.buy`, `.sell` | Not compared directly; they are inputs of `im`, `mm` and `usage`, which are equal |
| Isolated health, computed in the bot | `MarketLeg.isolated`, `.isolated_health` | Not proven: no view exists; unit tests on plan 5's functions |
| `getMarkPrice`, `getIndexPrice` (`getPerpsPrices`) | `MarketView.prices` | Proven: 54 markets in 3 states |
| External mark | `MarketView.external_mark` | Proven |
| `getFundingPayments` | `MarketView.funding` | Proven |
| `getMarketConfig` | the state's `Market` | Not compared here; plan 7 compares it with storage |
| `getBestPrice` | `MarketView.best_bid`, `.best_ask` | Proven: both sides of 54 markets |
| `getTotalSizeUntilPrice` | `size_until_price` | Proven at one bound per side per market (one percent inside the mark) |
| `getEpochsBehind`, rate limits, access control, the XLP sidecar, token balances outside the collateral manager | not mirrored | Out of scope |

## 6. Not verified

- Everything listed as not contained in section 4.
- `MarketView.open_interest` (no view in the call list; plan 7 compares the field with storage).
- `size_until_price` at other bounds, and best prices after a cancel or a reduce-only adjustment empties a
  level that still has pending fills: only the contract's `clearTickLevelIfEmpty` was read.
- Whether `getTotalIsolatedMarginUsage` reverts without a mark. The view reports no usage there.
- The time of one `account_view`, and the sweep with pending fills to project, on a peak-trading state, or on
  the bot's hardware.
- The block time a followed state carries: the command overrides it with the snapshot header's.
- Whether the archive node's views at an old block are right. The two sides are independent in states 2 and
  3 (events against the contract's own code), not in what the node serves.
- The runtime handle to the live state and the bot's integration: out of this plan.

## 7. Reproduce

Snapshots as in `docs/audit/2026-11-bootstrap-shadow.md` section 7 (`c.snap`: import at 26,708,573; `b.snap`:
import at 26,708,333 shadowed to 26,708,573; `e.snap`: the end snapshot of a live run). Then, for each:

```bash
cargo run --release -p risex-audit -- views --config config/mainnet.toml --snapshot c.snap --rpc https://archive.rpc.risechain.com --out views-c
```

The control:

```bash
cargo run --release -p risex-audit -- views --config config/mainnet.toml --snapshot c.snap --rpc https://archive.rpc.risechain.com --block 26708600 --out views-control
```

`views` prints its report, writes it to `<out>/report.json` and the differing numbers to
`<out>/views.jsonl`, and exits 1 when a number differs or a swept account has no address.
