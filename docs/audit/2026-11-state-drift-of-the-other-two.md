# State drift of the other two programs: there is none, the differences were the benchmark harness's

The state-update benchmark (`2026-11-state-update-benchmark.md`, first version, commit `5af13ec`) reported that after the 100
recorded blocks the liquidator's and the Go service's state differed from this indexer's: 158 of 6,018 legs' order exposure, 29
positions and 3 collateral rows in the liquidator; 37 positions, 5 balances and 234 order keys in Go. This document is the
search for the cause, for the maintainers of those programs.

## 1. Answer

**The cause is this harness, not their code, and I found no defect in either program.** Five faults of the harness explain
every difference; with them fixed, the two programs hold exactly this indexer's values on every field compared, and this
indexer's state equals the chain (below). Nothing needs to be sent to their maintainers about state drift. The benchmark
document, the README and `docs/architecture.md` quoted the false differences and a false speed ranking (the liquidator
quickest); they are corrected.

## 2. Method

`detector-bench trace <fixture> <export> <go test binary> <user> <market>` (new, `benches/state-update/src/trace.rs`, since removed: see `c694077c`) replays the
100 blocks transaction by transaction in all three programs and prints, for one leg and its owner, the first transaction after
which each value differs from this indexer's: position size and quote, resting buy and sell size, collateral, margin mode and
isolated balance. For the liquidator a value it holds as stale (`None`) is skipped. The Go side is a `trace` command of the
state-update server. For each first divergence the transaction's logs are printed decoded.

## 3. The first divergences, before the fix

User 54 (`0x938a…cac`), market 1, which the first version of the document used as its example:

| Value | First differs after | What the transaction did |
|---|---|---|
| Resting buy (liquidator and Go) | block 26,946,857 tx 350 `0xd2b77b57025c623e7360e171b7902444316f7ec19702240b570c26085e464d54` | a `PlaceOrder` (order 240518168793, 726 steps buy at tick 688367, protocol = the perps manager) by user 54: this indexer rests +726 steps, the others add nothing |
| Resting sell | block 26,946,857 tx 195 `0x1eb6092cb02557fa7d82e562e756905d45b78b6a088dd7a178a7cbc80769f22b` | this indexer's sell exposure falls by 0.553; the others' does not |
| Position size and quote | block 26,946,877 tx 113 `0x69197c173a15704a63bc91010486cab6d5040d5fcbe130593115678d57a4e1bd` | a taker (order 74568) takes 0.000727 at tick 687897 and 0.01616 at tick 687972; user 54, a maker at the first level, is filled by this indexer and by neither other program |
| Collateral | block 26,946,920 tx 575 `0x0b83e10d5a9f90ad226b44aea0ab1b084b1694da905fb7c7e196decb5faef672` | this indexer's collateral moves by +1,393.3; the others' does not |

Every divergence was downstream of a resting order the other programs never learned of: a placement they did not rest, and so
no maker for the next take to fill, and so no position change, and no collateral. That pointed at the placement. Both programs
guard order events with the same test, and this harness had given them the wrong operand:

- liquidator, `src/state/account.rs:447` (`AccountEvent::PlaceOrder`), `:473` (`CancelOrder`), `:480` (`ReduceOnlyOrderAdjusted`):
  `if e.protocol == addresses.perps_manager`;
- Go, `shared/portfolio/manager.go` (`events.ForeignProtocol(evt.Message.Data, m.perpsManager)`) and the order manager and order
  book manager, with `PerpsManager` in their configs ("to reject other protocols' order events").

## 4. The five faults, and what each explained

| # | Fault of the harness | Where | Liquidator | Go |
|---|---|---|---|---|
| 1 | The perps-manager address was a dummy (`0x0` for the liquidator, `0x…01` for Go), so every `PlaceOrder`, `CancelOrder` and `ReduceOnlyOrderAdjusted` was dropped as foreign | `update.rs addresses()`, the Go servers' `perps` | all of: 158 legs, 29 positions, 3 collateral rows, 25 resting orders (4,320 against 4,345) | with #2: 37 → 10 positions, 5 → 2 balances, 234 → 2 order keys |
| 2 | The Go order book was seeded in wei; the manager keeps price and size as decimals scaled by 1e18 and panicked at the first placement (`INVARIANT VIOLATION: best bid >= best ask`) | `state_update_bench_test.go`, order book snapshot | | (needed to run Go at all after #1) |
| 3 | The Go start state gave every order that already rested a maker fee of 0; the chain, and this indexer, carry it | Go seed (`MakerFeeBps`) | | 10 → 2 positions, 2 → 0 balances |
| 4 | The order ids of each Go order book level were seeded in arbitrary order, not the queue's (`seq`), so a take filled a different maker | Go seed (`OrderIDs`) | | 2 → 1 positions, 2 → 0 order keys, 4,344 → 4,345 orders |
| 5 | The population left out a stored position with no size that carries an isolated margin mode or a leverage (84,357 stored positions with no size carry a margin mode or leverage); the next fill opened the position in cross mode in Go | `pop.rs`, new `empty_leg` record | | 1 → 0 positions |

The counts are from the reruns after each fix, in this order. The liquidator's figures needed only #1: after it, 0 of 6,018 legs,
0 of 5,995 held positions and 0 of 3,021 held collateral rows differ.

## 5. What was ruled out, and how

- **A dropped, reordered or wrongly mapped log.** After the fixes, `trace` finds no divergence in any of the 13,023 transactions for
  user 54 market 1, user 22,371 market 10, user 1,109 market 27 and user 127 market 1, in position, resting size, collateral,
  margin mode and isolated balance, in both programs. For user 6,636 market 2 it lists five rows from the first transaction on,
  which differ only in representation while the leg is inactive: this indexer lists no leg, Go lists the stored empty position
  (mode 1), the liquidator holds no collateral row for an account with no leg. The end values are equal (§4). A mapping fault
  would leave a divergence in the values.
- **The 1,534 logs (2.5 %) Go did not decode.** All are not in its topic map; none made `FormatEvent` fail. By event: SnapshotPremiumIndex
  752, SetPrice 438, CollectedFees 138, DeductedFees 79, SettlementProgressed 70, AllowanceConsumed 43, CollectedBuilderFees 14.
  None changes a position, a balance or an order, and no difference remains to attribute to them.
- **The partly seeded Go start state** (no oracle-mark replay, Stork prices, RLP loss manager). It had four faults of its own
  (#2 to #5), now fixed. What it still lacks is not exercised by the fields compared; resting gaps, fees and the settlement queue
  were not compared.
- **The start population.** User 54 equal in all three before the first divergence (the trace starts at the first transaction), and
  with the fixes the whole population ends equal.
- **The liquidator's stale legs and users.** 31 legs and 23 users are stale at the end (to be read from the chain, by design); a
  difference on one would not count. On the legs it believes current: 0 of 5,995 positions, 0 of 3,021 collateral rows, 0 of 6,018
  legs' order exposure differ. 8 legs only the liquidator lists, each activated by a placement (its comment: an order that filled
  outright still names the leg it opened); not checked one by one.
- **A rule of the contracts mishandled.** Tested and refuted: the liquidator's `taken` counter leaking into the next placement
  (`OrderBook::take` adds, `unfilled` empties it at the next `PlaceOrder`): simulated over all 13,023 transactions, it never
  carried a step past a placement (`trace::taken_sim`). Not reached because the cause was found first: a maker fill applied at
  take rather than at settlement, fills attributed within a level, reduce-only adjustments, partial fills, VWAP rounding, funding
  timing. After the fixes none of them produces a difference in these blocks.

## 6. Does it matter in production, and the fix for their maintainers

There is no wrong value in their code, so no missed or reverting liquidation follows from it, and no fix to suggest. One
observation that is not a defect: both programs drop an order event whose `protocol` is not the configured perps manager,
silently, and a misconfigured address yields exactly the symptom this harness produced (an order book that never grows, then
positions and collateral that stop following maker fills). A start-up check that the first `PlaceOrder` of the stream names the
configured address would turn that into an error. The Go order book manager's panic on a crossed book was what exposed fault #2
here; it protects against a wrong state, and costs a restart.

## 7. What was not verified

- Only 100 blocks (about 100 seconds, 90 % order placements and cancellations, 1 deposit or withdrawal, no market-configuration
  change, 178 transactions with fills); a period with liquidations or funding settlement could exercise code these did not.
- This indexer's state was checked against the chain by the session that asked for this (`risex-audit views` at block 26,946,952, 0
  different of 200,800 account numbers and 648 market numbers; `getPosition` of user 54 market 1 = -3.911617), not by me. I did
  not run `cast call` here. The two programs equal this indexer, so they equal the chain on the fields compared.
- Gaps, fees, the settlement queue and the funding accumulators of the liquidator were not compared.
- The Go start state is partly seeded, so what the production service's snapshot holds beyond this was not tested.
