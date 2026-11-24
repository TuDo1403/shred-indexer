# Contracts Release v0.1.31 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The reducer follows RISE mainnet across the v0.1.31 upgrade (block 27,364,401) bit for bit, delisted markets included, and the next upgrade stops the indexer with a cause that names it.

**Architecture:** One reducer covers both contracts labels, v0.1.30 and v0.1.31. v0.1.31 adds behaviour (delisting, settling delisted positions); it does not change any event the reducer already reduces, so there is no per-block rule switch, only new event arms. A delisted market's oracle serves its frozen settlement price. `DelistedPositionSettled` closes a position at that price. Contract upgrades are checked on the sealed side against the implementations `config/versions.toml` lists, so nothing new lands on the pending path.

**Tech Stack:** Rust workspace (`risex-*` crates), alloy `sol!` ABI (`crates/risex-abi/abi/risex_events.json`), the existing gates under `scripts/` and `crates/risex-gate`.

**Spec:** No separate design doc. The binding sources are:
- the contracts at tag `v0.1.31` (`2b7ec7d84`) in `/Users/tudo/repo/rise/risex-contracts` (read-only);
- `docs/integrations/perps-mark-price-indexing.md` at that tag, section 6 (delist);
- the research summarised under "Facts" below. It was verified in code at both tags and on mainnet.

## Facts (from research, 2026-11-24)

- **Upgrade:** at block 27,364,401 (2026-11-18 02:49 UTC) nine tracked proxies moved to v0.1.31. `stork` and `fallback_oracle` did not move. The oracle's block was found by binary search on its EIP-1967 slot; the other eight were only seen to differ between blocks 27,364,400 and now.

  | Proxy (`config/mainnet.toml`) | v0.1.30 implementation (at 27,364,400) | v0.1.31 implementation (now) |
  |---|---|---|
  | perps_manager | `…5562ab69bbbbb160e9cabb983d4ec381717f5c44` | `…e24d8970a1f9a440d8a9a651edfa66d10d6dcb59` |
  | orders_manager | `…0c041ffb0731b192738d3af43fc69439e1c2bb09` | `…838f2e944e0274ef98b05ac3adfc206e6895ff22` |
  | oracle | `…ee0f869403f59a4177b2c1357d70d31cd53ffac2` | `…299f9eaf750cffeac8b19b177fd68b4c90398d1e` |
  | funding | `…35d57191142f09125bd8bdf99b583111b33ed8ca` | `…d272ec309a34b0ab30587ed6c6773685badd4fcd` |
  | fee_manager | `…379a6321f5e3659930c5096d209a6bce0f8acfbd` | `…121078359b804a0e579b0bfcab28f1e3826dce1d` |
  | collateral_manager | `…13143dd166341fed9fc3b6e87f28d8a36f55f5b0` | `…2314e7363883323ce3f81ea220c85ad064e7a50b` |
  | authorization | `…cccb0483342d77abc4337f3e12514ec8e78b3e28` | `…93942b94868f451e40f52b8e4e6a7494f8ea9585` |
  | account_registry | `…531a0c7687cbaf02383b21443619487eb18b91e5` | `…7cfe6f2843428d085ea4f30770521f6c8b1ea2d5` |
  | router | `…ce1be14b2558ea6a473d7ad4e269c1f8b9dffff9` | `…dadcbbaefb3ed83d6d4b2e68648b3d0f6d715f1f` |

  These are the full 20-byte addresses, shown as `…` plus 40 hex digits. The v0.1.31 column matches `script/data/mainnet/v0.1.31.json` at the tag.

- **Delist on mainnet:**
  - Market 21 was delisted at block 27,529,181, tx `0x58a8507c…e1c0`. The transaction emitted `PerpsImpactPricesUpdated(21, P_s, P_s)` at log 454, then `SetMarketLock(21, false)` at log 455.
  - Its positions were settled at block 27,529,353: 35 `DelistedPositionSettled` logs and 3 `CancelOrder` logs.
  - There has been no relist through block 27,914,995.
  - `P_s = 744326747909999000000`. Today `getPerpsMarkPrice(21)` returns `P_s`, `getDelistSettlementStarted(21)` is true, and `ensureMarketUnlocked(21)` reverts `UnsupportedMarket(21)`.
- **New events in v0.1.31:**
  - `DelistedPositionSettled(uint16 indexed marketId, uint32 indexed userId, int256 size, int256 realizedPnl)` from perps_manager (`PerpsRiskManagement.sol:139`).
  - `VenueTransferred` from a new, untracked VenueTransfer proxy. It is redundant for perps: the perps legs also emit `WithdrawnCollateral` and `DepositedCollateral` from collateral_manager, which the reducer already reduces. **Out of scope.**
- **Changed meanings:**
  - `SetMarketLock(m, false)` now delists, freezing the oracle; `SetMarketLock(m, true)` relists.
  - `UpdateMarketConfig` can no longer flip `unlocked`.
  - `PerpsImpactPricesUpdated` gains an emitter: the delist writes `(P_s, P_s)`, where `P_s` is the live index price.
- **Delisted oracle:**
  - `getPerpsPrices`, `fetchPerpsPrices` and `getPerpsMarkPrice` return index = mark = bid = ask = the stored `impactBidPrice` (`OraclePerps.sol:75/90/101`, `_frozenPrices` near `:230`, `_settlementPrice` near `:258`). No feed is read.
  - Book impact pushes return silently. EMA samples return early, so no `PerpsPremiumEmaUpdated` arrives while delisted.
  - `OracleData(m, P_s, P_s)` keeps arriving.
  - The flag is the member `delisted` of the oracle's per-market `price` struct (`OraclePerps.sol:188/197`).
- **Relist:**
  - The order is `SetMarketLock(m, true)`, then `setPerpsDelisted(false)` (no event), then `syncImpactPriceCache`, which emits `PerpsImpactPricesUpdated` with live values and possibly `PerpsPremiumEmaUpdated`, then `restartFunding` (`FundingRateV2.sol:84`).
  - `restartFunding` emits **no event**. It sets `lastUpdatedAt = lastSnapshotAt = block.timestamp`, zeroes `activeWeightedPremiumSum` and keeps `accumulated`.
  - A relist reverts once any non-zero settlement has happened.
- **`settleDelisted(m, userIds)`** (`PerpsRiskManagement.sol:109`), per user:
  - drains pending fills, through existing events;
  - cancels all orders (`CancelOrder`);
  - calls `applyFill` with fee 0, funding = the market's `accumulated`, size `|size|` and the closing side. The quote is `mulWad(|size|, P_s)` for a long (closing side Sell) and `mulWadUp(|size|, P_s)` for a short (closing side Buy).
  - The realized PnL goes to the user's **cross** collateral in the quote token through `updateTokenBalanceByUserId`, which emits nothing. `DelistedPositionSettled` (only when `size != 0`) is the only signal.
- **Unchanged for the reducer:**
  - ADL zero-price rounding moved into `takeoverCloseContext`, but the rounded price travels in `MatchOtcOrder.price`, so `reduce.rs`'s `MatchOtcOrder` arm stands.
  - Takeover, force-cancel and user cancel now act on locked markets, through the existing events.
  - Perps market IDs never set bit 15.
  - Every `@sol`-referenced function body is identical except `OraclePerps.getPerpsPrices`/`fetchPerpsPrices` (the delisted return), `LibMarkPrice.syncPremiumEMA` (the delisted return), `LibPerpsOtc.adlCloseContext` (rounding, which the reducer does not port) and `LibStorkFeed._offPrimary` (inlined, same logic). Many `@sol` line numbers moved; the subagent's list is in the ledger of Task 1.
- **What the indexer does today:**
  - `Upgraded`, `DelistedPositionSettled` and the meaning of `SetMarketLock` are not reduced. `SetMarketLock` is listed as "not yet reduced" at `reduce.rs:584`.
  - A log of a tracked contract that does not decode is a sealed-side cause (`bin/risex-indexer/src/sealed/causes.rs`), so a live run already stops at an `Upgraded` or `DelistedPositionSettled` log.
  - The importer (`crates/risex-import/src/import.rs:439` `import_oracle`) does not read `price.delisted`. An import taken after 27,529,181 therefore seeds market 21 as live, and the first `OracleData` stops the run with `MarkCheckpoint`. This is the stop that parks every `serve` start (plan 38).

## Global Constraints

- **Speed:** must not regress. Nothing new on the shred/pending path: the upgrade check lives on the sealed side, and the new reducer arms run only on their own events. `alloc-count` must equal `origin/main` within the gate's slack.
- **Commits:** unsigned (`git commit --no-gpg-sign`), Conventional Commits, first line ≤100 characters (`scripts/check-commits.sh`). No AI or Claude attribution anywhere. Never `git add -A` or `git commit -a`. Never commit `.serena/`.
- **No destructive git operations and no pushing:** stop after committing on the branch.
- **Data:** never write `data/mainnet`; work on copies. `/Users/tudo/repo/rise/risex-contracts` is read-only.
- **Chain data:** subgraph first, then the archive RPC `https://archive.rpc.risechain.com` for `--block` reads. Never scan logs in chunks over the public RPC. For past events, read the local event log copy of `data/mainnet/log` with the repo's own readers.
- **Proofs:**
  - No test weakened. Behaviour-preserving parts prove identity: `risex-audit shadow` over `fixtures/replay` gives 0 errors and 0 different fields.
  - Source lines are ratcheted (`scripts/check-loc.sh`, with a `Lines-Added: <n> <reason>` trailer).
  - Files stay ≤800 lines (`scripts/check-file-length.sh`). Metrics named in `deploy/` exist (`scripts/check-metrics.sh`).
- **Not available locally:** `typos` (no invented plurals), `cargo machete` and `cargo deny`; CI runs them.
- **Install nothing and no sudo.** No new crates.
- **Usage:** stop and wait at ≥90 % of the 5-hour or the weekly window; never use extra usage.

## Review Focus

1. **A delisted market whose feeds are halted or stale.** The contract still serves `P_s`, so the mirror must too: `prices` must not require a feed price or Stork seeding for a delisted market. Test: `delisted_prices_ignore_halted_feeds` (Task 3).
2. **An import taken after a delist.** The imported state must already be delisted, or the first `OracleData` stops the run. Test: `import_reads_the_delisted_flag` (Task 3), plus the live proof in Task 6.
3. **A short settled at `P_s`.** The quote rounds **up** (`mulWadUp`) for a short and down for a long. Getting it backwards is off by one wei and shows only as a balance difference. Test: `settled_short_rounds_the_quote_up` (Task 4), with the 35 mainnet settlements as the proof (Task 6).
4. **A relist.** No event carries the funding restart. A mirror that skips it keeps a stale `lastUpdatedAt`, and the next `SettleFundingRate` is then computed from the wrong time. Test: `relist_restarts_funding_at_block_time` (Task 3).
5. **An `Upgraded` to an implementation the versions file does not list,** including on `stork` and `fallback_oracle`. It must stop with a cause that names the proxy, the implementation and the block. It must not be ignored, and it must not be reported as "did not decode". Test: `unknown_implementation_is_a_cause` (Task 5).

---

### Task 0: Baseline and the facts the plan rests on

**Files:**
- Create: `docs/audit/2026-11-release-v0.1.31.md`, the write-up. This task fills its section 1.

- [ ] **Step 1: Record the baseline on `origin/main`.**
  Record fmt, clippy (`-D warnings`), `cargo nextest run --workspace -j 4`, the doc build with `-D warnings`, `scripts/check-loc.sh origin/main`, `check-file-length.sh` and `check-metrics.sh`. Run `alloc-count` per `scripts/check-gate.sh` and keep its JSON.

- [ ] **Step 2: Find each proxy's upgrade block.**
  Binary-search each of the eleven tracked proxies' EIP-1967 slot (`0x360894a1…2bbc`) on the archive RPC between 26,616,862 and the current block. Record each proxy's implementations and the blocks where they changed.
  Expected: the nine listed proxies change once, at 27,364,401, and `stork`/`fallback_oracle` never change.
  Ruling if not: the version boundary is the earliest of the nine blocks, and each later upgrade is listed in Task 1's `implementations`.

- [ ] **Step 3: Prove no market was locked under v0.1.30 rules.**
  Over a copy of `data/mainnet/log`, count `SetMarketLock` logs from perps_manager in blocks 26,616,862 to 27,364,400 with the repo's `risex-log` reader (`Reader::open`, then decode each log). Do not use the RPC.
  Expected: 0. If it is not 0, **stop and report**: the plan then needs a per-block rule switch, which it does not have.

- [ ] **Step 4: Commit the audit doc section** (`docs(audit): …`).

### Task 1: Versions, labels and the v0.1.31 sources

**Files:**
- Modify:
  - `config/versions.toml`: a `[[version]]` with `from = 27364401`, `contracts = "v0.1.31"` and `reducer = true`, and on every entry an `implementations` table of proxy name to implementation addresses.
  - `crates/risex-config/src/versions.rs`: parse `implementations: BTreeMap<String, Vec<Address>>`, default empty, so the `pre-v0.1.30` entry needs none.
  - `crates/risex-store/src/lib.rs`: `CONTRACTS_TAG = "v0.1.31"`; add `pub const REDUCED_TAGS: [&str; 2] = ["v0.1.30", "v0.1.31"];`.
  - `crates/risex-history/src/engine.rs:115–151`: a label in `REDUCED_TAGS` has state; any other is refused, as today.
  - `audit/layout/`, `audit/roots.toml`, `audit/mirror.lock`, `audit/layout/SOURCE`: regenerated at `v0.1.31` (`2b7ec7d84`) by the scripts that made them (`scripts/sync-roots.sh`, and the layout and mirror scripts named in those files' headers).
  - Every `@sol` reference whose line moved: run `risex-audit mirror` at `v0.1.31` and fix each reported line until it is clean. Bodies are identical except the four functions named under Facts.
  - The `//! … as contracts v0.1.30 …` crate docs (`crates/risex-state/src/lib.rs:1`, `book.rs:1`, `crates/risex-layout/src/decode.rs:1`) now say v0.1.30 and v0.1.31.
- Test:
  - `crates/risex-config/tests/versions.rs`
  - `crates/risex-history/tests/labels.rs`
  - the live writer's segment test in `bin/risex-indexer/tests/`

**Interfaces:**
- Produces:
  - `risex_store::REDUCED_TAGS: [&str; 2]`
  - `Version::implementations: BTreeMap<String, Vec<Address>>`
  - `Versions::known_implementation(&self, block: u64, proxy: &str, implementation: Address) -> bool`: true when the entry holding `block`, or the entry before it, lists `implementation` for `proxy`. The entry before counts because an `Upgraded` log at a boundary block belongs to the new entry, yet the old implementation runs until that log.

- [ ] **Step 1: Write the failing tests.**
  - `versions.rs::v0_1_31_starts_at_27364401`: `at(27_364_400).contracts == "v0.1.30"` and `at(27_364_401).contracts == "v0.1.31"`.
  - `versions.rs::implementations_are_parsed`: `known_implementation(27_364_401, "oracle", 0x299f…8d1e)` is true, and the same call with any other address is false.
  - `labels.rs::both_reduced_tags_have_state`: logs labelled `v0.1.30` and `v0.1.31` both serve state; a third label is refused.
  - A live-writer test, `segment_is_cut_at_a_version_boundary`: blocks spanning a boundary land in two segments, each with its own label.
  If the writer already does this, the test passes at once; ledger that as existing behaviour, not as a red step.

- [ ] **Step 2: Run them and see the first three fail** (`cargo nextest run -p risex-config -p risex-history`).

- [ ] **Step 3: Implement.**
  Fill `implementations` from the Facts table and Task 0 Step 2. Fill `stork` and `fallback_oracle` from their slots.
  The reducer version string becomes `…+contracts-v0.1.31+state-4`. Existing snapshots are then refused as another reducer's, and `serve` re-imports or parks, as plan 38 decides.

- [ ] **Step 4: Regenerate the `audit/` sources at v0.1.31 and make `risex-audit mirror` clean.**

- [ ] **Step 5: Run the workspace tests.**
  Every test with a `contracts: "v0.1.30".into()` fixture still passes: that label is still reduced, so fixtures keep it.

- [ ] **Step 6: Commit.**
  Two commits: the versions and labels change (`feat(config): …`), then the source sync (`chore(audit): sources at contracts v0.1.31`). The sync carries `Move: yes` if `check-move.sh` classifies it as such; otherwise it is plain line edits.

### Task 2: The new events decode

**Files:**
- Modify: `crates/risex-abi/abi/risex_events.json`. Add `DelistedPositionSettled(uint16 indexed marketId, uint32 indexed userId, int256 size, int256 realizedPnl)` and `Upgraded(address indexed implementation)`, the ERC-1967 event, which every tracked proxy can emit.
- Test: `crates/risex-abi/tests/decode.rs`.

**Interfaces:**
- Produces: `Event::DelistedPositionSettled(e)` with `e.marketId: u16`, `e.userId: u32`, `e.size: I256` and `e.realizedPnl: I256`, and `Event::Upgraded(e)` with `e.implementation: Address`.

- [ ] **Step 1: Write the failing tests.** Decode both logs from mainnet bytes:
  - `decodes_delisted_position_settled`: one of the 35 logs at block 27,529,353, read from the archive RPC with `cast receipt`.
  - `decodes_upgraded`: the oracle's `Upgraded` at 27,364,401.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Add both events to the JSON.**
- [ ] **Step 4: Run them and see them pass.** `Upgraded` reaches the reducer's `_ => Ok(Applied::Ignored)` arm.
- [ ] **Step 5: Commit** (`feat(abi): …`).

### Task 3: A delisted market's oracle

**Files:**
- Modify:
  - `crates/risex-state/src/oracle.rs`
    - `MarketOracle`: add `pub delisted: bool`.
    - `Oracle::prices`: when `delisted`, return `Prices { index: impact_bid, mark: impact_bid, bid: impact_bid, ask: impact_bid }` with no feed read. `@sol` references: `OraclePerps.sol:75/90` and `_frozenPrices`.
    - `Oracle::is_seeded`: a seeded, delisted market is seeded without its feeds.
  - `crates/risex-state/src/reduce.rs`
    - `Ev::SetMarketLock(e) if *emitter == c.perps_manager`: `unlocked == false` sets `delisted`. `unlocked == true` clears it and runs the `restartFunding` port.
    - Remove `SetMarketLock` from the "not yet reduced" comment.
  - The funding state in `crates/risex-state` (the struct `SettleFundingRate` updates at `reduce.rs:475`): `fn restart(&mut self, now: u64)`, which sets `last_updated_at` and `last_snapshot_at` (whatever the mirror names them) to `now`, zeroes the active weighted premium sum and keeps `accumulated`. `@sol FundingRateV2.sol:84 restartFunding`.
  - `crates/risex-state/src/lib.rs`: `STATE_REVISION = 5`. The snapshot encodes `delisted`.
  - `crates/risex-import/src/import.rs` `import_oracle`: read `("price", "delisted")` per market into `MarketOracle::delisted`.
- Test:
  - `crates/risex-state/tests/oracle.rs`, or the file where `prices` is tested today
  - `crates/risex-state/tests/reduce_*`
  - `crates/risex-import/tests/`

**Interfaces:**
- Consumes: Task 1's sources at v0.1.31 (the layout has `price.delisted`).
- Produces: `MarketOracle::delisted: bool`, and the funding restart function named above.

- [ ] **Step 1: Write the failing tests.**
  - `delisted_prices_are_the_settlement_price`: after `PerpsImpactPricesUpdated(m, P_s, P_s)` and then `SetMarketLock(m, false)`, `prices(m, now)` is `P_s` four times, with `P_s = 744326747909999000000`.
  - `delisted_prices_ignore_halted_feeds`: the same, with the index feed halted and the mark feed stale. The result is still `Some(P_s ×4)`.
  - `oracle_data_of_a_delisted_market_passes`: `OracleData(m, P_s, P_s)` after the delist returns `Applied::Ignored`, not `MarkCheckpoint`.
  - `relist_uses_live_prices_again`: `SetMarketLock(m, true)` then a live `PerpsImpactPricesUpdated`, and `prices` is the median formula again.
  - `relist_restarts_funding_at_block_time`: after the relist at block time `t`, the funding state's last-updated and last-snapshot times are `t`, the active sum is 0 and `accumulated` is unchanged.
  - `delisted_round_trips_in_a_snapshot`: encode, then decode, and `delisted` survives.
  - `import_reads_the_delisted_flag`: `import_oracle` over a storage fake (`impl Storage`, as the existing import tests do) whose market 21 word has `delisted` set gives `delisted == true`.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement** as listed under Files.
  "Seeded" for a delisted market means `seeded_markets.contains(m)`. A relist needs the feeds again. The relist's own `PerpsImpactPricesUpdated` arrives after `SetMarketLock(m, true)`, which matches the event order under Facts.
- [ ] **Step 4: Run the crate tests and the workspace tests**, then `risex-audit shadow` over `fixtures/replay`. Expected: 0 errors and 0 different fields.
- [ ] **Step 5: Commit** (`feat(state): …`), with a `Lines-Added` trailer.

### Task 4: Settling a delisted position

**Files:**
- Modify: `crates/risex-state/src/reduce.rs`.
  - Add the arm `Ev::DelistedPositionSettled(e) if *emitter == c.perps_manager`. It calls `self.fill(e.marketId, e.userId, accumulated, |size|, quote, I256::ZERO, closing)`:
    - `accumulated` is the market's accumulated funding as the mirror holds it;
    - `closing` is Sell for `size > 0` and Buy for `size < 0`;
    - `quote` is `mulWad(|size|, P_s)` for Sell and `mulWadUp(|size|, P_s)` for Buy;
    - `P_s` is the market's `impact_bid` while it is delisted.
  - Then compare the realized PnL that `fill` credits with `e.realizedPnl`. A difference is a new `ReduceError::DelistSettlement { market, user, mirrored, event }`.
  - A settlement on a market that is not delisted is the same error, with `mirrored: None`.
  - `fill` returns today's `()`. Make it return the realized PnL it credits, or read it back from the outcome. Choose whichever keeps the existing callers unchanged.
  - `@sol PerpsRiskManagement.sol:109 settleDelisted`, `LibPerpsOtc.sol:208 closeAtPrice`.
  - **Isolated positions:** before writing the arm, read in `settleDelisted` and `closeAtPrice` where an isolated position's margin and PnL go. The research covered only the cross credit. Mirror whatever the contract does, and ledger it.
  - Count how many of the 35 mainnet settlements were isolated. Task 6's comparison covers those that occurred.
- Test: `crates/risex-state/tests/` (the reducer's event tests).

**Interfaces:**
- Consumes: Task 2's `Event::DelistedPositionSettled` and Task 3's `MarketOracle::delisted`.
- Produces: `ReduceError::DelistSettlement { market: u16, user: u32, mirrored: Option<I256>, event: I256 }`.

- [ ] **Step 1: Write the failing tests.**
  - `settled_long_closes_at_the_settlement_price`: a long of `s` at entry `e` is settled at `P_s`. The position is zero, open interest drops by `s`, and the cross balance in the quote token rises by the event's `realizedPnl`, which the test derives by hand from `mulWad(s, P_s)`.
  - `settled_short_rounds_the_quote_up`: a short whose `s · P_s` is not a whole number of wei. The quote is `mulWadUp`, so the result differs from `mulWad` by exactly 1.
  - `settlement_pnl_mismatch_is_an_error`: an event `realizedPnl` that is one wei off gives `DelistSettlement`.
  - `settlement_on_a_live_market_is_an_error`.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the workspace tests and `risex-audit shadow` over `fixtures/replay`.** Expected: 0 errors and 0 different fields.
- [ ] **Step 5: Commit** (`feat(state): …`).

### Task 5: An unknown upgrade is a cause

**Files:**
- Modify: `bin/risex-indexer/src/sealed/causes.rs`.
  - An `Upgraded` log from a tracked proxy whose implementation `Versions::known_implementation(block, proxy_name, implementation)` does not list becomes the cause `UnknownImplementation { proxy: String, implementation: Address, block: u64 }`.
  - It stops the run like the existing causes. `serve` parks with its text: `"contracts upgraded at block {block}: {proxy} now runs {implementation}, which config/versions.toml does not list"`.
  - A known implementation is not a cause.
  - Proxy names come from `config/mainnet.toml` `[emitters]`.
- Modify: whatever constructs the sealed side's causes, so that it holds the loaded `Versions` (`run` already loads it for the log writer).
- Test: `bin/risex-indexer/tests/` (the causes tests).

**Interfaces:**
- Consumes: Task 1's `Versions::known_implementation` and Task 2's `Event::Upgraded`.
- Produces: the cause `UnknownImplementation`.

- [ ] **Step 1: Write the failing tests.**
  - `unknown_implementation_is_a_cause`: an `Upgraded` on the oracle to `0x…01` at block 30,000,000 stops the run with that cause and its text.
  - `known_upgrade_is_not_a_cause`: the oracle's real `Upgraded` at 27,364,401 to `0x299f…8d1e` passes.
  - `unknown_upgrade_of_stork_is_a_cause`.
- [ ] **Step 2: Run them and see them fail.**
- [ ] **Step 3: Implement** on the sealed side only. Nothing changes in `pending.rs`.
- [ ] **Step 4: Run the workspace tests, then `alloc-count`.** Expected: equal to the baseline within the gate's slack.
- [ ] **Step 5: Commit** (`feat(indexer): …`).

### Task 6: Proof against the chain

**Files:**
- Create:
  - `fixtures/delist/`: a log directory like `fixtures/replay`, holding an anchor imported at block 27,529,170 and the blocks 27,529,171–27,529,360 as one segment. That range covers the delist and the 35 settlements. Make it the way `fixtures/replay/README.md` says (record the blocks with the repo's recorder from the archive RPC, then `risex-audit log pack`, then `risex-audit history anchor`), and write the same kind of README.
    Ruling if it is over ~5 MB: keep it git-ignored under `recordings/` and commit only the test that reads it when present. Ledger that.
  - `crates/risex-history/tests/delist.rs`: replays `fixtures/delist` with no reducer error.
- Modify: `docs/audit/2026-11-release-v0.1.31.md`, sections 2–4.

- [ ] **Step 1: Replay the delist range.**
  Run `risex-audit shadow` from the 27,529,170 anchor through 27,529,360. Expected: 0 errors. Every `OracleData` for market 21 after 27,529,181 passes.

- [ ] **Step 2: Compare with the chain at blocks 27,529,181, 27,529,353 and 27,529,360.**
  Use the repo's `risex-audit verify` path, or a `cast call --block` per value on the archive RPC. Compare:
  - market 21's four prices (`getPerpsPrices`);
  - every one of the 35 settled users' market 21 position, which must be 0;
  - their cross balance in the quote token;
  - market 21's open interest.
  Expected: 0 differences. Record the counts.

- [ ] **Step 3: Replay across the upgrade on a copy of `data/mainnet/log`.**
  Replay from the last anchor before 27,364,401 through 27,364,500. Expected: no cause. The `Upgraded` logs are known.

- [ ] **Step 4: Live run.**
  Do a fresh import at the current block with `shred-indexer` `run`, or `serve` if PR #28 has merged. Then follow mainnet for 15 minutes.
  Expected: no stop, no `MarkCheckpoint` and no `DelistSettlement`. `/healthz` is ok if it is `serve`.
  Record the import block and the blocks followed.

- [ ] **Step 5: Run the speed gate and `alloc-count`.**
  - The `shred_to_applied` mean from a 30-second `run` is within the noise of the baseline. Plan 38 measured 84–110 µs on this machine.
  - `alloc-count` equals the baseline.

- [ ] **Step 6: Run the whole suite.**
  Run fmt, clippy, nextest, the doc build and the four gate scripts. Write the audit doc's "Not run" section, listing at least: `typos`, `machete` and `deny`; a relist, which has never happened on mainnet; a `VenueTransferred`, which has never been emitted.

- [ ] **Step 7: Commit** (`test(history): …` for the fixture and test, `docs(audit): …` for the write-up).

### Final

Do the whole-branch review with the most capable model, per superpowers:executing-plans. Report the rulings, the deferred minor findings, and usage. Do not push.
