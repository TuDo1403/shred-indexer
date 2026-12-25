# RISEx spot in the indexer: design

Spot trading is live on RISE mainnet since the v0.1.32 upgrade (block 30,494,440): two markets, XAUT/USDC (32769) and
ETH/USDC (32770). The indexer follows perps only. This adds spot to the same state, checked with the same strictness.

## Approaches

The open decision was what a spot mismatch does.

- **Stop the run (picked).** A spot event that contradicts the state is a cause like a perps one: exit 2, state discarded.
  One trust for the whole state; a fault in spot also stops perps.
- **Isolate spot.** Drop the spot part, keep perps running, raise an alert. Perps survives a spot fault, but the state is
  then right in one half and silent in the other, and every consumer has to ask which.

## What is built

**State.** `State` gets a third part beside `Shared` and `Perps`: `spot: Option<Spot>`. `None` is a state that does not
follow spot: one imported before v0.1.32, and every state until an import seeds it. Its spot events are then ignored.
A state never starts following spot in the middle of a replay, because the balances before that point are unknown.

`Spot` holds the markets (base, quote, grid), an order book mirror per market (the existing `Book`), the token
manager's balance of each account in each token, the decimals of each token, and the fees collected in each token.

**Locked balances are derived, not stored.** The contracts accept only an exact grid
(`LibPriceLevelQueue.requireExactConfig`: `stepSize * stepPrice` is a multiple of `1e18 * 1e6`), so nothing is rounded and
an order's lock is a function of its unclaimed steps: `quote + max(0, fee)` for a buy at the order's combined maker rate,
the base size for a sell. Checked on mainnet at blocks 30,495,000 and 30,539,000 for users 54 (32 orders) and 17249:
equal to the wei, in the market and in total.

**Invariants.**

| Invariant | Checked |
|---|---|
| A balance event's old balance is ours | every event, live |
| A maker settlement is the one our book predicted, at the order's rate | every event, live |
| A cancel names an order our book holds, a taker placement is closed in its transaction | every event, live |
| Stored locks equal what the resting orders imply | tests; `risex-audit spot` |
| The token manager holds at least the balances plus the fees | `risex-audit spot`; the surplus is printed, since anyone can send tokens in |
| All spot state equals contract storage | `risex-audit diff-snapshots` against a fresh import |
| Projected and available balances equal the contracts' views | `risex-audit spot` |

**Views and API.** For each token an account has anything in: the stored balance, the balance with the pending maker
fills applied, what is locked, and what is available. The API's account state gets `spot`, a list, or `null` where the
state does not follow spot. The stored history keeps it per account, so a past point is read and not replayed.

## Decisions

- **Tracked contracts.** `spot_manager` and `token_manager` join `[emitters]`, for every version entry, as the limit keeper
  and USDC.e did. The state revision goes up, so older anchors are set aside and the first start imports again;
  `docs/operations.md` section 17 already describes the release step (seal or remove `log/open.rxl`).
- **Token decimals** are a new table `[spot_tokens]`. `[tokens]` means collateral, tracked for `Transfer`, which spot tokens
  are not. A token the token manager lists and the table lacks refuses the import and stops the run.
- **Builder fees and the deferred reserve are read, not mirrored.** `CollectedBuilderFees` names no protocol and the
  reserve emits nothing, so events cannot give either. The audit reads builder fees from storage.
- **Not held:** order size limits, the price band, the market lock, spot fee tiers. No formula here reads them.
- **The perps path pays nothing.** Spot touches go to their own list, so the liquidation monitor is not woken by them.

## Non-goals

No spot liquidation monitor (spot has no leverage), no spot history before the first v0.1.32 import, no spot market data
API, no isolation of spot faults.

## Risk

The planned custody merge (one ledger `balance[token][userId]` at the collateral manager's address) moves these balances.
The balance part of the reducer, import and audit will need rework then; books, locks and views will not.
