# Exact from the shred's storage changes: proof and numbers

Date: 2026-11-17. Plan: `docs/superpowers/plans/2026-11-17-risex-indexer-27-exact-from-storage.md` at `81f3780c`.
Tool: `risex-audit shreds record` and `shreds check` (this branch).

## Task 1: are a shred's storage words complete and equal to the state?

The plan rests on one assumption: a shred's `state_changes` list every storage slot of a tracked contract
that the shred wrote, as post-shred values. This was checked on mainnet before anything depended on it.

### Method

1. `shreds record --ws wss://rpc.risechain.com/ws --seconds 600` wrote the text frames in arrival order:
   134,406 frames, 828 MB, blocks 27,317,395 (first shred 0 seen) to 27,317,994.
2. `risex-audit bootstrap --block 27317394` from the archive RPC: 25,267 users, 57 markets, 95,088
   positions, 13,976 balances, 57 books (none failed), 2,237 gap entries; 1,106 s.
3. `shreds check` applied the 134,338 recorded shreds to that snapshot with the reducer. After each shred,
   for the fields its events name (`Entities`, as `verify` seeds them) it compared the reducer's value with
   the word the shred lists, and, for a field the reducer changed whose slot the shred does not list,
   reported an `unlisted` row. A word is the value after the whole shred, so the comparison is once per
   shred. Machine load average 6 to 9 throughout (`uptime`, before and after).

### Result

| | |
|---|---|
| shreds applied, continuous, no gap | 134,338 |
| reducer errors | 0 |
| fields compared (slot listed by the shred) | 6,653 |
| of those, different | **0** |
| fields the reducer changed whose slot the shred does not list | **0** |
| members the layout could not place | 0 |
| inexact marks raised | 0 |

Compared, by storage member: `size` 1,105, `quoteAmount` 1,105, `lastFundingPayment` 151, `leverage` 151,
`marginMode` 151, `isolatedUsdcBalance` 151, `restingGaps.bid` 1,344, `restingGaps.ask` 1,344, `openInterest`
1,043, collateral `balance` 108.

Slots listed over the window, by contract: `orders_manager` 938,064, `perps_manager` 189,781,
`stork` 136,344, `authorization` 94,089, `oracle` 49,797, `funding` 13,580, `fee_manager` 1,178,
`collateral_manager` 117; the rest of the contracts a shred wrote list 0 to 791 each.

`slots_not_attributed` is 186,147: slots of the perps or collateral manager that none of the compared
fields reaches. They are not a finding: the compared fields are those the shred's events name, and the
perps manager's other slots (market prices, funding accumulators, order bookkeeping) are not fields of
this plan. The count says what was not looked at.

### Verdict: the gate passes

Every compared word equals the reducer's value and no changed field was missing from a shred. The
assumption holds on this window for positions, resting gaps, open interest and collateral balances.

What it does not show, stated so the next tasks do not lean on it: no inexact mark occurred in the window
(every book mirrored), so a marked field's words were not compared, only the unmarked fields the same
events name. The words of a marked field are tested in Task 5 against fixtures and in Task 7 with books
dropped on purpose.

### Rulings

- The command reads the recorded text frames itself with `tokio-tungstenite` (already in the lock file,
  through `risex-source`), because the stream client parses frames and keeps no text.
- Fields are found by the forward walk of the layout from the shred's events, not by naming a listed slot
  backwards: a slot hash cannot be unwound without the preimages the node does not send.

## Task 3: the stream keeps a shred's storage changes as raw text

`StreamConfig::state_changes` is `Skip`, `Raw` or `Parsed`; `Raw` delivers the shred without its changes and
the text of `stateChanges` beside it (`StreamItem::Shred::storage`, a `RawStorage` that decodes one
contract's words when asked). `cargo bench -p risex-source --bench shred_parse`, 200 mainnet frames per
iteration, load average 8.7 before and 6.5 after:

| mode | time for 200 frames | per frame |
|---|---|---|
| `Skip` (`one_pass_no_state`) | 676.3 µs | 3.4 µs |
| `Raw` (`one_pass_raw`) | 685.8 µs | 3.4 µs |
| `Parsed` (`one_pass`) | 1,479 µs | 7.4 µs |

`Raw` costs 1.4 % over `Skip` (target: within 5 %); `Parsed` costs 2.2 times `Skip`. The text is copied once
per shred into an `Arc<str>` (about 3 KB); that copy is in the figure.

## Task 4: the words travel with the shred's last transaction

`Orderer::on_shred(shred, storage, out)` keeps a shred's storage text beside the position of its last
transaction in the block's buffer, and `Ordered::Tx` carries it on that transaction (and nowhere else, never on
a transaction applied from receipts). Tests: `crates/risex-order/tests/storage.rs` (three-transaction shred, a
shred buffered behind an earlier block, the replay after a rollback, a block completed from receipts).

`cargo bench -p risex-order --bench orderer` (`shreds_then_seal`, no storage given, so this is the cost of the
empty map), `main` and the head interleaved, machine load average 16 to 49 (shared with other sessions):

| run | main | head |
|---|---|---|
| 1 | 3.059 ms | 3.084 ms |
| 2 | 2.923 ms | 2.984 ms |
| 3 | 2.900 ms | |

`main` against itself spreads 5 % (3.059 against 2.900); the head is 1 to 3 % above the run of `main` next to it,
inside that spread.

## Tasks 5 and 6: the marks are set from storage words

`risex-indexer run --layout <layout.json> --roots <roots.toml>` (both or neither) turns on `StateChanges::Raw`
and `bin/risex-indexer/src/exact.rs`. The pending side settles the marks a shred's transactions raised after
the shred's last transaction, from the words the shred lists; the sealed side reads, at the end of the sealed
block (by block hash, `eth_getStorageAt`), the slots the marks of that block need and settles them. Per kind:

- `RestingGap`: the account's gaps word. A missing word leaves the mark (the state's gaps are unknown).
- `IsolatedMakerCredit`: the position's words that are listed; an unlisted word keeps the state's value.
- `TakerFlip`: the position (its first word must be listed, else the mark stays), every token's balance of
  the user and the market's open interest, from the words listed.

Report fields: `exact_patched`, `exact_unpatched` (pending), `sealed_exact_patched`, `sealed_exact_unpatched`.
Tests: `bin/risex-indexer/src/exact.rs` (each kind, words present and missing), `bin/risex-indexer/tests/exact.rs`
(a run whose resting placement is marked: settled on both sides and `states_equal`; a node that cannot be read
leaves the sealed mark and does not stop the run; a block with no mark makes no read). Workspace: 960 tests pass.

### Rulings

- The reducer takes its marks after every transaction (to count them), so `state.inexact()` is empty by the end
  of a shred. `Reducer::open` keeps the marks until their shred or block is settled and is cleared when a block
  begins; `Exact::patch` works on that list, not on `state.inexact()`. No `clear_inexact` or open-interest setter
  was needed: `set_position` clears the mark, the market goes through `set_market`.
- `BookConfigs` gained `storage_word` (default: an error) instead of a second `StorageAt` trait, so `run`'s
  signature and the tests' implementors stay as they are. It reads by block hash, not number.
- A sealed read that fails after its retries leaves the marks, counts them in `sealed_exact_unpatched` and
  logs a warning; it is not a cause to stop, because an unsettled mark never was one.
- A marks list without storage (a transaction applied from receipts) is never settled by a later shred's words:
  the list is cleared when the block begins and the sealed side settles the block.
- `Exact` has no `tokens` field: every token a balance was written in (`State::balance_tokens`) is read.

## Task 7: proof on mainnet

Load averages are stated where a timing was taken; the machine is shared with a desktop session whose own
processes put the one-minute load at 3 to 13 at times.

### Step 1: marks made on purpose, and what settles them

Marks are made by dropping the order books of a snapshot (`risex-audit drop-books`, new). Three proofs, each
against a state that is exact by another route.

**A. The pending side, deterministically (`shreds check --patch`).** The recorded shreds are applied through
the indexer's own `Reducer` and `Exact`, from a snapshot with every book dropped, and the end state is compared
with the same shreds applied with the books mirrored (which Task 1 showed exact) and with a fresh import at the
end block (`diff-snapshots`, no exclusions).

| | recording 1 | recording 2 |
|---|---|---|
| shreds, blocks | 134,338, 27,317,395 to 27,317,994 | 60,481, 27,336,059 to 27,336,357 |
| start | snapshot 27,317,394 | snapshot 27,336,058 |
| marks raised, settled | `RestingGap` 46,989, `TakerFlip` 12 | `RestingGap` 21,096, `TakerFlip` 2 |
| settled / left | 47,001 / 0 | 21,098 / 0 |
| of the settled: gaps restored from what the state held (the shred lists no word) | 45,645 | 20,522 |
| end state against books mirrored | only the 57 books differ | only the 57 books differ |
| end state against a fresh import | not taken | only the 57 books differ |
| compared | 95,099 positions, 13,976 balances, 2,362 gaps, 57 markets | 95,289 positions, 13,983 balances, 2,339 gaps, 57 markets |
| the same without settling: marks | `IsolatedMakerCredit` 3, `RestingGap` 46,989, `TakerFlip` 82 | 1, 21,096, 9 |
| the same without settling: differences | 22 positions, 5 balances, 10 markets (open interest), 264 gaps unknown | 5 positions, 2 balances, 2 markets, 235 gaps unknown |

About 97 % of the marks were settled by the second route: a resting placement that leaves the gaps word as it was
writes no storage, so its slot is not listed, and the reducer, which forgot the gaps when it could not compute the
write, takes back what it held before (`State::forgotten`, `Exact::from_prior`). The rest, 1,356 and 576 marks (the
`TakerFlip` ones among them), were set from a word. The route rests on "not listed means not written", which Task 1
supports (no field the reducer changed was missing from a shred) and the end states confirm (equal to the
books-mirrored states and to a fresh import).

Recording 2 was taken for this proof (blocks as of 2026-11-18 02:00 +07), after an error in the first version of
the gaps fallback was found by recording 1: the checker reported 431 fields the shred did not list as changed,
all of them gaps restored from a stale entry of `Reducer::open_gaps`, which `Exact::patch` did not clear
(`a_settling_does_not_leave_its_old_gaps_for_the_next_mark`).

`IsolatedMakerCredit` was raised only without settling: once the gaps of an account are settled the reducer
computes the credit exactly and raises no mark. Its own patch path (`an_isolated_maker_credit_is_set_from_the_position_words`)
is tested on constructed words, not on mainnet.

**B. The sealed side, live (`risex-indexer run`, 1,200 s, 4,166 blocks from 27,330,418 to 27,334,583).** The
snapshot of block 27,330,417 with the books of markets 23, 54 and 40 (the largest by open interest) dropped,
two processes at once from it, `--on-error continue`: one with `--layout` and `--roots`, one without. Fresh
import (`risex-audit bootstrap`) at 27,334,583 against each end snapshot, no exclusions:

| | with the flags | without |
|---|---|---|
| marks raised | `RestingGap` 11,534, `TakerFlip` 1 | the same |
| sealed marks settled / left | 3,966 / 0 | not run |
| reducer errors, fetch errors, stop cause | 0, 0, none | 0, 0, none |
| differences against the fresh import | **only the 3 books** (95,275 positions, 13,981 balances, 2,558 gaps, 57 markets compared) | 1 balance, 1 market, 3 positions, and 8 gaps unknown, besides the 3 books |

The pending side of the same run attempted 2,970 marks with a shred's words and settled 1 (`exact_unpatched` counts
attempts with words only; marks raised in a block applied from receipts are cleared at the next block and
counted nowhere). 3,184 of the 4,166 blocks were applied from receipts while the run caught up from a snapshot
1,200 blocks old with every book dropped, so most accounts were already unknown in the pending state when the run
began following shreds: with no gaps held before the mark and no word listed, the mark stays. The cause is that
start, not a rollback (0 rollbacks in the run). Only the sealed side, which reads the node at every block,
settles such an account (`states_equal` is false in that run for that reason). This is the limit listed in
`bin/risex-indexer/DESIGN.md`. A shows the pending side from a start that follows shreds only.
Machine load 6.8 before the runs and 2.8 after; the fresh import took 293 s, the start snapshot 1,050 s.

**C. The settled gaps against the contract's own view.** For 20 accounts with resting placements in recording
2 (all of them marked, the books being dropped), the settled state's gaps equal `getRestingGaps(market,
account)` at block 27,336,357: 20 of 20 (5 non-zero, 15 zero).

### Step 2: the own-cancel case

The corner is common in the recordings and happened once on mainnet in a market with its book mirrored.

- **Recorded transactions.** An account that cancels a resting order and places a resting order in one
  market of one transaction (owners decoded as the reducer does: a cancelled id is a `WideOrderId` with its
  resting bit set, owner `id >> 2`): 1,051 of 134,405 transactions in recording 1 and 379 of 60,535 in recording
  2. With the books mirrored the reducer computed every one of them exactly (their gap words agree with the
  shreds' in Task 1). With the books dropped each is a `RestingGap` mark, settled in A of Step 1.
- **Against `getRestingGaps`.** The 379 transactions of recording 2 come from 8 accounts and markets; for each,
  the settled state's gaps equal `getRestingGaps(market, account)` at block 27,336,357: 8 of 8, five of them
  non-zero.
- **A mark on mainnet with every book mirrored.** All four processes of the archive round of Step 4 (base and
  head) raised one `RestingGap` mark at block 27,343,145, in market 3 for user 20164, transaction
  `0xcde53d47...a117`: a `CancelOrder` and a `PlaceOrder` of user 20164 (ids `0x400013b11`, `0x400013b13`) in one
  transaction, the contract's order of removal and staging being the one no log carries. Block 27,343,145 was
  applied from receipts (the run was catching up), so the pending side could not settle it and `main` and the
  head's pending state left it for the account's next gap write; the head's sealed side read the stored words at
  that block (`sealed_exact_patched` 1, none left) where `getRestingGaps` at that block says `[28996583704538423,
  46326865874630406]`. At the run's end block both end states hold `[0, 0]`, as the view does.

(An earlier version of this note said that no such transaction exists in the recordings; it decoded cancelled
ids with `id >> 1`, which is the owner of the inner `RestingOrderId` only after the id has been shifted once.)

### Step 3: the sliced liquidation

None found. With every book removed, the three windows of the event log (27,032,811 to 27,065,797) hold
1,606 `Liquidate` events (the subgraph's `indexedEvent`); none of their transactions raised a `TakerFlip`
mark, so none closed a short exactly to zero in slices. The `Ev::Liquidate` arm of the reducer is left as it
is, with its test.

### Step 4: no cost without a mark

**Replays, offline (`risex-audit shadow`, 20,000 blocks of the event log from anchor 27,032,810, books
mirrored, 2,006,734 transactions, 0 marks in every run).** 15 pairs, `main`'s audit binary and the head's,
alternating which goes first; the replay does not go through the indexer's `Reducer`, so this shows the state
and the reducer untouched by the change. Load 3.1 before the runs; it rose to 13.6 at the end (desktop
processes), which is the `main` run of 2.65 s.

| | `main` | head |
|---|---|---|
| reducer time in the replay, median (min to max) | 1,191,987 µs (1,105,326 to 2,647,138) | 1,208,263 µs (1,089,727 to 1,321,778) |
| wall time, median (min to max) | 2.817 s (2.579 to 5.801) | 2.775 s (2.526 to 3.048) |

**Allocations of the gate's ten cases (`scripts/gate-run.sh`, macOS: the instruction counts need Linux and are
null here).** `scripts/check-gate.sh` finds every case `ok`: allocations equal in eight cases, `sweep` +105
(+0.95 %, the case whose count moves from run to run by about 20), bytes +0.98 % in `orderer` (the empty
map of each block buffer) and +0.36 % in `sweep`. The instruction counts are the part of the gate this machine
cannot show: CI will, and a rise there would need a `Perf-Accepted` trailer.

**Live (`scripts/live-compare.sh`, `main` against the head with `--layout` and `--roots`, `--monitor --shards
2`, 1,200 s a round, `--force` because the link never met the script's 0.3 s limit: 0.45 to 0.84 s for one
`eth_blockNumber`, load 2.2 to 5.3).**

- *Public endpoint, three rounds.* All three rounds are invalid by the protocol: every process exited 0 with
  `states_equal` true, but `fetch_errors` above 0 (1 to 6, in `main`'s runs too: HTTP 503 from the public node) and
  stream gaps in several, and in rounds 1 and 2 the sample counts differ by more than 5 %. No verdict. The
  figures still show no difference larger than one histogram bucket in any of them.
- *Archive endpoint, one round (a second was not run).* The archive node had answered 503 for hours and was back.
  Valid: no errors, equal states, sample counts within 0.2 %. Launch order base1 base2 head1 head2. The four
  processes' figures (microseconds, p50 / p90 / p99):

| | base1 | base2 | head1 | head2 |
|---|---|---|---|---|
| `shred_to_applied` | 71 / 159 / 351 | 71 / 159 / 351 | 71 / 159 / 383 | 71 / 159 / 351 |
| `shred_to_verdict` | 143 / 287 / 575 | 143 / 287 / 575 | 143 / 287 / 575 | 143 / 287 / 575 |
| `shred_queue` (`publish`) | 19 / 63 / 127 | 19 / 63 / 127 | 19 / 59 / 127 | 19 / 59 / 127 |

  Samples: `shred_to_applied` 454,367 / 454,416 / 453,601 / 455,016. Verdict: no difference shown at any
  percentile of `shred_to_applied`, `shred_to_detected` or `shred_to_verdict`; `publish` p90 is lower for the
  head (one bucket). Load 2.2 before, 3.7 after. One round is one sample of the hour: the protocol wants three
  for a verdict that holds, and this is a no-regression reading, not a proof.
- *Head without the flags against head with them* was not run as a pair of its own: `main` against the head with
  them is the stricter reading, since the head without the flags adds only an empty list per block.
- *The monitor's equality* (`bin/risex-indexer/tests/monitor_log.rs`, release, on a clone-on-write copy of
  `data/mainnet`): mainnet 27,052,810 to 27,065,178, 12,368 blocks, `RISEX_MONITOR_ROLLBACKS=50` (247
  rollbacks), batch 32: 0 differences at 1 shard (82 s) and at 2 shards (79 s). Load 9.7 before the first run and 2.7
  after the second.

### Step 5: verdict per kind of mark

| Mark | Pending state | Sealed state | Evidence |
|---|---|---|---|
| `RestingGap` | exact when the shred is followed and the account's gaps were known before the mark (the word, or those gaps when the word is not listed: 97 % of A); left marked when they were unknown | exact | A: 47,001 and 21,098 settled, 0 left, end states equal to the books-mirrored states and a fresh import; B: 3,966 settled; C: 20 of 20 and 8 of 8 against `getRestingGaps`; the real corner of Step 2 |
| `TakerFlip` | exact when the shred lists the position | exact | A: 12 and 2 raised and settled; the one of B settled. The sliced liquidation (Step 3) was never met |
| `IsolatedMakerCredit` | exact (the credit is computed once the gaps are known); its own patch needs the position's second word and is tested on constructed words only | exact (same patch) | A: raised only without settling (3 and 1); never raised with settling. No mainnet case settled by its own patch |

Still marked or open:

- **A pending state that starts, or rolls back, into marks it cannot see.** A mark raised in a block applied from
  receipts is settled by the sealed side only; the pending state keeps the account unknown until its next
  settled placement (B: 2,969 left in a run that caught up 1,200 blocks with every book dropped). With books
  mirrored the real case was one mark in 2,246 blocks.
- **A lost book** (its queue, not its positions, balances and gaps), **history replays** (the log carries no
  words), **the oracle's price pinned per transaction**.
- **A sealed read that fails** leaves the marks, counted (`sealed_exact_unpatched`).
- **The sliced liquidation** stays marked: the arm and its test are as they were.

The event the contracts could emit to make the gap case exact at the source: one event after each write of
`restingGaps` (`LibPerpsOrders.sol:201` and `:115` at v0.1.30) carrying the account, the market and the two
words. With it the reducer would need neither the book nor storage for `RestingGap`; it would not cover the
flip.

### The whole-branch review

A fresh reviewer read the branch against `main` (no Critical finding, four Important) and the findings were
re-graded by what a user would get:

- **Fixed.** (1) A rollback replaced pending's state by a copy that had the gaps memory off: the first rollback
  switched the fallback off for the rest of the run (`copy_for_pending`, `the_copy_for_pending_keeps_the_pending_settings`).
  (2) An `IsolatedMakerCredit` with the position's second word not listed cleared the unknown flag on a balance
  that could already be stale; it now needs the word (`an_isolated_maker_credit_without_the_second_word_stays_marked`).
  (3) A node that fails held the sealed side for seconds at every marked block; after one failed read no read is
  made for 60 blocks and the marks are left and counted (`a_failing_node_is_not_asked_again_for_every_marked_block`).
  (4) This document attributed run B's pending figures to the catch-up without saying that the counters count
  attempts with words only, and did not say how much of A was the fallback; corrected above, with
  `exact_from_prior` to count it.
- **Deferred minors.** The prior is the value before the mark, not before the shred, so a shred that arrives
  without `stateChanges` left marks that the next shred with words settled with a stale prior (fixed: with `Raw`
  the stream gives such a frame the text `null`, and its marks are given up), and a leftover
  can cross a block through a transaction without logs; a node that lists net changes only could restore an
  intermediate value (Task 1 proves only that a changed field is listed); a sealed `TakerFlip` sets an explicit
  zero balance for every token the user never held, which makes `states_equal` false with two or more collateral
  tokens; the counters count a replayed shred twice and `patched` includes zero-field settles; the cost with the
  flags on and no mark is a copy of about 3 KB per shred, one map insert per shred and one lookup per emitted
  transaction (1.4 % of parse; the live round shows no difference); no run-level test has a rollback with the
  layout flags on, or two kinds of mark on one account in one shred; a shred with no storage followed by one with is now
  `bin/risex-indexer/tests/exact.rs::a_shred_without_state_changes_gives_up_its_marks_for_good`.

After the review, for the pull request's gates: `bin/risex-audit/src/shreds.rs` (883 lines, over the 800 limit)
was split into `shreds/mod.rs`, `recording.rs` and `checking.rs` as a pure move (`Move: yes`, `scripts/check-move.sh`
clean on that commit); and four things the change did not need were removed, each in a commit of its own with the
tests passing: the `Patched` list that `patch` returned and nobody read, the `Words` trait with one
implementation (now a map), `Exact::patch_shred` (one caller, folded into `at_shred_end`), and the audit checker's
own paths for a balance and an open interest (now `risex-layout`'s `Slots`). Left as they are: the helpers that
have one caller but name a step (`copy_for_pending`, `load_exact`, `read_words`), the report fields that carry the
evidence of this document (`exact_from_prior`, the sealed counters), and the audit's own member paths for a
position, which need the byte offset of each member where `Slots` gives only the two words.
