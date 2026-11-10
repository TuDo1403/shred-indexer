# RISEx Indexer, Plan 2: Event-Completeness Audit

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** For every storage field the RISEx perps contracts write, establish whether an event carries it, whether
it can be recomputed from events, or whether it is a gap, and list what a state bootstrap must read.

**Architecture:** A new tool, `risex-audit`, replays nothing itself. For a sampled transaction it asks the archive
node for the storage diff and an opcode trace, rebuilds the hash preimages from the trace, walks each written slot
back to its ERC-7201 storage root, and names the field from forge's storage layout. The output is one row per
written slot, aggregated into a report that the written audit (Task 6) is argued from.

**Tech Stack:** Rust 2024 (workspace from plan 1), alloy 2, serde, forge and cast for layouts and roots.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (section 11). Input from plan 1:
`docs/audit/2026-11-plan1-tail.md`.

## What was verified before writing this plan

On mainnet tx `0x675357510d13e83dd318d99cb64f53e032abca33d1b993587b582b8ebd7c6540` (block 26,708,390, a
`PlaceOrder`):

- `debug_traceTransaction` with `prestateTracer` and `diffMode: true` works on the archive RPC and returns the
  per-contract storage diff. The spec listed trace availability as unchecked; it is available.
- The default opcode tracer works with memory disabled (97,469 steps). With memory enabled the node refuses the
  response ("Response is too big", 500 MB cap). The JS tracer is disabled.
- Preimages are recoverable without memory: every 32- or 64-byte `KECCAK256` input was written by `MSTORE` steps
  whose stack shows offset and value. 137 unique preimages were rebuilt and all 137 hash to the result the trace
  shows on the next step.
- All 14 written slots of the tracked contracts resolved to a root, for example
  `risex.storage.perps.market.TradingAccount+0[0x2][0x883]+2` (market 2, user 0x883) and
  `risex.storage.orderbook.MarketBook+0[0x53f1…d852][0x2]+2[0x32e6a]+1` (protocol, market, tick).

## Global Constraints

- `risex-audit` is verification tooling. It may call `debug_traceTransaction`, `eth_getBlockReceipts`, and the
  RISE subgraph. It must not be linked into `risex-indexer`.
- Nothing in `/Users/tudo/repo/rise/risex-contracts` is modified, including untracked files. Layout work happens in
  `audit/layout/` in this repository.
- Historical lookups go to the subgraph first (`https://subgraph.risechain.com/sql/db`), then the archive RPC
  (`https://archive.rpc.risechain.com`), never chunked `eth_getLogs` on the public RPC.
- Perps scope. Spot namespaces are named if they appear, not analysed.
- Workspace lints, toolchain and alloy version as in plan 1. Commits: Conventional Commits, unsigned
  (`git commit --no-gpg-sign`, the owner's instruction), no AI attribution.
- Branch `feat/event-audit`, created from `feat/ingest-decode`.

## Review Focus

1. A trace the node refuses as too large: the transaction's rows are still written, resolved from preimages
   learned on other transactions where possible, and the transaction is counted as `trace_too_big`. Test in Task 4.
2. A slot the transaction zeroed appears only in the diff's `pre` side: it still gets a row. Test in Task 4.
3. A rebuilt preimage that does not hash to the traced result (memory filled by a copy opcode, not `MSTORE`): it
   is discarded and counted, never used to resolve a slot. Test in Task 1.
4. A slot that is `root + offset` with no hashing: it resolves. Test in Task 2.
5. A packed slot in which one member changed: `changed` names that member only. Test in Task 3.

---

## File structure

```
bin/risex-audit/Cargo.toml
bin/risex-audit/src/lib.rs        module list
bin/risex-audit/src/main.rs       clap: collect, report
bin/risex-audit/src/trace.rs      Step, Preimage, Preimages
bin/risex-audit/src/resolve.rs    Roots, Path, Hop, resolve
bin/risex-audit/src/layout.rs     Layout, Named, name, changed_members
bin/risex-audit/src/collect.rs    PrestateDiff, SlotRow, attribute, class_of, sampling, RPC calls
bin/risex-audit/src/report.rs     Summary, summarise, markdown
audit/roots.toml                  namespace = "0x<root>", generated
audit/layout/                     standalone forge project: foundry.toml, src/Harness.sol, layout.json
scripts/sync-roots.sh             builds audit/roots.toml from the contracts source
fixtures/audit/place_order/       trace.steps.json, diff.json for the tx above
docs/audit/attribution.md         generated report (Task 5)
docs/audit/2026-11-event-completeness.md   the audit (Task 6)
docs/audit/bootstrap-fields.md             the bootstrap inventory (Task 6)
```

---

### Task 1: Preimages from an opcode trace

**Files:**
- Create: `bin/risex-audit/Cargo.toml`, `bin/risex-audit/src/{lib,main,trace}.rs`
- Create: `fixtures/audit/place_order/{trace.steps.json,diff.json}`
- Test: `bin/risex-audit/tests/trace.rs`

**Interfaces:**
- Produces:

```rust
/// One opcode step of a struct-log trace. Only these fields are read.
#[derive(Deserialize)]
pub struct Step { pub op: String, pub depth: u32, #[serde(default)] pub stack: Vec<U256> }

pub enum Preimage { Mapping { key: B256, base: U256 }, Array { base: U256 } }

#[derive(Default)]
pub struct Preimages { /* hash -> Preimage, ordered by hash */ }
impl Preimages {
    /// Rebuilds preimages from a trace. The second value counts candidates discarded because their bytes
    /// did not hash to the result the trace shows.
    pub fn from_steps(steps: &[Step]) -> (Self, u32);
    pub fn merge(&mut self, other: Self);
    pub fn len(&self) -> usize;
    /// The greatest known hash `h <= slot` with `slot - h < 2^32`, and its preimage.
    pub fn floor(&self, slot: U256) -> Option<(U256, &Preimage)>;
}
```

- [ ] **Step 1: Create the branch and record the fixtures**

```bash
git switch -c feat/event-audit
TX=0x675357510d13e83dd318d99cb64f53e032abca33d1b993587b582b8ebd7c6540; RPC=https://archive.rpc.risechain.com
mkdir -p fixtures/audit/place_order
curl -s --compressed -X POST $RPC -H 'content-type: application/json' -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"debug_traceTransaction\",\"params\":[\"$TX\",{\"enableMemory\":false,\"disableStorage\":true,\"enableReturnData\":false}]}" \
 | jq -c '.result.structLogs as $l | [range(0; $l|length) | select(($l[.].op | IN("MSTORE","KECCAK256","SHA3","SSTORE")) or (. > 0 and ($l[. - 1].op | IN("KECCAK256","SHA3")))) | $l[.] | {op, depth, stack}]' \
 > fixtures/audit/place_order/trace.steps.json
curl -s -X POST $RPC -H 'content-type: application/json' -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"debug_traceTransaction\",\"params\":[\"$TX\",{\"tracer\":\"prestateTracer\",\"tracerConfig\":{\"diffMode\":true}}]}" \
 | jq -c .result > fixtures/audit/place_order/diff.json
```

The fixture keeps only the steps the tool reads, plus the step after each hash (its stack top is the hash result).

- [ ] **Step 2: Write the failing tests** in `bin/risex-audit/tests/trace.rs`

```rust
fn fixture_steps() -> Vec<Step> { /* serde_json from fixtures/audit/place_order/trace.steps.json */ }

#[test]
fn rebuilds_and_verifies_every_fixture_preimage() {
    let (pre, discarded) = Preimages::from_steps(&fixture_steps());
    assert_eq!((pre.len(), discarded), (137, 0));
}

fn step(op: &str, depth: u32, stack: &[U256]) -> Step { /* stack given bottom first, as the trace prints it */ }

#[test]
fn mapping_preimage_from_two_mstores() {
    let (key, base) = (U256::from(0x883), U256::from(7));
    let hash = U256::from_be_bytes(keccak256([key.to_be_bytes::<32>(), base.to_be_bytes::<32>()].concat()).0);
    let steps = [
        step("MSTORE", 1, &[key, U256::ZERO]),              // value below offset: offset is the stack top
        step("MSTORE", 1, &[base, U256::from(32)]),
        step("KECCAK256", 1, &[U256::from(64), U256::ZERO]), // length below offset
        step("PUSH1", 1, &[hash]),
    ];
    let (pre, discarded) = Preimages::from_steps(&steps);
    assert_eq!(discarded, 0);
    assert!(matches!(pre.floor(hash + U256::from(2)), Some((h, Preimage::Mapping { base: b, .. })) if h == hash && *b == base));
}

#[test]
fn stale_memory_is_discarded_not_trusted() {
    // The hashed region was last written by MSTORE with other bytes, so the rebuilt bytes do not hash to the
    // result on the next step.
    let steps = [
        step("MSTORE", 1, &[U256::from(1), U256::ZERO]),
        step("KECCAK256", 1, &[U256::from(32), U256::ZERO]),
        step("PUSH1", 1, &[U256::from(0xdead)]),
    ];
    let (pre, discarded) = Preimages::from_steps(&steps);
    assert_eq!((pre.len(), discarded), (0, 1));
}

#[test]
fn memory_is_per_call_depth() { /* MSTORE at depth 2 must not feed a KECCAK256 at depth 1: 0 preimages */ }

#[test]
fn floor_ignores_hashes_too_far_below() { /* slot = hash + 2^32 => None */ }
```

- [ ] **Step 3: Run and see them fail.** Run: `cargo test -p risex-audit`. Expected: compile errors.

- [ ] **Step 4: Implement `trace.rs`.** Track memory as a map from `(depth, offset)` to the 32-byte word of the
  last `MSTORE`. At `KECCAK256`/`SHA3` with length 32 or 64, rebuild the bytes; skip if any word is unknown. Accept
  the candidate only if `keccak256(bytes)` equals the stack top of the following step; otherwise count it as
  discarded. 64 bytes is `Mapping { key: first word, base: second word }`; 32 bytes is `Array { base }`.

- [ ] **Step 5: Run and see them pass.** Run: `cargo test -p risex-audit && cargo clippy -p risex-audit --all-targets -- -D warnings`.

- [ ] **Step 6: Commit.** `git commit --no-gpg-sign -m "feat(audit): rebuild hash preimages from an opcode trace"`

---

### Task 2: Storage roots and slot resolution

**Files:**
- Create: `scripts/sync-roots.sh`, `audit/roots.toml`, `bin/risex-audit/src/resolve.rs`
- Test: `bin/risex-audit/tests/resolve.rs`

**Interfaces:**
- Consumes: `Preimages`, `Preimage` (Task 1).
- Produces:

```rust
pub struct Roots { /* root slot -> namespace */ }
impl Roots { pub fn load(path: &std::path::Path) -> eyre::Result<Self>; pub fn parse(text: &str) -> eyre::Result<Self>; }

pub enum HopKind { Key(B256), Index }
/// One hash step away from the previous position, then `offset` slots further.
pub struct Hop { pub kind: HopKind, pub offset: u64 }
/// Where a slot sits: a namespace root (or "plain" for slots below 2^32), an offset from it, then hops.
pub struct Path { pub namespace: String, pub offset: u64, pub hops: Vec<Hop> }
impl std::fmt::Display for Path { /* "ns+0[0x2][0x883]+2"; "[]" for Index; "+n" after a hop only when n > 0 */ }

pub fn resolve(slot: U256, pre: &Preimages, roots: &Roots) -> Option<Path>;
```

- [ ] **Step 1: Write `scripts/sync-roots.sh <path-to-risex-contracts>`.** It collects every distinct
  `erc7201:<namespace>` annotation under `src/`, computes each root with `cast index-erc7201 "<namespace>"`, and
  writes `"<namespace>" = "0x<root>"` lines, sorted, to `audit/roots.toml`.

Run: `scripts/sync-roots.sh /Users/tudo/repo/rise/risex-contracts`. Expected: 34 lines.

- [ ] **Step 2: Write the failing tests** in `bin/risex-audit/tests/resolve.rs`

```rust
/// Every slot the fixture transaction wrote, on either side of the diff, with its contract.
fn fixture_slots() -> Vec<(Address, U256)> { /* union of pre and post storage keys in diff.json */ }

#[test]
fn every_fixture_slot_resolves() {
    let (pre, _) = Preimages::from_steps(&fixture_steps());
    let roots = Roots::load(Path::new(ROOTS_TOML)).unwrap();
    let paths: Vec<String> = fixture_slots().iter().map(|(_, s)| resolve(*s, &pre, &roots).unwrap().to_string()).collect();
    for want in [
        "risex.storage.perps.market.TradingAccount+0[0x2][0x883]+2",
        "risex.storage.perps.market.TradingAccount+1[0x883]",
        "risex.storage.oracles.Perps+4",
        "plain+51[0x883]",
        "risex.storage.orderbook.MarketBook+0[0x53f10facfc8965750494e6965f5d6da39b41d852][0x2]+2[0x32e6a]+1",
        "risex.storage.orderbook.MarketBook+0[0x53f10facfc8965750494e6965f5d6da39b41d852][0x2]+2[0x32e6a][]",
    ] {
        assert!(paths.iter().any(|p| p == want), "missing {want} in {paths:#?}");
    }
}

#[test]
fn root_plus_offset_needs_no_preimage() {
    let roots = Roots::parse(r#""a.b" = "0x0cab9e2c0131755d595e7f6770fa22ba663e09f43158205a28470c72573da800""#).unwrap();
    let slot = U256::from_str_radix("0cab9e2c0131755d595e7f6770fa22ba663e09f43158205a28470c72573da804", 16).unwrap();
    assert_eq!(resolve(slot, &Preimages::default(), &roots).unwrap().to_string(), "a.b+4");
}

#[test]
fn unknown_hash_does_not_resolve() { /* a large slot, no preimages, no matching root => None */ }

#[test]
fn preimage_cycle_terminates() { /* a preimage whose base resolves back to itself must return None, not recurse forever */ }
```

Keys print as minimal hex (`0x2`, `0x883`, a full 20-byte address stays 40 digits because its leading byte is
non-zero).

- [ ] **Step 3: Run and see them fail.** Run: `cargo test -p risex-audit --test resolve`.

- [ ] **Step 4: Implement `resolve.rs`.** Order of checks for a position: inside a known root's first 2^32 slots,
  then below 2^32 (namespace `"plain"`), then `Preimages::floor`; recurse on the preimage's `base` and append a hop.
  Cap the recursion at 16 hops.

- [ ] **Step 5: Run and see them pass**, then clippy as before.

- [ ] **Step 6: Commit.** `git commit --no-gpg-sign -m "feat(audit): resolve written slots to ERC-7201 roots"`

---

### Task 3: Field names from forge's storage layout

**Files:**
- Create: `audit/layout/{foundry.toml,src/Harness.sol,layout.json}`, `bin/risex-audit/src/layout.rs`
- Test: `bin/risex-audit/tests/layout.rs`

**Interfaces:**
- Consumes: `Path`, `Hop`, `HopKind` (Task 2).
- Produces:

```rust
pub struct Layout { /* forge storageLayout JSON of Harness */ }
impl Layout { pub fn load(path: &std::path::Path) -> eyre::Result<Self>; pub fn parse(json: &str) -> eyre::Result<Self>; }

/// A value member occupying part of one slot.
pub struct Member { pub label: String, pub byte_offset: u8, pub bytes: u8 }
/// The named position of a slot: "accounts[·][·].orderRisk" style label, and the members packed into it.
pub struct Named { pub label: String, pub members: Vec<Member> }

pub fn name(path: &Path, layout: &Layout) -> Option<Named>;
/// Labels of the members whose bytes differ between the two words.
pub fn changed_members(named: &Named, pre: U256, post: U256) -> Vec<String>;
```

- [ ] **Step 1: Build the layout project.** `audit/layout/foundry.toml` sets `src = "src"`, the solc and EVM
  versions from the contracts' `foundry.toml`, `allow_paths` to the contracts repository, and its remappings with
  absolute paths (including `src/=<contracts>/src/`). `src/Harness.sol` declares one state variable per namespace
  that appears in `audit/roots.toml` and is perps-related (start with `perps.*`, `orderbook.*`, `oracles.*`,
  `shared.*`, `collateral.*`), named as the namespace with dots replaced by underscores, typed as the struct that
  the `@custom:storage-location erc7201:<namespace>` annotation sits above. A namespace whose struct cannot be
  imported is left out and listed in a comment.

Run: `forge inspect --root audit/layout Harness storageLayout --json > audit/layout/layout.json`
Expected: a JSON object with `storage` and `types`. If the standalone project cannot compile against the contracts
tree, rule on the smallest alternative that still leaves that tree untouched, and ledger it.

- [ ] **Step 2: Write the failing tests** in `bin/risex-audit/tests/layout.rs`, against a small hand-written
  layout in forge's format (kept in the test file), not the generated one:

```rust
// struct S { uint128 a; uint128 b; mapping(uint16 => mapping(uint32 => T)) m; uint256[3] arr; uint64[] dyn; }
// struct T { int128 size; int128 quote; uint8 lev; uint112 bal; }   // 2 slots
// Harness: S x_y;   (namespace "x.y")

#[test] fn packed_slot_lists_both_members()      { /* x.y+0            => label "x_y", members a (offset 0, 16 bytes), b (16, 16) */ }
#[test] fn mapping_value_struct_second_slot()    { /* x.y+1[k][k]+1    => label "x_y.m[·][·]", members lev, bal */ }
#[test] fn fixed_array_element()                 { /* x.y+3            => label "x_y.arr[1]" (arr starts at slot 2) */ }
#[test] fn dynamic_array_length_and_element()    { /* x.y+5 => "x_y.dyn" (length); x.y+5[]+0 => "x_y.dyn[·]" with four uint64 members */ }
#[test] fn only_the_changed_member_is_reported() { /* pre and post differ in b's 16 bytes only => ["b"] */ }
#[test] fn unknown_namespace_is_none()           { /* namespace "z" => None */ }
#[test] fn offset_past_the_struct_is_none()      { /* x.y+99 => None */ }
```

Then one test on the generated layout and the fixture: the path
`risex.storage.perps.market.TradingAccount+0[0x2][0x883]+2` names a slot whose members are the `OrderRisk` fields
(`notional`, `buyOpenSteps`, `sellOpenSteps`, `reserved`, `flags`).

- [ ] **Step 3: Run and see them fail.**

- [ ] **Step 4: Implement `layout.rs`.** Walk forge's type graph along the path:

```
cursor = the Harness variable for path.namespace; remaining = path.offset
loop:
  struct:   pick the member with member.slot <= remaining < member.slot + slots(member.type); remaining -= member.slot
            (several value members can share one slot: when the walk ends here, return all of them)
  static array: index = remaining / slots(base) (or by packed element when base is smaller than a slot); descend
  at a hop:  Key   => cursor must be a mapping: cursor = value type, remaining = hop.offset
             Index => cursor must be a dynamic array: cursor = base type, remaining = hop.offset
end: remaining must land inside the cursor type, else None
slots(type) = ceil(numberOfBytes / 32)
```

Labels use `·` in place of key values, so one field has one label across users and markets.

- [ ] **Step 5: Run and see them pass**, then clippy.

- [ ] **Step 6: Commit.** `git commit --no-gpg-sign -m "feat(audit): name storage slots from forge layouts"`

---

### Task 4: `risex-audit collect`

**Files:**
- Create: `bin/risex-audit/src/collect.rs`; modify `main.rs`, `lib.rs`
- Test: `bin/risex-audit/tests/collect.rs`

**Interfaces:**
- Consumes: Tasks 1 to 3; `risex_source::{Block, FileSource}`, `risex_abi::{decode, event_name}`, and `Emitters`.
  `Emitters` lives in `risex-indexer`'s library; depend on that crate's library for it (the constraint forbids the
  reverse direction only).
- Produces:

```rust
/// `prestateTracer` diff: address -> slot -> word, for each side.
#[derive(Deserialize)]
pub struct PrestateDiff { pub pre: BTreeMap<Address, Account>, pub post: BTreeMap<Address, Account> }
#[derive(Deserialize, Default)]
pub struct Account { #[serde(default)] pub storage: BTreeMap<U256, U256> }

#[derive(Serialize, Deserialize)]
pub struct SlotRow {
    pub tx: B256, pub block: u64,
    pub class: String,              // sorted, comma-joined "emitter.Event" set of the tx's tracked events
    pub contract: String,           // configured emitter name
    pub slot: U256, pub pre: U256, pub post: U256,
    pub path: Option<String>,       // None when the slot did not resolve
    pub field: Option<String>,      // None when the path has no layout
    pub changed: Vec<String>,
}

pub fn class_of(tx: &risex_source::TxLogs, emitters: &Emitters) -> String;
/// One row per slot in pre ∪ post of every tracked contract. A slot absent from one side reads as zero there.
pub fn attribute(tx: B256, block: u64, class: &str, diff: &PrestateDiff, pre: &Preimages,
                 roots: &Roots, layout: &Layout, emitters: &Emitters) -> Vec<SlotRow>;
```

CLI: `risex-audit collect --config <toml> --roots audit/roots.toml --layout audit/layout/layout.json --rpc <url>
--dir <recordings> --from <n> --to <n> --per-class <k> --out <file.jsonl> [--tx <hash>]...`. It classes every
transaction in the recorded range, takes the first `k` of each class in chain order plus every `--tx`, and for each
fetches the diff and the trace. Preimages accumulate across transactions. A trace the node refuses is counted as
`trace_too_big`; its rows are still written from the accumulated preimages. It ends by printing: transactions,
rows, resolved, named, `trace_too_big`, discarded preimages.

- [ ] **Step 1: Write the failing tests** in `bin/risex-audit/tests/collect.rs`

```rust
#[test]
fn fixture_tx_yields_one_resolved_row_per_written_slot() {
    let rows = attribute(TX, 26_708_390, "c", &fixture_diff(), &fixture_preimages(), &roots(), &layout(), &emitters());
    assert_eq!(rows.len(), fixture_slots().len());
    assert!(rows.iter().all(|r| r.path.is_some()));
    let risk = rows.iter().find(|r| r.path.as_deref() == Some("risex.storage.perps.market.TradingAccount+0[0x2][0x883]+2")).unwrap();
    assert_eq!(risk.contract, "perps_manager");
    assert!(!risk.changed.is_empty());
}

#[test]
fn without_preimages_rows_are_kept_unresolved() {
    let rows = attribute(TX, 1, "c", &fixture_diff(), &Preimages::default(), &roots(), &layout(), &emitters());
    assert_eq!(rows.len(), fixture_slots().len());
    assert!(rows.iter().any(|r| r.path.is_none()));          // hashed slots
    assert!(rows.iter().any(|r| r.path.is_some()));          // "risex.storage.oracles.Perps+4" needs no preimage
}

#[test]
fn slot_only_in_pre_reads_as_zeroed() { /* diff with a slot under pre only => one row, post == 0 */ }

#[test]
fn untracked_contracts_produce_no_rows() { /* Emitters::empty() => no rows */ }

#[test]
fn class_is_sorted_and_deduplicated() { /* the fixture block's first PlaceOrder tx => "oracle.PerpsImpactPricesUpdated,orders_manager.PlaceOrder,router.OrderWithClientId" */ }
```

- [ ] **Step 2: Run and see them fail.**

- [ ] **Step 3: Implement `collect.rs` and the command.** RPC calls go through alloy's raw request. The trace
  response is deserialized straight into `Vec<Step>` (serde ignores the other fields). Treat an RPC error whose
  message contains `Response is too big` as `trace_too_big`; any other error aborts with the transaction hash.

- [ ] **Step 4: Run and see them pass**, then clippy and `cargo test --workspace`.

- [ ] **Step 5: Find transactions for the rare events.** The recorded range has no liquidation, takeover, ADL,
  delisting, margin-mode change, isolated-margin change, fee-tier change, collateral transfer, or builder
  registration. For each of `Liquidate`, `Takeover`, `ADL`, `RiskResolution`, `DelistedPositionSettled`,
  `UpdateMarginMode`, `UpdateIsolatedPositionMarginBalance`, `UpdateFeeTier`, `UpdateMarketFeeTier`,
  `CollateralTransferred`, `CollectedLiquidationFees`, `MatchOtcOrder`, `SettleFundingRate`, `OpenMarket`,
  `UpdateMarketConfig`: query the subgraph for the three most recent transactions emitting it; where the subgraph
  does not index the event, use `eth_getLogs` on the archive RPC in windows of at most 5,000 blocks back from the
  head, stopping at 200,000 blocks. Save the hashes to `audit/rare-txs.txt` with the event beside each; list the
  events with no transaction found.

- [ ] **Step 6: Collect.**

Run: `cargo run --release -p risex-audit -- collect --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --dir recordings --from 26708334 --to 26708573 --per-class 3 --out recordings/attribution.jsonl $(sed 's/ .*//; s/^/--tx /' audit/rare-txs.txt)`
Expected: resolved equals rows, or the unresolved slots are few enough to list. Record the printed totals.

- [ ] **Step 7: Commit.** `git commit --no-gpg-sign -m "feat(audit): collect per-slot attribution for sampled transactions"`

---

### Task 5: `risex-audit report`

**Files:**
- Create: `bin/risex-audit/src/report.rs`, `docs/audit/attribution.md`; modify `main.rs`
- Test: `bin/risex-audit/tests/report.rs`

**Interfaces:**
- Consumes: `SlotRow` (Task 4).
- Produces:

```rust
pub struct FieldStat { pub contract: String, pub field: String, pub member: String,
                       pub txs: u64, pub classes: BTreeMap<String, u64>, pub example_tx: B256 }
pub struct Summary { pub rows: u64, pub resolved: u64, pub named: u64,
                     pub fields: Vec<FieldStat>,                       // sorted by contract, field, member
                     pub unresolved: Vec<(String, U256, B256)> }       // contract, slot, tx
pub fn summarise(rows: &[SlotRow]) -> Summary;
impl Summary { pub fn markdown(&self) -> String; }
```

One `FieldStat` per (contract, field, changed member). A row with no `field` is keyed by its `path` with key
values replaced by `·`; a row with no `path` goes to `unresolved`. A transaction counts once per stat however many
slots of that field it wrote.

- [ ] **Step 1: Write the failing tests** with hand-built rows: two transactions writing the same member count as
  `txs == 2`; one transaction writing two slots of one field counts as `txs == 1`; a row without `path` appears in
  `unresolved` and not in `fields`; `classes` counts transactions per class; `markdown()` contains one table row per
  stat and a coverage line with the three totals.

- [ ] **Step 2: Run and see them fail.**

- [ ] **Step 3: Implement `report.rs` and the command** (`risex-audit report --in <jsonl> --out <md>`).

- [ ] **Step 4: Run and see them pass**, clippy, `cargo test --workspace`.

- [ ] **Step 5: Generate.** Run: `cargo run --release -p risex-audit -- report --in recordings/attribution.jsonl --out docs/audit/attribution.md`

- [ ] **Step 6: Commit.** `git commit --no-gpg-sign -m "feat(audit): attribution report by contract and field"`

---

### Task 6: The audit and the bootstrap inventory

Written work argued from `docs/audit/attribution.md` and the contracts source. No code.

**Files:**
- Create: `docs/audit/2026-11-event-completeness.md`, `docs/audit/bootstrap-fields.md`
- Modify: `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (sections 11, 11a, 15)

- [ ] **Step 1: Classify every field** of `perps_manager`, `orders_manager`, `collateral_manager`, `fee_manager`,
  `oracle`, `funding` and `account_registry` that appears in the attribution report. One table row per (contract,
  field, member) with exactly one class:

| Class | Meaning | Evidence required in the row |
|---|---|---|
| Emitted | An event in the same transaction carries the new value | Event name and argument |
| Derivable | Recomputable from events and earlier state | The events, and the Solidity function whose arithmetic the reducer must mirror (`file:line`) |
| Gap | Neither | See step 2 |
| Not needed | The reducer's state does not include it | Why (for example a transient cache, a nonce) |

`authorization` gets one line: needed or not, with the reason.

- [ ] **Step 2: Write one entry per Gap** with: the field and the function that writes it (`file:line`); an example
  transaction from the attribution rows; the interim workaround (live: the shred's storage change for that slot;
  catch-up: `debug_traceTransaction` with the prestate diff, which is not an `eth_call`); and the suggested contract
  change, as a Solidity event declaration and the emit site, sized to what the reducer needs.

- [ ] **Step 3: List what was not exercised.** Every event in `audit/rare-txs.txt` with no transaction found, and
  every namespace in `audit/roots.toml` that never appeared in the rows, each marked "not covered by this audit".

- [ ] **Step 4: Write `docs/audit/bootstrap-fields.md`.** For every field classed Emitted, Derivable or Gap: the
  view function that returns it at a block, or "raw read" with the slot path pattern from the attribution report.
  Fields reachable only through enumeration (every tick of a book, every order of a level) name the enumeration
  source: a view, an event history, or a storage scan.

- [ ] **Step 5: Update the spec.** Section 11: tracing is available on the archive node, so catch-up for gapped
  fields uses the prestate diff; replace the "re-read at a sealed block" call. Section 11a: point at
  `bootstrap-fields.md`. Section 15: remove the items this plan closed, add the "not covered" list.

- [ ] **Step 6: Check the documents against the report.** Every (contract, field, member) row of
  `docs/audit/attribution.md` for the seven contracts appears in the classification table exactly once; every Gap
  has all four parts; every `file:line` opens to the named function.

- [ ] **Step 7: Commit.** `git commit --no-gpg-sign -m "docs(audit): event-completeness audit and bootstrap inventory"`

---

## Out of this plan

Building the reducer, applying any event to state, the storage-diff workaround code itself, and any change to the
contracts.
