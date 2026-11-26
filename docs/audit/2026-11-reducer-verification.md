# Reducer verification against mainnet (contracts v0.1.30)

Date: 2026-11-11. Tool: `risex-audit verify` (plan 3). Input: the 238 distinct transactions of the plan 2 sample
(`recordings/attribution.jsonl`), all after the v0.1.30 upgrade block 26,616,862. Verdicts:
`recordings/verdicts.jsonl` (not committed; regenerate with the command in section 5).

## Result

| | Transactions | Values compared |
|---|---|---|
| Sampled | 238 | 1,373 |
| With at least one event the reducer acts on | 121 | 1,373 |
| Values the transaction changed | | 410 |
| Every compared value equal, nothing inexact | 114 | |
| Equal, with one or more positions reported inexact | 7 | |
| With a mismatch | 0 | |
| With an error | 0 | |

- No value the reducer computed differs from what the transaction left in storage.
- 410 of the 1,373 compared values were changed by their transaction. Those are the evidence for the arithmetic.
  The other 963 (market config, a leverage or margin mode no event in the transaction sets, registry ids) only
  show that the reducer left alone what the chain left alone.
- No transaction wrote a position, collateral balance, open interest, market config or funding value that the
  checks did not cover: every such slot in plan 2's attribution rows belongs to an entity one of the
  transaction's handled events names.
- 7 transactions contain a position the reducer reports as inexact instead of computing (section 2). Their
  affected fields are left out of the comparison; everything else in them was compared and is equal.
- The other 117 transactions emitted only events the reducer ignores (order placement and cancellation with no
  fill, oracle updates), so nothing was compared for them.

## 1. How a transaction is verified

1. The node's `prestateTracer` gives every storage slot the transaction read or wrote, with its value before.
2. The reducer is seeded from that pre-state with only the positions, balances, markets and funding state the
   transaction's events name.
3. The events are applied in log order.
4. Every seeded field is compared with the value the transaction left (the tracer's diff, or the pre-state value
   when the diff does not list the slot).

A field the reducer needs that the transaction never touched is an error for fields the event must read. Two
kinds of field are allowed to be untouched, and are then required to stay at zero in the reducer: the collateral
balance of a fill (the contract skips the write when the realized profit is zero) and the position of a leverage,
margin-mode or isolated-balance change.

## 2. Per event

"Exact" counts transactions where every compared value is equal and no position is inexact.

| Event | Transactions | Exact | Inexact | Values compared |
|---|---|---|---|---|
| `OnTakeLevel` | 50 | 50 | 0 | 612 |
| `OnSettleMakerChunk` | 38 | 31 | 7 `IsolatedMakerCredit` | 565 |
| `MatchOtcOrder` (all four are takeovers) | 4 | 4 | 0 | 84 |
| `Liquidate` with `CollectedLiquidationFees` | 6 | 6 | 0 | 83 |
| `DepositedCollateral` | 4 | 4 | 0 | 8 |
| `WithdrawnCollateral` | 5 | 5 | 0 | 10 |
| `UpdateLeverage` | 6 | 6 | 0 | 40 |
| `UpdateMarginMode` | 3 | 3 | 0 | 21 |
| `UpdateIsolatedPositionMarginBalance` | 3 | 3 | 0 | 21 |
| `SettleFundingRate` | 3 | 3 | 0 | 9 |
| `SetDividendYield` | 1 | 1 | 0 | 3 |
| `AccountRegistered` | 3 | 3 | 0 | 3 |

A transaction with several events appears in several rows, so the rows do not add up to the totals.

Inexact, by reason:

- **`TakerFlip`, 0 transactions.** A taker placement that takes the position through zero to the other side is
  not applied: the contract settles the crossing level in slices split around a maker order, and no event
  carries the split. No sampled transaction does this. Owner: plan 4 (the order-book queue). Five sampled
  placements buy a short exactly to zero, which the contract also settles in slices; the reducer applies those
  as one fill and all five are exact (section 4).
- **`IsolatedMakerCredit`, 7 transactions** (two makers, users `0x960` and `0xaf6`, market 1). The fill itself is
  applied and size, quote, funding snapshot, leverage and collateral are compared and equal. Only
  `isolatedUsdcBalance` is left out: it also takes the resting-gap credit. Owner: plan 5 (mark price and resting
  gaps).

## 3. Defects found

- **Reducer: none.** No formula had to change after the first mainnet run.
- **Verifier: one.** The first run reported 6 errors, all liquidations: the surcharge receiver in
  `CollectedLiquidationFees` is an address, and the verifier looked its user id up in the registry's
  address-to-id mapping, which the transaction never reads (the contract holds the receiver as a user id in the
  fee storage). Fixed by seeding it from `liquidationFeeReceiverId`. Test: `liquidation_fixture_verifies`.
- **Verifier, from review: two gaps in what it could show, both closed.** It only looked at entities the events
  name, so a write to anyone else's position or balance would have passed unseen; it now reports every written
  in-scope slot no check covers (`an_in_scope_write_no_event_names_is_reported`; 0 found). And its count of
  compared values included values no event could move; it now also counts the changed ones
  (`a_changed_value_is_counted_apart_from_one_that_only_stayed_equal`).
- **Plan: one test case could not fail as written.** A Buy quote of `2^127` gives a stored quote of `-2^127`,
  which fits `int128`. The overflow test uses a Sell instead (`overflow_leaves_the_position_unchanged`).

## 4. The three identities the research left untested

| Identity (research section) | Verdict | Evidence |
|---|---|---|
| Liquidation fee shortcut (2.1): the event's `liquidationFee` can stand in for the raw surcharge minus the flush's excess | Confirmed | 6 liquidation transactions, 83 values, all equal. None of them flipped |
| Exactly-flat equivalence (2.1, 5.1): a placement that buys a short exactly to zero, settled in slices by the contract, equals one aggregate fill | Confirmed, and now used by the reducer | 5 transactions, 60 values, all equal; one is Isolated (`flip_to_flat_fixture_verifies_exactly`) |
| Incremental funding rule (2.13) | Confirmed for the part the reducer keeps | 3 `SettleFundingRate` and 1 `SetDividendYield` transactions: `accumulated`, `currentFundingRate`, `lastUpdatedAt` equal. The premium-sum half of the rule (`SnapshotPremiumIndex`) is not reduced and was not tested |

The reducer decides at the placement's `PlaceOrder`, from the stored size and the placement's total: it ends on
the other side of zero (not applied, `TakerFlip`), or it does not (one fill). One case is applied and still
reported: a liquidation that buys a short exactly to zero. There the slices charge the raw surcharge and the
flush refunds the excess, and that the totals equal the event fees is derived from the code but has no mainnet
transaction behind it, so the `Liquidate` marker of such a placement marks the position `TakerFlip`.

## 5. What this does not show

- **The sample is 238 transactions.** Thin cases: 4 OTC matches (one takeover episode), 6 liquidations, 3 funding
  settlements, 1 dividend.
- **Not exercised at all:** ADL, vault OTC, `OpenMarket`, `UpdateMarketConfig`, market and relayer fee tiers,
  default fees, a liquidation surcharge with no receiver, a taker placement that ends on the other side of zero,
  a liquidation that buys a short exactly to zero (applied, but reported inexact), a deposit or withdrawal in a token other than USDC.e.
- **The uncovered-write check depends on plan 2's rows.** It names slots from `recordings/attribution.jsonl`; a
  slot plan 2 could not name (0.1% of them, all order slots) is not classified: in a contract whose fields the checks
  cover it is uncovered, in the orders manager it is `replay`'s, and a transaction verified by `--tx` alone gets no
  such check.
- **Fee tiers are reduced but not compared with storage.** `UpdateFeeTier` appears in 2 transactions; only the
  registry lookup beside it was compared.
- **Each transaction is verified alone.** State carried from one transaction to the next (the taker accumulator
  across logs is covered; drift over many transactions is not) is for the replay test of a later plan.
- **Step size and step price are read from storage**, so whether `OpenMarket` reports the stored values (research
  open question 2) is still open.

Reproduce:

```bash
cargo run --release -p risex-audit -- verify --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --from-rows recordings/attribution.jsonl --out recordings/verdicts.jsonl
```
