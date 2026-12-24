# Contracts release v0.1.32

RISE mainnet, chain id 4153. At block 30,494,440 (transaction 132) eight tracked proxies were upgraded to
risex-contracts v0.1.32 (tag `v0.1.32`, `deb89fe34`). This file records the facts the change rests on and the proof
that the reducer follows mainnet across the upgrade.

## 1. The facts, read from the chain

All reads are from the archive node `https://archive.rpc.risechain.com`: the subgraph holds no RISEx perps event
(`docs/audit/2026-11-release-v0.1.31.md`, section 1). The logs were scanned over 30,494,440 to 30,539,003.

`Upgraded(address)` of the tracked proxies and their EIP-1967 slots agree: these eight changed, once, at 30,494,440.

| Proxy | v0.1.32 (from 30,494,440) |
|---|---|
| perps_manager | `0xc9494fc8a332e91453c7e1ea975df30a516ba0b0` |
| orders_manager | `0x550fd141f10719c05c6275d5a411cfa88cd1e0f1` |
| oracle | `0x3e1ce6180bf175afffc4fc7d3b9042ff575ab01b` |
| fee_manager | `0xeca438fe9d2ab0ea8ed258f71b2ebdb283a4ff7f` |
| collateral_manager | `0xb6d732a45b75dbe0c00df86786502c5302435fdc` |
| collateral_limit_keeper | `0x74bc2b8f6a5b9c3a2185c8b63dcced060595c946` |
| authorization | `0x7efc4acba0693225eba37fc7c898f6879b7cad36` |
| router | `0x64b660d2ad2ca56559fc6e405afeae60e55d5f93` |

`funding`, `account_registry`, `stork` and `fallback_oracle` run what they ran under v0.1.31.

The same transaction (logs 487 to 490) made user ids 54 and 14,063 trusted makers, each with a margin scale of
500,000 (half). Over the scanned range nothing emitted `TradingHaltUpdated`, `ImpactCheckConfigured`,
`FeedHoldUpdated`, `FeedEmaConfigured` or `SupportedCollateralToken`. Up to block 30,540,884 the perps manager emitted
238 `Liquidate` and no `ADL`, `Takeover` or `MatchOtcOrder`.

## 2. What changed

- **A partial reduce of an Isolated position settles the closed slice.** Until v0.1.31 it realized nothing and kept
  the whole margin; now the slice's margin and profit go to the balance (`_isolatedSlice`). This holds for a
  placement's fills, a maker's fills, a vault's OTC match and an ADL's counterparties; a liquidation and an ADL's
  target release nothing. It is the one rule on which the reduced releases differ, so the state holds which is on
  (`Perps::isolated_release`): the perps manager's `Upgraded` to `ISOLATED_RELEASE_FROM` turns it on, and an import
  takes it from the versions entry of its block.
- **A forced close is known only by the marker after its fills** (`Liquidate`, `ADL`), so the release is made at the
  fill and taken back at the marker (`Perps::take_back`). Notes of releases live for one transaction.
- **A maker's gap credit** is zero for a fill that realized a profit or a loss, unless the fill flips the position.
- **Trusted makers.** `SetTrustedMaker` and `SetMakerMarginScale` give an account a share of the Cross skew margin to
  post (`marginAtScale`), initial and maintenance. The execution-loss reserve and Isolated margins are not scaled.
- **Trading halt.** A Cross profit in a market whose trading the oracle halted is left out of the free margin, not out
  of the balance health is judged by.
- **State and versions.** `CONTRACTS_TAG` is `v0.1.32` and `STATE_REVISION` 7, so older snapshots are refused and a
  deployment imports again. `config/versions.toml` gains the entry; the two older entries name the v0.1.32 layout.
- **The feed's record and market row changed layout**, so the ring is version 3 and the full set
  version 2: a reader built before is refused, and must be rebuilt.
- **Tools.** `risex-audit replay` takes `--versions` (default `config/versions.toml`), to know which rule its start
  block had. The index builder's version is 5: the new events name accounts, so indexes are built again.
- **Sources at `deb89fe34`.** Of the 101 `@sol` citations, 44 moved and 18 changed or went; the changed ones were read
  again and 109 are locked. The ABI has 160 events; those v0.1.32 dropped are kept, for the older blocks.

## 3. Proof against the chain

Blocks 30,494,341 to 30,504,540 (10,200 blocks, 1,876,544 transactions) were fetched with `shred-indexer backfill`,
replayed with `risex-audit shadow` from a `risex-audit bootstrap` of the block before, and compared with a fresh
`bootstrap` of the last block (`risex-audit diff-snapshots`, every field of the state):

| Range | What it holds | Errors | Different |
|---|---|---|---|
| 30,494,341 to 30,494,540 | the upgrade | 0 | 0 of 14,973 balances, 110,335 positions, 3,987 gap entries, 75 markets, oracles and books |
| 30,494,341 to 30,504,540 | the upgrade and 38 liquidations | 0 | 0 of 14,978 balances, 110,402 positions, 4,315 gap entries, 75 markets, oracles and books |
| 26,946,853 to 26,946,952 | the replay fixture, under v0.1.30 | 0 | 0 of 13,860 balances, 93,434 positions, 1,992 gap entries, 54 markets, oracles and books |

**That the comparison sees the new rule.** Two throwaway builds replayed the 10,200 blocks with the rule broken. With
the release never turned on, 9 positions and 7 balances differ from the chain; with a liquidation's release not taken
back, 6 positions and 6 balances do.

**Margins.** `risex-audit views` compares every account's numbers with the contracts' own views at the block, the two
trusted makers among them.

| Block | Release | Accounts | Numbers compared | Different |
|---|---|---|---|---|
| 26,946,952 | v0.1.30 | 25,100 | 200,800 and 648 of markets | 0 |
| 30,494,340 | v0.1.31 | 27,117 | 216,936 and 900 of markets | 0 |
| 30,504,540 | v0.1.32 | 27,126 | 217,008 and 900 of markets | 0 |

**The replay fixture** (`fixtures/replay`) was made again by its README: the anchor imported at 26,946,852, the end
state its shadow replay.

**The re-label check** of `docs/operations.md`, with the audit tool of `main` (`adc66749`): blocks 26,946,852 and
30,494,340 imported through the v0.1.31 layout and through the v0.1.32 one are equal, 0 different.

**Live.** `shred-indexer run --import --monitor --feed` followed mainnet for ten minutes on the public WebSocket and the
archive node, from the import at block 30,543,536 to 30,544,193: 657 blocks, 0 reducer errors, 0 undecodable logs, 0
fields marked inexact. Its last state against a `bootstrap` of that block: 0 different. In a second run of 112 blocks
`feed-watch` read the ring from the start, 10,011 commits, and exited 0. The machine was building and testing at the
same time, so its latencies say nothing.

**Speed.** `scripts/gate-local.sh`, instructions and bytes allocated against `main` (`adc66749`). The last two columns
are a throwaway build without `Facts::halted_profit`, the field v0.1.32 added to `Totals`: it is what the feed's cases
pay for, one more 256-bit sum in each leg and each total. It stays, because the free margin is wrong without it. The
five cases are accepted (`Perf-Accepted`); every other case is within its bound.

| Case | Instructions | Bytes | Instructions without it | Bytes without it |
|---|---|---|---|---|
| `feed_read` | +3.04 % | +0.40 % | -0.02 % | 0 % |
| `feed_write` | +2.76 % | +0.10 % | +0.24 % | 0 % |
| `monitor_replay` | +2.90 % | +0.10 % | +0.30 % | 0 % |
| `flush_widest` | +2.93 % | +4.38 % | +0.16 % | 0 % |
| `sweep` | +2.45 % | +6.57 % | +1.04 % | -0.06 % |

## 4. Not run

- An ADL, a takeover, a vault's OTC match and a trading halt under v0.1.32: none has happened on mainnet. Unit tests
  only, with values worked out from the Solidity (`crates/risex/risex-state/tests/reduce_isolated.rs`, `margin.rs`).
- `SetTrustedMaker(user, false)`, which clears the scale without an event of its own: unit tests only.
- Latency on a quiet machine: only the instruction counts above.
- `cargo machete` and `cargo deny`: not installed here; CI runs them.
