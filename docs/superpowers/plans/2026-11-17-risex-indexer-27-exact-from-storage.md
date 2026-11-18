# Exact from the Shred's Storage Changes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make every case the reducer reports as not exact (`Inexact::TakerFlip`, `IsolatedMakerCredit`, `RestingGap`) exact again: the pending state from the storage words the shred itself carries, the sealed state from a storage read at the sealed block.

**Architecture:** A shred carries, beside its transactions, the post-shred storage words of each contract it wrote; the stream skips them today. They are kept as raw text and decoded only when a transaction of the shred left an inexact mark; the marked fields are then set from the words the contracts stored. The slot of a field is found by the forward walk of the storage layout that `risex-audit` already has, moved to a library crate. The sealed side, which sees receipts and no storage, reads the same slots from the node at the end of the sealed block, as it already reads a new market's grid.

**Tech Stack:** Rust 1.96; a new crate `crates/risex-layout` (code moved from `bin/risex-audit`), `risex-source`, `risex-order`, `risex-state`, `bin/risex-indexer`, `bin/risex-audit`; `serde_json` raw values; no new dependency.

**Spec:** the Design section below; `docs/research/2026-11-settled-state-transitions.md` §5 (what events do not determine) and `docs/research/2026-11-mark-price-margin.md` §4 (resting gaps).

## Design

### Why

The reducer rebuilds state from events and marks, never guesses, what events do not determine:

| Mark | What is stale | Cause |
|---|---|---|
| `TakerFlip` | the position, its owner's collateral, the market's open interest | a taker placement through zero in a market without a book mirror (the slice split is order-book queue state) |
| `TakerFlip` (liquidation) | the fee totals are derived, not confirmed | a liquidation that bought a short exactly to zero in slices |
| `IsolatedMakerCredit` | an Isolated maker's margin balance | the account's gaps were unknown |
| `RestingGap` | the account's gaps in the market | no mark, unknown stored gaps, no book, or an own cancel earlier in the transaction |

For the own-cancel case the contract's order is fixed by the code and not by the logs (read at `v0.1.30`): a cancel made by an earlier call is removed before the new order's gap is staged (`LibPerpsOrders.sol:57-61`: `admit` before `submit`, the store after), a cancel made inside the placement's own book call (expiry cleanup `OrdersManager.sol:98`, self-trade prevention `LibMatchingEngine.sol:189-193`) is removed after staging although its `CancelOrder` is logged before `PlaceOrder`, and the post-only batch (`LibPerpsOrders.sol:104-115`) stages once before the whole batch. The three corners where the logs are identical cannot be decided by an event-only reducer.

With every book mirrored the recorded mainnet windows show no mark at all (`docs/audit/2026-11-views-verification.md`, `2026-11-bootstrap-shadow.md`); without books a run produced 6,708. So this is for the rare case and for the state after a book was lost, and it must cost nothing when no mark occurs.

### What a shred carries

`crates/risex-source/src/shred/wire.rs`: `Shred::state_changes: BTreeMap<Address, AccountChange>` with `AccountChange::storage: HashMap<U256, U256>`, "post-shred storage words of one account". `run` sets `StreamConfig::skip_state_changes: true` and the stream deserializes a `ShredNoState`. That the words are complete (every slot of a tracked contract the shred wrote) is assumed here and proven in Task 1 before anything depends on it; if it is false the plan stops there and says so.

### The rule

- A word is the value **after the whole shred**, so a patch is applied after the shred's last transaction. Between the mark and the end of its shred the account stays marked. The monitor publishes at the end of a burst of shreds, so it sees the patched state (a batch of 32 can end inside a longer shred; the account is then published unknown and again, exact, at the end).
- **A slot the shred does not list was not written by it:** the state's value from before the shred stands.
- A patch **sets** state through the state's ordinary setters, so what was touched is reported and the monitor republishes the account.
- A mark that was patched is **cleared**; `take_inexact` still returns it once, with how it ended, so the run's report and the index count both.
- If the layout files are not given, or a slot cannot be located, or the words are not there, the mark stays as today. Nothing is guessed.

### Approaches considered

- *Classify the own cancel from the transaction's calldata* (`cancelAndPlaceBundle` lists its cancels): decides one mark of four, not for contract callers, and needs the contracts' call structure mirrored. Rejected.
- *Read the chain at the seal only*: simple, and it is what the sealed side does here; alone it leaves the pending state unknown until the block seals.
- *An event for each gap write* (after `LibPerpsOrders.sol:201` and `:115`): the clean fix, and worth proposing to the contracts' maintainers; it is not ours to make and does not cover the flip.
- *Parse every shred's storage changes*: pays on every shred for something used almost never. Rejected for raw capture and decoding on demand.

### Not in this plan

- **A lost book.** Storage words give positions and gaps, not the queue of a book. Re-importing a dropped book at a sealed block and resynchronising the pending state is the next plan; until then a market without a book has exact positions, balances and gaps after this plan, and unknown order exposure.
- **History replays.** `risex-history` replays the event log without storage, so a state range still ends at a mark. Logging the patch words beside the block is a follow-up.
- The oracle's price pinned per transaction (`Feed::price`, `Diverges:`), which no recorded transaction has triggered.

## Global Constraints

- Nothing is guessed: a field is set from a storage word or left marked. Every patch is tested against a value read from the chain.
- No cost without a mark: with `--layout` and `--roots` given and no mark, the 15 interleaved replays against `main` and live `shred_to_applied` must not move beyond the spread of two runs of one binary. The raw text is kept by reference to the frame's buffer where the stream allows, not copied per shred.
- `crates/risex-source/src/shred/wire.rs` and `stream.rs` are kept diffable against the risk bot's copy (`shred/mod.rs`): additions only, no restyling.
- `risex-order` stays pure (no I/O, no clock); `risex-state` stays without I/O.
- No snapshot change: `STATE_REVISION` and `SCHEMA_VERSION` stay. The cleared marks are not state.
- `data/mainnet` is never written. `/Users/tudo/repo/rise/risex-contracts`, `risex-liquidator`, `risex-app-backend` are read only. Chain reads: the archive RPC `https://archive.rpc.risechain.com` for a past block, never log scans over the public RPC.
- Serena for code, `rtk` for shell; `activate_project` with the worktree's path first.
- Commits: unsigned, Conventional Commits, first line at most 100 characters, no AI or Claude attribution; never `.serena/` files; no push, no merge, no destructive git.
- Files under 800 lines; `typos` runs in CI and not locally: no hyphenated coinages.
- Install nothing, no `sudo`. Usage: pause at 90 % of the 5-hour or the weekly window.

## Review Focus

1. A shred whose storage changes do not list a marked field's slot: the field keeps its value and the mark is cleared only if the rule "not listed means not written" applies to that field (a `TakerFlip` whose position slot is absent is a contradiction: keep the mark and count it).
2. Two transactions of one shred that both write the marked slot: the patch is the post-shred word, applied once, after the last transaction.
3. A rollback between the mark and the end of its shred, and a shred replayed after a rollback: no patch from a rejected shred survives, and the replayed shred patches again.
4. A block sealed from receipts while the node does not yet serve that block's storage (`eth_getStorageAt` fails or returns the previous block's value): the sealed side retries as the grid check does, then leaves the mark and reports it; it never patches from another block.
5. A user with several collateral tokens: every token's balance slot is read, not only the first.

---

### Task 1: Proof that the words are complete and equal the state

**Files:**
- Create: `bin/risex-audit/src/shreds.rs` (command `risex-audit shreds`), `docs/audit/2026-11-exact-from-storage.md`
- Modify: `bin/risex-audit/src/main.rs`

**Interfaces:**
- Produces: `risex-audit shreds record --ws <WS> --seconds <N> --out <DIR>` (raw frames, one per line, with their arrival order); `risex-audit shreds check --config <C> --roots <R> --layout <L> --snapshot <S> --frames <DIR> --out <DIR>`: applies the recorded shreds to the snapshot with the reducer and, after each shred, for every `(market, user)` a transaction of the shred touched, compares the position (both slots), the gaps word, each collateral balance and the market's open interest with the shred's words where the shred lists the slot; writes `report.json` (`shreds`, `fields_compared`, `fields_different`, `slots_listed`, `slots_not_attributed`, `marks`) and `diff.jsonl`.

- [ ] **Step 1:** Write `shreds check`'s test first, on three hand-made frames over a fixture state: one whose words equal the state (0 different), one with a wrong position word (1 different, named), one that lists a slot of a tracked contract that no field path reaches (counted in `slots_not_attributed`). Run: fails to compile.
- [ ] **Step 2:** Implement both commands. Slot paths as `import_gaps` builds them (`tradingAccountByMarketId`, market, user, `restingGaps`); decoders `decode::decode_position` and `decode::decode_gaps`.
- [ ] **Step 3:** Record 600 s of mainnet shreds from a fresh `risex-audit bootstrap`, run `check`. Record in the audit document: shreds, transactions, fields compared and different, slots listed per tracked contract, and what share of them `layout::name` attributes.
- [ ] **Step 4: Gate.** If a compared field differs, or a written slot the reducer changed is missing from a shred, stop: write what was found, with the frame, and do not start Task 2. If all agree, state it and continue.
- [ ] **Step 5:** Commit `feat(audit): record shreds and check their storage words against the reducer`.

### Task 2: The layout walk as a library

**Files:**
- Create: `crates/risex-layout/` (`Cargo.toml`, `src/lib.rs`, `src/layout.rs`, `src/locate.rs`, `src/roots.rs`, `src/decode.rs`, `src/fields.rs`, `DESIGN.md`)
- Modify: `bin/risex-audit` (uses the crate; its `layout.rs`, `locate.rs`, `resolve.rs` roots and `decode.rs` move), `Cargo.toml` of the workspace users

**Interfaces:**
- Moved unchanged: `Layout`, `Named`, `name`, `Step`, `Location`, `locate`, `extract`, `Roots`, `decode_position`, `decode_gaps`.
- Produces, in `fields.rs`:
  - `pub struct Slots<'a> { pub roots: &'a Roots, pub layout: &'a Layout, pub perps_manager: Address, pub collateral_manager: Address }`
  - `pub fn position(&self, market: u16, user: u32) -> Option<[U256; 2]>` (the two slots `decode_position` takes)
  - `pub fn gaps(&self, market: u16, user: u32) -> Option<U256>`
  - `pub fn balance(&self, token: Address, user: u32) -> Option<Location>`
  - `pub fn open_interest(&self, market: u16) -> Option<Location>`
  each `None` when the layout does not reach the field. The paths are the ones `bin/risex-audit/src/verify/seed.rs` and `import.rs` already use; cite the lines moved.

- [ ] **Step 1:** Tests in `crates/risex-layout/tests/fields.rs`, from `audit/layout/layout.json` and `audit/roots.toml`: each of the four slots for a known user and market equals the slot `risex-audit verify` reads today (take the expected values from an existing fixture under `fixtures/verify/`). Run: fails to compile.
- [ ] **Step 2:** Move the code, add `fields.rs`, keep `risex-audit` green: `cargo nextest run -p risex-audit -p risex-layout`.
- [ ] **Step 3:** Commit `refactor(layout): the storage layout walk in a crate of its own`.

### Task 3: The stream keeps a shred's storage changes as raw text

**Files:**
- Modify: `crates/risex-source/src/shred/stream.rs`, `crates/risex-source/src/shred/mod.rs`
- Test: `crates/risex-source/tests/shred_wire.rs`, `crates/risex-source/benches/shred_parse.rs`

**Interfaces:**
- Produces: `StreamConfig::state_changes: StateChanges` with `enum StateChanges { Skip, Raw, Parsed }` replacing `skip_state_changes` (`Skip` is today's `true`, `Parsed` today's `false`); `StreamItem::Shred { shred, recv, parsed, storage: Option<RawStorage> }`; `pub struct RawStorage(Arc<str>)` with `pub fn words(&self, contract: Address) -> Result<HashMap<U256, U256>, serde_json::Error>` (decodes that contract's map only).

- [ ] **Step 1:** Tests: a frame with two contracts' changes gives `storage` whose `words(a)` equals the parsed map of `a` and whose `words(c)` for an absent contract is empty; `Skip` gives `None`. Run: fails to compile.
- [ ] **Step 2:** Implement with a third lean shred type beside `ShredNoState` holding `state_changes: Option<&RawValue>` (additions only).
- [ ] **Step 3:** `cargo bench -p risex-source --bench shred_parse`: `Raw` against `Skip` and `Parsed`, in the audit document. Target: `Raw` within 5 % of `Skip`.
- [ ] **Step 4:** Commit `feat(source): a shred's storage changes kept as raw text`.

### Task 4: The words travel with the shred's last transaction

**Files:**
- Modify: `crates/risex-order/src/orderer.rs`, `bin/risex-indexer/src/drive.rs`
- Test: `crates/risex-order/tests/storage.rs` (new)

**Interfaces:**
- Produces: `Orderer::on_shred(&mut self, shred: Shred, storage: Option<Arc<str>>, out: &mut Vec<Ordered>)`; `Ordered::Tx { block, timestamp, tx, storage: Option<Arc<str>> }`, `Some` only on the last transaction of a shred that had storage. `risex-order` holds the text opaquely (it does not depend on `risex-source`'s `rpc` or on `risex-layout`).

- [ ] **Step 1:** Tests: a shred of three transactions emits `storage` on the third only; a shred buffered behind an earlier block emits it when drained; after a rollback the replayed block's shreds carry their storage again (Review Focus 3); a block completed from receipts emits none. Run: fails to compile.
- [ ] **Step 2:** Implement; every existing constructor of `Ordered::Tx` and caller of `on_shred` gets `None`.
- [ ] **Step 3:** `cargo nextest run -p risex-order -p risex-indexer` and `cargo bench -p risex-order --bench orderer` against `main` (no regression beyond the spread).
- [ ] **Step 4:** Commit `feat(order): a shred's storage words on its last transaction`.

### Task 5: The pending state is patched from the words

**Files:**
- Create: `bin/risex-indexer/src/exact.rs`
- Modify: `crates/risex-state/src/reduce.rs`, `crates/risex-state/src/state.rs`, `bin/risex-indexer/src/pending.rs`, `bin/risex-indexer/src/reducer.rs`, `bin/risex-indexer/src/main.rs`, `bin/risex-indexer/src/run.rs`
- Test: `crates/risex-state/tests/patch.rs` (new), `bin/risex-indexer/tests/exact.rs` (new)

**Interfaces:**
- `risex-state`: `pub fn inexact(&self) -> &[(u16, u32, Inexact)]` (what `take_inexact` would return, not taken); `pub fn clear_inexact(&mut self, market: u16, user: u32, why: Inexact)`; `pub fn set_open_interest(&mut self, market: u16, ..)` if no setter exists (name it after the field the reducer writes; every setter used by a patch touches the user or the market as its event path does).
- `exact.rs`: `pub struct Exact { slots: OwnedSlots, tokens: Vec<Address>, pub patched: u64, pub unpatched: u64 }`; `pub fn patch(&mut self, state: &mut State, words: &dyn Words) -> Vec<Patched>` where `trait Words { fn word(&self, contract: Address, slot: U256) -> Option<U256>; }` and `Patched { market, user, why, fields: u8 }`: for each mark in `state.inexact()` sets, from the words, by kind: `RestingGap` → `seed_gaps`; `IsolatedMakerCredit` → the position; `TakerFlip` → the position, every token balance of the user, the market's open interest; then clears the mark. By the rule of the Design section and Review Focus 1.
- `pending.rs`: after applying an `Ordered::Tx` with `storage`, if the state has marks, `exact.patch` with the shred's words, before `note_tx`'s flush decision.
- CLI: `run --layout <FILE> --roots <FILE>` (both or neither; neither: marks stay, one `info!` at start). Report: `exact_patched`, `exact_unpatched`.

- [ ] **Step 1:** Tests in `risex-state`: a state marked `RestingGap` by an own cancel and placement in one transaction (the fixture of `reduce`'s existing test), patched with a words map holding the gaps word, has `gaps() == Some(expected)` and no mark; with a words map that lacks the slot, keeps the mark. The same for `TakerFlip` without a book (position, balance, open interest) and `IsolatedMakerCredit`. In `bin/risex-indexer/tests/exact.rs`: a recorded transaction with a mark (take one from Task 1's recording if it has any; otherwise build the shred from a `fixtures/verify/` transaction and its post-state words, which that fixture holds) run through `PendingSide`: the pending state's fields equal the fixture's post-state and the monitor's consumer receives the account's record after the patch. Run: fail.
- [ ] **Step 2:** Implement.
- [ ] **Step 3:** `cargo nextest run --workspace`. Commit `feat(indexer): a marked field of the pending state is set from the shred's storage words`.

### Task 6: The sealed state is patched from the chain

**Files:**
- Modify: `bin/risex-indexer/src/sealed.rs`, `bin/risex-indexer/src/books.rs` (or a new `storage.rs` beside it), `bin/risex-indexer/src/exact.rs`
- Test: `bin/risex-indexer/tests/exact.rs`

**Interfaces:**
- `pub trait StorageAt { fn word(&self, contract: Address, slot: U256, block: u64) -> impl Future<Output = eyre::Result<U256>>; }`, implemented over `eth_getStorageAt` with the retry `books.rs` uses for the grid, and by a map in tests.
- `SealedSide`: after a block is applied and before `Progress::cleared` is stored, if the state has marks: read the marks' slots at that block (`Exact::slots_of(mark) -> Vec<(Address, U256)>`), patch, clear. A read that fails after its retries leaves the mark and adds it to the block's causes exactly as an unpatched mark is today.

- [ ] **Step 1:** Tests: a sealed block with a `RestingGap` mark and a `StorageAt` map holding the word ends with the gaps set and `exact_patched == 1`; a `StorageAt` that fails ends with the mark kept and the cause recorded (Review Focus 4); a sealed block with no mark makes no call (count the calls). Run: fail.
- [ ] **Step 2:** Implement.
- [ ] **Step 3:** `cargo nextest run --workspace`. Commit `feat(indexer): a marked field of the sealed state is read from the chain at its block`.

### Task 7: Proof on mainnet and the numbers

**Files:**
- Modify: `docs/audit/2026-11-exact-from-storage.md`, `docs/architecture.md` (§4 and the limits), `crates/risex-state/DESIGN.md` and `bin/risex-indexer/DESIGN.md` (known limits), `README.md` if it names the limit

- [ ] **Step 1: Marks made on purpose.** From a fresh bootstrap, drop the books of the three largest markets (the switch `2026-11-bootstrap-shadow.md` used for its 6,708 marks), run `risex-indexer run --layout .. --roots ..` for 1,200 s with and without the two flags. Report marks, `exact_patched`, `exact_unpatched` by kind. Then `risex-audit bootstrap` at the run's end block and `diff-snapshots` of the end snapshot against it: with the flags, 0 differing positions, balances, gaps and open interest for the patched accounts; without, the differences the marks explain.
- [ ] **Step 2: The own-cancel case.** Find mainnet transactions with an own cancel and a placement in one transaction that leave the mark (the subgraph first, `https://subgraph.risechain.com`; then the event log). For each, up to 20: the patched gaps equal `getRestingGaps(marketId, account)` at that block where it is the account's last gap write in the block. If none exists, say so and rest on Task 5's tests.
- [ ] **Step 3: The sliced liquidation.** Find a mainnet `Liquidate` that closed a short in slices and compare the reducer's fee totals with storage (`risex-audit verify` on that transaction). If they agree, remove the liquidation branch of the mark (`reduce.rs`, the `Ev::Liquidate` arm) with its test changed to expect exact; if none is found, leave it and say so.
- [ ] **Step 4: No cost.** With every book mirrored (no mark expected): 15 interleaved `risex-audit shadow` replays against `main`; live, `main`'s binary, the head without the flags and the head with them, at the same time for 1,200 s: `shred_to_applied`, `shred_queue`, `shred_to_verdict` p50 / p90 / p99, marks (expected 0), with two processes of one binary as the control. Equality of the monitor over mainnet 27,052,810 to 27,065,178 with 247 rollbacks at 1 and 2 shards: 0 differences.
- [ ] **Step 5: Verdict** per kind of mark: exact in the pending state, exact in the sealed state, or still marked, with the count and the reason. List what stays open (a lost book, history replays, the oracle pin) and the event the contracts could emit to make the gap case exact at the source.
- [ ] **Step 6: Checks.** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, `cargo test --workspace --doc`, `cargo bench --workspace --no-run`, `cargo check -p <each crate>`, `scripts/check-file-length.sh`, `scripts/check-commits.sh origin/main..HEAD`.
- [ ] **Step 7:** Commit `docs(audit): exact from the shred's storage words, proof and limits`. No push, no merge.
