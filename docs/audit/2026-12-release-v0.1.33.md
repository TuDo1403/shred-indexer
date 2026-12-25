# Contracts release v0.1.33

RISE mainnet, chain id 4153. At block 30,581,816 (transaction 457) one tracked proxy, the fee manager, was upgraded to
risex-contracts v0.1.33 (tag `v0.1.33`, `623e454d3`). This file records the facts the change rests on and the proof
that the reducer follows mainnet across the upgrade.

## 1. The facts, read from the chain

All reads are from the archive node `https://archive.rpc.risechain.com`.

The transaction `0x53a94538569126f33bae10b724234a9b3dff4d7dd3eecc328d36a6d4c3101d96` holds the fee manager's `Upgraded`
and the access manager's `TargetFunctionRoleUpdated`, which maps `setGrowthDiscount` (`0x91fa1342`) to role 6, the
exchange admin's. No other tracked proxy was upgraded.

| Proxy | v0.1.33 (from 30,581,816) |
|---|---|
| fee_manager | `0x61ba83f17e36d050e1cf0ba32f107ab86f27fdbc` |

**No growth discount has been set.** The fee manager emitted no `UpdateGrowthDiscount` from 30,564,636 (the block the
new implementation was deployed at) to 30,605,648, and `getGrowthDiscount` read zero for all 75 perps and both spot
markets (at about block 30,602,400).

## 2. What changed

- **A growth discount per protocol and market** (`FeeStorage.growthDiscountBps`, appended to the struct). `_getFeeBpsByUserId`
  scales the tier's maker and taker rates by `1 - discount`, rounding up, before the builder fee, and holds the taker
  rate at or above the lower of the fee envelope's taker floor and the undiscounted rate.
- **No fill rule changes.** Every order stores and emits the rates it was placed with, already discounted, and a fill
  charges those. The one other reader is the contracts' sizing of a partial liquidation, whose orders emit what they do.
- **State.** The perps protocol's discounts are held beside its fee tiers (`State::growth_discount`), reduced from
  `UpdateGrowthDiscount` and read by an import. Spot's discounts are not, as spot's fee tiers are not. Neither is the fee
  envelope, so a consumer that wants a new order's taker rate under a discount needs the floor from the chain.
- **Versions.** `CONTRACTS_TAG` is `v0.1.33` and `STATE_REVISION` 9, so older snapshots are refused and a deployment
  imports again. `config/versions.toml` gains the entry; the three older reducer entries name the v0.1.33 layout.
- **Sources at `623e454d3`.** One `@sol` citation moved (`_addBuilderFeeBps`), 114 are locked. The ABI has 161 events.
  The layout differs from v0.1.32's by the one mapping.

## 3. Proof against the chain

**Across the upgrade.** Blocks 30,581,716 to 30,591,715 (10,000 blocks, 1,914,894 transactions) were fetched with
`shred-indexer backfill`, replayed with `risex-audit shadow` from a `risex-audit bootstrap` of the block before, and
compared with a fresh `bootstrap` of the last block (`risex-audit diff-snapshots`, every field of the state): 0 reducer
errors, 0 undecodable logs, **0 different** of 14,997 balances, 110,755 positions, 4,389 gap entries, 580 fee entries, 75
markets, oracles and books, and spot. Two fields were marked inexact, both `TakerFlip` (market 59, user 24472 at
30,586,391; market 2, user 7870 at 30,588,852).

**The re-label check** of `docs/operations.md`, with the audit tool of `main` (`0312c405`): blocks 26,946,852,
30,494,340 and 30,581,815 imported through the v0.1.32 layout and through the v0.1.33 one are equal, 0 different.

**The replay fixture** (`fixtures/replay`) was made again by its README: the anchor imported at 26,946,852, the end
state its shadow replay, 0 different from a fresh import at 26,946,952.

**Live.** `shred-indexer run --import --monitor --feed` imported at block 30,605,411 and followed mainnet for ten
minutes to 30,606,119: 708 blocks, 0 reducer errors, 0 undecodable logs, 0 fields marked inexact. Its last state against
a `bootstrap` of that block: 0 different. The run exited 1: the shred stream disconnected three times and fewer than half
of the blocks sealed from shreds, while the machine was building at the same time.

**Speed.** `scripts/gate-local.sh` against `main` (`0312c405`): all 18 cases ok, no instruction count moved by more than
0.04 %, none of allocations or bytes moved.

## 4. Not run

- A growth discount on mainnet: none has been set. The reducer and the import are covered by unit tests only.
- `cargo machete` and `cargo deny`: not installed here; CI runs them.
