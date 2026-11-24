# Contracts release v0.1.31

Plan 39 (`docs/superpowers/plans/2026-11-24-risex-indexer-39-release-v0.1.31.md`). RISE mainnet, chain id 4153.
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
