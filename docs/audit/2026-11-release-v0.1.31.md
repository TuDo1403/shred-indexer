# Contracts release v0.1.31

Plan 39 (`docs/superpowers/plans/2026-11-24-risex-indexer-39-release-v0.1.31.md` at `81f3780c`). RISE mainnet, chain id 4153.
At block 27,364,401 nine tracked proxies were upgraded to risex-contracts v0.1.31 (tag `v0.1.31`, `2b7ec7d84`).
Market 21 was delisted at block 27,529,181 and its positions were settled at block 27,529,353. This file records
the facts the change rests on and the proof that the reducer follows mainnet across both.

## 1. The facts, read from the chain

All reads are from the archive node `https://archive.rpc.risechain.com`. The subgraph
(`https://subgraph.risechain.com/graphql`) was asked first: its `indexedEvents` hold no RISEx perps event (0
`SetMarketLock`, 0 `DelistedPositionSettled`), so it cannot answer either question. The local event log
(`data/mainnet/segments`) holds blocks 26,996,811 to 27,070,179 only, so it cannot either. Both counts below are
therefore `eth_getLogs` filtered by address and first topic, in windows of 5,000 blocks (the node's limit), over
26,616,862 to 27,915,000. One window failed with a reset connection and was asked again.

### Upgrades

Every `Upgraded(address)` (topic `0xbc7cd75a…2d3b`) of the eleven proxies of `config/mainnet.toml` `[emitters]`:
12 logs.

| Block | Proxies | Implementations |
|---|---|---|
| 26,616,862 | perps_manager, orders_manager, funding | the v0.1.30 implementations below (the v0.1.30 upgrade itself) |
| 27,364,401 | perps_manager, orders_manager, oracle, funding, fee_manager, collateral_manager, authorization, account_registry, router | the v0.1.31 implementations below |

`stork` and `fallback_oracle` emitted none. The EIP-1967 slot (`0x360894a1…2bbc`) of every proxy, read at blocks
26,616,861, 26,616,862, 27,364,400, 27,364,401 and 27,915,000, agrees: each of the nine changes once in the v0.1.30
range, at 27,364,401, and `stork` and `fallback_oracle` never change.

| Proxy | v0.1.30 (26,616,862 to 27,364,400) | v0.1.31 (from 27,364,401) |
|---|---|---|
| perps_manager | `0x5562ab69bbbbb160e9cabb983d4ec381717f5c44` | `0xe24d8970a1f9a440d8a9a651edfa66d10d6dcb59` |
| orders_manager | `0x0c041ffb0731b192738d3af43fc69439e1c2bb09` | `0x838f2e944e0274ef98b05ac3adfc206e6895ff22` |
| oracle | `0xee0f869403f59a4177b2c1357d70d31cd53ffac2` | `0x299f9eaf750cffeac8b19b177fd68b4c90398d1e` |
| funding | `0x35d57191142f09125bd8bdf99b583111b33ed8ca` | `0xd272ec309a34b0ab30587ed6c6773685badd4fcd` |
| fee_manager | `0x379a6321f5e3659930c5096d209a6bce0f8acfbd` | `0x121078359b804a0e579b0bfcab28f1e3826dce1d` |
| collateral_manager | `0x13143dd166341fed9fc3b6e87f28d8a36f55f5b0` | `0x2314e7363883323ce3f81ea220c85ad064e7a50b` |
| authorization | `0xcccb0483342d77abc4337f3e12514ec8e78b3e28` | `0x93942b94868f451e40f52b8e4e6a7494f8ea9585` |
| account_registry | `0x531a0c7687cbaf02383b21443619487eb18b91e5` | `0x7cfe6f2843428d085ea4f30770521f6c8b1ea2d5` |
| router | `0xce1be14b2558ea6a473d7ad4e269c1f8b9dffff9` | `0xdadcbbaefb3ed83d6d4b2e68648b3d0f6d715f1f` |
| stork | `0x376adc2c9698e6f3a8ad7a52810c5341dc7cdef0` | same |
| fallback_oracle | `0x36996d275fe79d5b24752346329d8a6b361c5918` | same |

### No market was locked under v0.1.30 rules

Every `SetMarketLock(uint16,bool)` (topic `0x50d8708f…6df4`) from perps_manager over the same range: one log, at
block 27,529,181 (log 455, tx `0x58a8507c…e1c0`), `SetMarketLock(21, false)`, the delist. None falls in 26,616,862
to 27,364,400, so the new meaning of `SetMarketLock` needs no per-block rule switch. The delist itself is the check
that the query finds what it looks for.

## 2. What changed

- `config/versions.toml`: an entry `v0.1.31` from block 27,364,401, and on both reduced entries the implementation
  of every proxy (section 1). `risex_store::REDUCED_TAGS` is `["v0.1.30", "v0.1.31"]`: history serves state over
  either label. `CONTRACTS_TAG` is `v0.1.31` and `STATE_REVISION` 5, so older snapshots are refused.
- `audit/` sources at v0.1.31 (`2b7ec7d84`): 26 `@sol` lines moved; three bodies changed: `getPerpsPrices` (the
  delisted return), `_offPrimary` (inlined, same logic) and `onTakeLevel` (two storage parameters became locals,
  same logic). The layout only adds: `PerpsPriceState.delisted` in what was padding, so older blocks read false.
- The ABI decodes `DelistedPositionSettled` and the ERC-1967 `Upgraded`.
- A delisted market's oracle: `SetMarketLock(m, false)` from the perps manager sets `MarketOracle::delisted`; its
  four prices are then the stored impact bid (the settlement price the delist wrote), with no feed read, so halted
  or stale feeds do not matter. `SetMarketLock(m, true)` relists and moves the funding cursor to the block time
  (`restartFunding`, which emits nothing). The importer reads `price.delisted`.
- `DelistedPositionSettled` closes the user's whole position at the settlement price with no fee and funding up to
  the market's accumulated, through the same fill as any trade: a long sells for `mulWad(|size|, P_s)`, a short buys
  back for `mulWadUp`. A realized profit other than the event's, or a settlement in a market not delisted in the
  mirror, is `ReduceError::DelistSettlement` and writes nothing. Of the 35 positions settled on mainnet, 3 were
  Isolated (read with `getPosition(21, account)` at block 27,529,352): the contract closes them through the same
  `applyFill` and credits the same token balance, so the mirror does too.
- An `Upgraded` log of a tracked proxy to an implementation the versions file does not list for its block (the
  entry holding it or the one before) stops a run: `contracts upgraded at block N: <proxy> now runs <address>,
  which config/versions.toml does not list`. Checked on the sealed side only. An upgrade made while nothing was
  following leaves no log in front of a fresh import, so `run --import` also reads every tracked proxy's EIP-1967
  slot at the import block and refuses one the file does not list (`at block N <proxy> runs <address>, …`); an import
  at 27,925,444 passed it.
- A delisted market's external mark (`getPerpsExternalMarkPrice`, `MarketView.external_mark`) is the settlement price
  too: the final review found it still read the mark feed.

## 3. Proof against the chain

All snapshots compared with `risex-audit diff-snapshots`, every field of the state: balances, books, fee tiers,
gaps, markets, oracles, positions and the registry.

**The delist range.** Blocks 27,529,171 to 27,529,360 (190 blocks, 35,496 transactions, 144,304 logs) fetched from
the archive node with `shred-indexer backfill` into one segment, anchored at `risex-audit bootstrap --block
27529170`. `risex-audit shadow` from the anchor to each point, then compared with a fresh `bootstrap` of that block:

| To block | What it holds | Shadow errors | Different |
|---|---|---|---|
| 27,529,181 | the delist | 0 | 0 |
| 27,529,353 | the 35 settlements (and 3 `CancelOrder`) | 0 | 0 of 14,064 balances, 96,700 positions, 57 markets, 57 oracles, 57 books, 2,532 gap entries, 454 fee tiers, 25,374 registry entries |
| 27,529,360 | | 0 | 0 |

So every `OracleData` of market 21 after the delist passed, market 21's four prices are the chain's, and the 35
settled users' positions, balances and the open interest equal the chain's. The log (an anchor of 4.2 MB and a
3.0 MB segment) is over the size the replay fixture keeps in git, so it is not committed:
`crates/risex-history/tests/delist.rs` replays `recordings/delist-27529170` when it is there (made with the commands
above, then `risex-audit history anchor`), and says it is absent otherwise. With the delist arm disabled it fails at
block 27,529,182 with `MarkCheckpoint` for market 21.

**Across the upgrade.** The local log ends at block 27,070,179, so blocks 27,364,301 to 27,364,500 were fetched the
same way: two segments, labelled `v0.1.30` up to 27,364,400 and `v0.1.31` from 27,364,401. Shadow from a bootstrap
of 27,364,300: 0 errors; against a bootstrap of 27,364,500: 0 different (13,993 balances, 95,502 positions, 57
markets). Then `shred-indexer run --snapshot` of that bootstrap against the archive node for 40 s: it caught up 194
blocks to 27,364,494, through the nine `Upgraded` logs at 27,364,401, with no stop, 0 reducer errors and 0 logs that
did not decode (exit 1 only because a 40-second run ends before catch-up does).

**The replay fixture** (`fixtures/replay`) was made again, since its snapshots are of the older reducer: the anchor
imported again at 26,946,852 and the end state its shadow replay (0 errors), equal to a bootstrap of 26,946,952
(0 different). The new anchor differs from the old recording only in its gap book (1,911 entries, the old 2,152);
every other count is equal.

**Live.** `shred-indexer serve` from an empty data directory, built from this branch merged with `main` at plan 38
(`a79d0f8`; the merge is not part of this branch: only `bin/risex-indexer/src/main.rs` conflicts, and `live_run`
needs `versions` loaded and passed as on this branch), archive node for the import, public WebSocket for shreds:
it imported block 27,922,370 (2 minutes) and followed mainnet for 15 minutes to block 27,923,512, 1,141 blocks
sealed. `/healthz` was `200 ok` at every minute; `stopped` and `parked` stayed 0, `errors.jsonl` is empty: no
`MarkCheckpoint` for market 21, no `DelistSettlement`. The stream reconnected three times ("no frame within 5 s").

**Speed.** Three 60-second `shred-indexer run`s on the public endpoints, one after another from the live run's
state, nothing else running, `shred_to_applied` read from `--metrics` at 57 s:

| Run | mean | p50 | p99 | samples | blocks |
|---|---|---|---|---|---|
| 1 | 43.4 us | 31 us | 255 us | 17,596 | 80 |
| 2 | 50.6 us | 31 us | 319 us | 13,045 | 62 |
| 3 | 56.1 us | 39 us | 415 us | 10,463 | 61 |

Plan 38 measured 84 to 110 us for `run` on this machine (with an index builder working beside it in some runs); these
are below it, within the machine's noise, and the code adds nothing to the shred path: the upgrade check reads the
sealed block only, and the new reducer arms run only on their own events. `scripts/gate-run.sh` against `origin/main`:
every case equal except `reduce_oracle` (+1 allocation) and `reduce_all`/`reduce_reporting` (+4 % bytes), which the
replay fixture's new anchor causes (its smaller gap book), not code: at `b10d84e`, where the fixture changed and the
reducer did not, the counts are already the new ones, and from `e0568ba` to the head every case is 0 %. The commit
`f35bffa` carries `Perf-Accepted: reduce_oracle` with that reason.

## 4. Not run

- `typos`, `cargo machete` and `cargo deny`: not installed here; CI runs them.
- A relist (`SetMarketLock(m, true)` and the `restartFunding` it implies): it has never happened on mainnet; unit
  tests only (`crates/risex-state/tests/reduce_delist.rs`).
- `VenueTransferred`: never emitted on mainnet, and its contract is not tracked (its perps legs emit the collateral
  events the reducer reduces).
- An `Upgraded` of a tracked proxy to an implementation the file does not list, and an import refused for one: only
  in tests; on mainnet every implementation so far is listed.
- `risex-audit views` on market 21 after the external-mark fix (unit-tested only).
- A replay over the local event log (`data/mainnet`), as the plan asked for both questions of section 1 and for the
  upgrade: it holds only blocks 26,996,811 to 27,070,179, so the archive node stood in for it.
- A `serve` built from this branch alone: `serve` is on `main` only (plan 38 merged during this work).
