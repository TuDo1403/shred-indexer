# RISEx Indexer, Plan 1: Ingest and Decode

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Rust workspace that pulls RISEx logs from recorded files, the archive RPC, and the live shred stream,
decodes every RISEx event into typed values, and reports decode coverage and per-shred storage writes.

**Architecture:** Three crates. `risex-source` yields blocks of per-tx logs from a file, an RPC, or shreds.
`risex-abi` turns a log into a typed event. `bin/risex-indexer` wires them into two commands: `scan` (coverage over a
block range) and `tail` (live shreds, with one audit row per shred). No state reducer yet.

**Tech Stack:** Rust 2024 on toolchain 1.96, `alloy = "2"` (the version the first consumer, the Rust risk bot, links),
tokio, clap, serde, tokio-tungstenite, criterion.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md`

**This is plan 1 of 6.** Later plans, each written after the one before it lands: (2) event-completeness audit and
bootstrap field inventory, (3) settled-state reducer and differential harness, (4) queue mirror and projection,
(5) orderer, undo journal, seal check, snapshots, bootstrap, (6) views and risk-bot integration. Plan 2 reads the
audit rows this plan produces.

## Global Constraints

- No `eth_call` in any crate in this plan. `cast call` is allowed only in the one-off address check in Task 4.
- Perps only. Spot events may appear in the ABI union but are never required to decode.
- Rust edition 2024, `rust-toolchain.toml` channel `1.96`, components `rustfmt`, `clippy`.
- Workspace lints: copy `[workspace.lints.rust]` and `[workspace.lints.clippy]` from
  `/Users/tudo/repo/rise/risex-backbone/Cargo.toml`, and add `unwrap_used = "deny"` under clippy.
- `alloy = { version = "2", features = ["provider-http", "sol-types", "json-abi", "rpc-types"] }`. Before using an
  alloy API named in this plan, confirm its current name with Context7; the plan states intent, the docs state names.
- Chain: RISE mainnet, chain id `4153`. Archive RPC `https://archive.rpc.risechain.com`.
- Commits: Conventional Commits. No AI or Claude attribution in any commit, branch, or file.
- Code is extracted from the risk bot at `/Users/tudo/repo/rise/risex-risk-bot/.worktrees/riskbot-rust/riskbot`
  (commit `f151414`). Copy, do not add a path dependency.

## Review Focus

1. A log from a configured emitter whose topic0 the ABI does not know (a contract upgrade): `scan` must exit
   non-zero and name the emitter, topic0, block, and tx index. Test in Task 4.
2. A block the RPC does not have yet (`"result": null`): `SourceError::NotYetAvailable`, never a panic or an empty
   block. Test in Task 3.
3. A block with no transactions, and a tx with no logs: a valid `Block` with empty lists. Test in Task 1.
4. A log with a known topic0 but short or corrupt data: `DecodeError::Malformed`, never a panic. Test in Task 2.
5. A shred sequence gap, duplicate, or reconnect: surfaced as `StreamItem::Gap` and counted by `tail`; the tx index
   counter restarts correctly at the next block. Tests in Tasks 3 and 5.

---

## File structure

```
Cargo.toml                         workspace, lints, shared dependency versions
rust-toolchain.toml
.gitignore                         target/, recordings/
.serena/project.yml                Serena project file, language rust
config/mainnet.toml                chain id and emitter addresses
fixtures/26708390.json             one recorded mainnet block (envelope format, Task 1)
scripts/sync-abi.sh                builds crates/risex-abi/abi/risex_events.json from forge artifacts
crates/risex-source/src/lib.rs     Block, TxLogs, SourceError, BlockSource
crates/risex-source/src/record.rs  envelope format: parse and write
crates/risex-source/src/file.rs    FileSource
crates/risex-source/src/rpc.rs     RpcSource
crates/risex-source/src/shred/     wire.rs, stream.rs (extracted), mod.rs
crates/risex-abi/abi/              risex_events.json, SOURCE (contracts commit)
crates/risex-abi/src/lib.rs        Event, DecodeError, decode, event_name
crates/risex-abi/benches/decode.rs
bin/risex-indexer/src/main.rs      clap commands
bin/risex-indexer/src/config.rs    Emitters
bin/risex-indexer/src/scan.rs      Report, scan_block
bin/risex-indexer/src/tail.rs      AuditRow, audit_row, TxCounter
```

---

### Task 1: Workspace, block types, and the file source

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `.gitignore`, `.serena/project.yml`
- Create: `crates/risex-source/Cargo.toml`, `crates/risex-source/src/{lib,record,file}.rs`
- Create: `fixtures/26708390.json`
- Test: `crates/risex-source/tests/file_source.rs`

**Interfaces:**
- Produces:

```rust
// lib.rs
pub struct TxLogs { pub tx_index: u32, pub tx_hash: B256, pub logs: Vec<alloy::primitives::Log> }
pub struct Block { pub number: u64, pub hash: B256, pub timestamp: u64, pub txs: Vec<TxLogs> }
pub enum SourceError {
    NotYetAvailable(u64),
    Malformed { block: u64, reason: String },
    Transport(String),
}
pub trait BlockSource {
    fn block(&mut self, number: u64) -> impl Future<Output = Result<Block, SourceError>> + Send;
}
// record.rs: the on-disk envelope is {"number": u64, "hash": "0x..", "timestamp": u64, "receipts": [<RPC receipts>]}
pub fn parse_envelope(number: u64, json: &[u8]) -> Result<Block, SourceError>;
pub fn write_envelope(number: u64, hash: B256, timestamp: u64, receipts: &serde_json::Value) -> Vec<u8>;
// file.rs: reads <dir>/<number>.json
pub struct FileSource { /* dir */ }
impl FileSource { pub fn new(dir: impl Into<PathBuf>) -> Self; }
impl BlockSource for FileSource { /* missing file => NotYetAvailable */ }
```

- [ ] **Step 1: Create the repository and workspace**

```bash
cd /Users/tudo/repo/rise/risex-indexer
git init -b main && git commit --allow-empty -m "chore: initial commit" && git switch -c feat/ingest-decode
```

Write `Cargo.toml` (members `crates/*`, `bin/*`, resolver 2, the lints from Global Constraints),
`rust-toolchain.toml`, `.gitignore`, and `.serena/project.yml` (template in `~/.claude/CLAUDE.md`, `languages: [rust]`,
ignored path `target/`).

- [ ] **Step 2: Record the fixture block**

```bash
RPC=https://archive.rpc.risechain.com; B=0x19789A6
rcpt=$(curl -s -X POST $RPC -H 'content-type: application/json' \
  -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getBlockReceipts\",\"params\":[\"$B\"]}")
hdr=$(curl -s -X POST $RPC -H 'content-type: application/json' \
  -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getBlockByNumber\",\"params\":[\"$B\",false]}")
jq -n --argjson r "$rcpt" --argjson h "$hdr" \
  '{number: 26708390, hash: $h.result.hash, timestamp: ($h.result.timestamp | ltrimstr("0x") | explode
    | reduce .[] as $c (0; . * 16 + (if $c > 96 then $c - 87 else $c - 48 end))), receipts: $r.result}' \
  > fixtures/26708390.json
```

Expected: a file of about 240 KB whose `hash` is
`0xfcdd9524231963843fe28b4a7aa472f1068de38a50b4424d4217431c051bbe96`.

- [ ] **Step 3: Write the failing tests** in `crates/risex-source/tests/file_source.rs`

```rust
#[tokio::test]
async fn reads_fixture_block() {
    let mut src = FileSource::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"));
    let b = src.block(26_708_390).await.unwrap();
    assert_eq!(b.number, 26_708_390);
    assert_eq!(b.hash, b256!("fcdd9524231963843fe28b4a7aa472f1068de38a50b4424d4217431c051bbe96"));
    assert_eq!(b.timestamp, 0x6af3_0fa5);
    assert_eq!(b.txs.len(), 39);
    assert_eq!(b.txs.iter().map(|t| t.logs.len()).sum::<usize>(), 294);
    assert_eq!(b.txs.iter().filter(|t| t.logs.is_empty()).count(), 16);
    assert!(b.txs.iter().enumerate().all(|(i, t)| t.tx_index as usize == i));
}

#[tokio::test]
async fn missing_file_is_not_yet_available() {
    let mut src = FileSource::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"));
    assert!(matches!(src.block(1).await, Err(SourceError::NotYetAvailable(1))));
}

#[test]
fn empty_block_parses() {
    let json = br#"{"number":7,"hash":"0x00000000000000000000000000000000000000000000000000000000000000aa","timestamp":9,"receipts":[]}"#;
    let b = parse_envelope(7, json).unwrap();
    assert!(b.txs.is_empty() && b.timestamp == 9);
}

#[test]
fn number_mismatch_is_malformed() {
    let json = br#"{"number":8,"hash":"0x00000000000000000000000000000000000000000000000000000000000000aa","timestamp":9,"receipts":[]}"#;
    assert!(matches!(parse_envelope(7, json), Err(SourceError::Malformed { block: 7, .. })));
}

#[test]
fn envelope_round_trips() {
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/26708390.json")).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    let a = parse_envelope(26_708_390, &raw).unwrap();
    let again = write_envelope(a.number, a.hash, a.timestamp, &v["receipts"]);
    let b = parse_envelope(26_708_390, &again).unwrap();
    assert_eq!(a.txs.len(), b.txs.len());
}
```

- [ ] **Step 4: Run the tests and see them fail**

Run: `cargo test -p risex-source`
Expected: compile errors for the missing items.

- [ ] **Step 5: Implement** `lib.rs`, `record.rs`, `file.rs`. Receipts are read as `serde_json::Value`; from each
  receipt take `transactionIndex`, `transactionHash`, and `logs[].{address,topics,data}`. Sort by `transactionIndex`.
  Any missing field is `Malformed` with the field name in `reason`.

- [ ] **Step 6: Run the tests and see them pass**

Run: `cargo test -p risex-source && cargo clippy -p risex-source --all-targets -- -D warnings`
Expected: 5 passed, no warnings.

- [ ] **Step 7: Commit**

```bash
git add -A && git commit -m "feat(source): block types, recording envelope, file source"
```

---

### Task 2: `risex-abi`, typed event decoding

**Files:**
- Create: `scripts/sync-abi.sh`, `crates/risex-abi/abi/{risex_events.json,SOURCE}`
- Create: `crates/risex-abi/Cargo.toml`, `crates/risex-abi/src/lib.rs`, `crates/risex-abi/benches/decode.rs`
- Test: `crates/risex-abi/tests/decode.rs`

**Interfaces:**
- Consumes: `risex_source::{FileSource, BlockSource, Block}` as a dev-dependency, for the fixture.
- Produces:

```rust
alloy::sol!(RisexEvents, "abi/risex_events.json");          // generates the events enum
alloy::sol! { event ValueUpdate(bytes32 indexed id, uint64 timestampNs, int192 quantizedValue); }  // Stork

pub enum Event { Risex(RisexEvents::RisexEventsEvents), Stork(ValueUpdate) }
pub enum DecodeError {
    NoTopics,
    UnknownTopic(B256),
    Malformed { topic0: B256, reason: String },
}
pub fn decode(log: &alloy::primitives::Log) -> Result<Event, DecodeError>;
/// Name for a topic0 this crate can decode, e.g. "PlaceOrder". Backed by a map built once from the embedded ABI.
pub fn event_name(topic0: &B256) -> Option<&'static str>;
```

- [ ] **Step 1: Write `scripts/sync-abi.sh <path-to-risex-contracts>`**

It must: read every `out/*/*.json` artifact whose `.metadata.settings.compilationTarget` key starts with `src/`
(check one artifact first; forge writes that field by default), collect every ABI entry with `type == "event"`,
drop duplicates by full signature including `indexed` flags, sort by signature, and write the array to
`crates/risex-abi/abi/risex_events.json`. It writes the contracts repo's `git rev-parse HEAD` to `abi/SOURCE`. If a
fixture event resolves only from an artifact outside `src/`, add that artifact's name to an explicit `EXTRA` list
at the top of the script instead of widening the filter.

Run: `scripts/sync-abi.sh /Users/tudo/repo/rise/risex-contracts`
Expected: a JSON array of events; `jq length` prints a number above 100.

- [ ] **Step 2: Write the failing tests** in `crates/risex-abi/tests/decode.rs`

```rust
async fn fixture() -> risex_source::Block { /* FileSource on ../../fixtures, block 26_708_390 */ }

#[tokio::test]
async fn every_fixture_log_decodes_with_expected_counts() {
    let b = fixture().await;
    let mut counts = std::collections::BTreeMap::<&str, u32>::new();
    for log in b.txs.iter().flat_map(|t| &t.logs) {
        decode(log).unwrap();
        *counts.entry(event_name(&log.topics()[0]).unwrap()).or_default() += 1;
    }
    let want = [
        ("ValueUpdate", 139), ("OracleData", 108), ("PerpsImpactPricesUpdated", 15), ("PlaceOrder", 10),
        ("OrderWithClientId", 8), ("CancelOrder", 7), ("OnTakeLevel", 1), ("CollectedFees", 1),
        ("OnSettleMakerChunk", 1), ("SettlementProgressed", 1), ("FallbackPriceUpdated", 1), ("SetPrice", 1),
        ("SnapshotPremiumIndex", 1),
    ];
    assert_eq!(counts, want.into_iter().collect());
}

#[tokio::test]
async fn stork_value_update_is_its_own_variant() {
    let b = fixture().await;
    let topic = b256!("e24720f45cb74f2d55f1deebb6098f50f10b511dab8a7d47c4819a08dcd0b895");
    let log = b.txs.iter().flat_map(|t| &t.logs).find(|l| l.topics()[0] == topic).unwrap();
    assert!(matches!(decode(log), Ok(Event::Stork(_))));
}

#[test]
fn no_topics() {
    let log = Log::new_unchecked(Address::ZERO, vec![], Bytes::new());
    assert!(matches!(decode(&log), Err(DecodeError::NoTopics)));
}

#[test]
fn unknown_topic() {
    let t = B256::repeat_byte(0x11);
    let log = Log::new_unchecked(Address::ZERO, vec![t], Bytes::new());
    assert!(matches!(decode(&log), Err(DecodeError::UnknownTopic(x)) if x == t));
}

#[tokio::test]
async fn truncated_data_is_malformed_not_a_panic() {
    let b = fixture().await;
    let good = b.txs.iter().flat_map(|t| &t.logs)
        .find(|l| event_name(&l.topics()[0]) == Some("PlaceOrder")).unwrap();
    let cut = Log::new_unchecked(good.address, good.topics().to_vec(), good.data.data.slice(..31));
    assert!(matches!(decode(&cut), Err(DecodeError::Malformed { .. })));
}
```

- [ ] **Step 3: Run the tests and see them fail**

Run: `cargo test -p risex-abi`
Expected: compile errors for `decode`, `event_name`, `Event`, `DecodeError`.

- [ ] **Step 4: Implement `lib.rs`.** `decode` checks topic0 against `ValueUpdate`'s signature hash first, then
  calls the generated enum's raw-log decoder; map its "unknown selector" error to `UnknownTopic` and every other
  error to `Malformed`. `event_name` parses the embedded JSON with alloy's JSON-ABI type once (`LazyLock`), keyed by
  each event's selector, plus the `ValueUpdate` entry. The u16 event-id registry in the spec belonged to the dropped
  log codec and is not built.

- [ ] **Step 5: Run the tests and see them pass**

Run: `cargo test -p risex-abi && cargo clippy -p risex-abi --all-targets -- -D warnings`
Expected: 5 passed.

- [ ] **Step 6: Add the decode benchmark** `benches/decode.rs` (criterion, `harness = false`): load the fixture once,
  then measure decoding all 294 logs per iteration.

Run: `cargo bench -p risex-abi`
Expected: a time per iteration; divide by 294 and put the per-log figure in the commit message. The spec's target
is 50 to 100 ns per log. This plan records the number and does not gate on it.

- [ ] **Step 7: Commit**

```bash
git add -A && git commit -m "feat(abi): typed RISEx and Stork event decoding from forge ABIs"
```

---

### Task 3: RPC source and shred stream

**Files:**
- Create: `crates/risex-source/src/rpc.rs`, `crates/risex-source/src/shred/{mod,wire,stream}.rs`
- Test: `crates/risex-source/tests/{rpc_source,shred_wire}.rs`

**Interfaces:**
- Consumes: `parse_envelope`, `write_envelope`, `Block`, `SourceError`, `BlockSource` from Task 1.
- Produces:

```rust
// rpc.rs
pub struct RpcSource { /* provider */ }
impl RpcSource { pub fn new(url: url::Url) -> Self; }
impl BlockSource for RpcSource { /* eth_getBlockReceipts + eth_getBlockByNumber(false) */ }
/// Pure half, unit-tested: builds a Block from the two raw JSON-RPC results.
pub fn block_from_rpc(number: u64, receipts: &serde_json::Value, header: &serde_json::Value)
    -> Result<Block, SourceError>;

// shred/wire.rs: copied from riskbot src/replica/wire.rs, names unchanged
pub struct Shred { pub block_number: u64, pub block_timestamp: u64, pub shred_idx: u32,
                   pub transactions: Vec<ShredTx>, pub state_changes: BTreeMap<Address, AccountChange> }
pub struct ShredTx { pub transaction: Tx, pub receipt: Receipt }
pub struct AccountChange { pub storage: HashMap<U256, U256> }
// shred/stream.rs: copied from riskbot src/replica/stream.rs, names unchanged
pub struct StreamConfig { pub ws_url: Url, /* timeouts, backoff */ }
pub enum GapReason { ShredIdx, SkippedBlock, Reconnect }
pub enum StreamItem { Connected, Shred { shred: Shred, recv: Instant },
                      Gap { after: Option<(u64, u32)>, next: (u64, u32), reason: GapReason } }
pub async fn run_stream(cfg: StreamConfig, out: mpsc::Sender<StreamItem>, stop: watch::Receiver<bool>);
```

- [ ] **Step 1: Write the failing RPC tests** in `tests/rpc_source.rs`

```rust
#[test]
fn null_receipts_is_not_yet_available() {
    let r = block_from_rpc(5, &serde_json::Value::Null, &serde_json::Value::Null);
    assert!(matches!(r, Err(SourceError::NotYetAvailable(5))));
}

#[test]
fn builds_block_from_fixture_parts() {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(FIXTURE).unwrap()).unwrap();
    let header = serde_json::json!({ "hash": v["hash"], "timestamp": "0x6af30fa5", "number": "0x19789a6" });
    let b = block_from_rpc(26_708_390, &v["receipts"], &header).unwrap();
    assert_eq!((b.txs.len(), b.timestamp), (39, 0x6af3_0fa5));
}

#[test]
fn header_for_another_block_is_malformed() {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(FIXTURE).unwrap()).unwrap();
    let header = serde_json::json!({ "hash": v["hash"], "timestamp": "0x1", "number": "0x1" });
    assert!(matches!(block_from_rpc(26_708_390, &v["receipts"], &header),
                     Err(SourceError::Malformed { block: 26_708_390, .. })));
}

#[tokio::test]
#[ignore = "network: hits the archive RPC"]
async fn live_block_matches_fixture() {
    let mut src = RpcSource::new("https://archive.rpc.risechain.com".parse().unwrap());
    assert_eq!(src.block(26_708_390).await.unwrap().txs.len(), 39);
}
```

- [ ] **Step 2: Copy the shred client.** Copy `wire.rs` and `stream.rs` from the risk bot into
  `crates/risex-source/src/shred/`. `wire.rs` imports `crate::probe::record::as_u64`; copy that one function into
  `wire.rs` as a private helper. Copy any `#[cfg(test)]` modules those two files carry. Add `tokio-tungstenite`
  (`0.29`, `rustls-tls-webpki-roots`), `futures-util`, `url` to the crate. Change nothing else.

- [ ] **Step 3: Write the failing shred wire tests** in `tests/shred_wire.rs`

```rust
const SHRED: &str = r#"{
  "blockNumber": "0x10", "blockTimestamp": 1700000000, "shredIdx": 2,
  "transactions": [{ "transaction": { "hash": "0x00000000000000000000000000000000000000000000000000000000000000bb" },
                     "receipt": { "status": "0x1", "logs": [{ "address": "0x00000000000000000000000000000000000000a1",
                       "topics": ["0x1111111111111111111111111111111111111111111111111111111111111111"], "data": "0x" }] } }],
  "stateChanges": { "0x00000000000000000000000000000000000000a1": { "storage": { "0x1": "0x2" } },
                    "0x00000000000000000000000000000000000000a2": { "storage": { "0x3": "0x4" } } }
}"#;

#[test]
fn parses_hex_and_decimal_quantities() {
    let s: Shred = serde_json::from_str(SHRED).unwrap();
    assert_eq!((s.block_number, s.block_timestamp, s.shred_idx), (16, 1_700_000_000, 2));
    assert_eq!(s.transactions.len(), 1);
    assert!(s.transactions[0].ok());
    assert_eq!(s.state_changes.len(), 2);
}

#[test]
fn missing_lists_default_to_empty() {
    let s: Shred = serde_json::from_str(r#"{"blockNumber":1,"blockTimestamp":1,"shredIdx":0}"#).unwrap();
    assert!(s.transactions.is_empty() && s.state_changes.is_empty());
}
```

- [ ] **Step 4: Run the tests and see them fail**

Run: `cargo test -p risex-source`
Expected: compile errors for `block_from_rpc`, `RpcSource`.

- [ ] **Step 5: Implement `rpc.rs`.** `block_from_rpc` reuses the receipt parsing from `record.rs`; refactor that into
  one shared private function taking the receipts array, so the file and RPC paths cannot drift. `RpcSource::block`
  sends the two requests with the provider's raw-request call and passes the results to `block_from_rpc`. Transport
  failures map to `SourceError::Transport`.

- [ ] **Step 6: Run all tests, including the network one once**

Run: `cargo test -p risex-source && cargo test -p risex-source -- --ignored && cargo clippy -p risex-source --all-targets -- -D warnings`
Expected: all pass. If the copied stream tests exist, they pass unchanged.

- [ ] **Step 7: Commit**

```bash
git add -A && git commit -m "feat(source): archive RPC source and shred stream client from riskbot"
```

---

### Task 4: `risex-indexer scan`, decode coverage over a block range

**Files:**
- Create: `bin/risex-indexer/Cargo.toml`, `bin/risex-indexer/src/{main,config,scan}.rs`, `config/mainnet.toml`
- Test: `bin/risex-indexer/tests/scan.rs`

**Interfaces:**
- Consumes: `BlockSource`, `Block`, `FileSource`, `RpcSource` (Tasks 1, 3); `decode`, `event_name`, `DecodeError`
  (Task 2).
- Produces:

```rust
// config.rs
pub struct Emitters { /* name by address */ }
impl Emitters {
    pub fn load(path: &Path) -> anyhow::Result<Self>;       // reads [emitters] name = "0x.."
    pub fn name(&self, a: &Address) -> Option<&str>;
}
// scan.rs
pub struct Undecodable { pub block: u64, pub tx_index: u32, pub emitter: String, pub topic0: Option<B256>, pub reason: String }
#[derive(Default)]
pub struct Report {
    pub decoded: BTreeMap<(String, &'static str), u64>,     // (emitter name, event name)
    pub undecodable: Vec<Undecodable>,                       // configured emitter, failed to decode
    pub unconfigured: BTreeMap<(Address, Option<B256>), u64>,
}
pub fn scan_block(block: &Block, emitters: &Emitters, report: &mut Report);
impl Report { pub fn ok(&self) -> bool; }                   // true when undecodable is empty
```

CLI: `risex-indexer scan --config <path> (--dir <path> | --rpc <url>) --from <n> --to <n> [--record <dir>]`.
It prints one line per `decoded` entry, then `unconfigured`, then `undecodable`, and exits `1` when `!report.ok()`.
With `--record` and `--rpc`, each fetched block is also written with `write_envelope` as `<dir>/<number>.json`.

- [ ] **Step 1: Write `config/mainnet.toml`**

```toml
chain_id = 4153

# Roles below are inferred from which events each address emitted in blocks 26708334..26708573.
# Step 6 confirms each one against the chain before this file is trusted.
[emitters]
orders_manager    = "0xe03c1d5081eb2d0e6bfd62a949c5b12efa44f2cd"  # PlaceOrder, CancelOrder
perps_manager     = "0x53f10facfc8965750494e6965f5d6da39b41d852"  # OnTakeLevel, OnSettleMakerChunk
oracle            = "0x8fc4d0cf74cdf595254cb763d4c05d38df0e9503"  # OracleData, PerpsImpactPricesUpdated
stork             = "0xacc0a0cf13571d30b4b8637996f5d6d774d4fd62"  # ValueUpdate
funding           = "0x069edf2c2a3c93b54640ae142b9f5375fe4a207a"  # SnapshotPremiumIndex
fee_manager       = "0x11541dc387b9c307043ea732127df92b80bab52b"  # CollectedFees
client_id_emitter = "0xaadde0cea454f2bcb26f46ed54c5709b7bb34a7e"  # OrderWithClientId; role unconfirmed
set_price_emitter = "0x9b1685839cb36724eb6295f76de8cc9207ae354c"  # SetPrice; role unconfirmed
```

- [ ] **Step 2: Write the failing tests** in `bin/risex-indexer/tests/scan.rs`

```rust
#[tokio::test]
async fn fixture_block_is_fully_covered() {
    let emitters = Emitters::load(Path::new(MAINNET_TOML)).unwrap();
    let block = fixture().await;
    let mut r = Report::default();
    scan_block(&block, &emitters, &mut r);
    assert!(r.ok());
    assert_eq!(r.decoded.values().sum::<u64>() + r.unconfigured.values().sum::<u64>(), 294);
    assert_eq!(r.decoded[&("orders_manager".to_string(), "PlaceOrder")], 10);
    assert_eq!(r.decoded[&("stork".to_string(), "ValueUpdate")], 139);
}

#[tokio::test]
async fn unknown_topic_from_configured_emitter_fails_the_scan() {
    let emitters = Emitters::load(Path::new(MAINNET_TOML)).unwrap();
    let mut block = fixture().await;
    let om: Address = "0xe03c1d5081eb2d0e6bfd62a949c5b12efa44f2cd".parse().unwrap();
    block.txs[0].logs.push(Log::new_unchecked(om, vec![B256::repeat_byte(0x22)], Bytes::new()));
    let mut r = Report::default();
    scan_block(&block, &emitters, &mut r);
    assert!(!r.ok());
    let u = &r.undecodable[0];
    assert_eq!((u.block, u.tx_index, u.emitter.as_str(), u.topic0), (26_708_390, 0, "orders_manager", Some(B256::repeat_byte(0x22))));
}

#[tokio::test]
async fn unknown_emitter_is_reported_but_does_not_fail() {
    let emitters = Emitters::load(Path::new(MAINNET_TOML)).unwrap();
    let mut block = fixture().await;
    block.txs[0].logs.push(Log::new_unchecked(Address::repeat_byte(0x99), vec![B256::repeat_byte(0x22)], Bytes::new()));
    let mut r = Report::default();
    scan_block(&block, &emitters, &mut r);
    assert!(r.ok());
    assert_eq!(r.unconfigured[&(Address::repeat_byte(0x99), Some(B256::repeat_byte(0x22)))], 1);
}

#[test]
fn duplicate_address_in_config_is_rejected() { /* two names, one address => Emitters::load is Err */ }
```

- [ ] **Step 3: Run the tests and see them fail**

Run: `cargo test -p risex-indexer`
Expected: compile errors.

- [ ] **Step 4: Implement `config.rs`, `scan.rs`, and the `scan` command in `main.rs`.** Use `tracing` for progress
  (one info line per 100 blocks with blocks per second). A `NotYetAvailable` block ends the scan with a clear message
  and the report so far.

- [ ] **Step 5: Run the tests and see them pass**

Run: `cargo test -p risex-indexer && cargo clippy --workspace --all-targets -- -D warnings`
Expected: 4 passed.

- [ ] **Step 6: Scan a real range and confirm the emitter list**

Run: `cargo run -p risex-indexer --release -- scan --config config/mainnet.toml --rpc https://archive.rpc.risechain.com --from 26708334 --to 26708573 --record recordings/`
Expected: exit code 0, 168,280 logs accounted for across `decoded` and `unconfigured`.

For every `unconfigured` address whose topic0 has an `event_name`, and for the two `role unconfirmed` entries: find
the address's role from the perps manager's registry getters with `cast call` at a pinned block (this one-off check
is the only chain read allowed in this plan), then add or rename it in `config/mainnet.toml`. Re-run until every
RISEx event is attributed to a named emitter. Record the pinned block number in a comment at the top of the file.

- [ ] **Step 7: Commit**

```bash
git add -A && git commit -m "feat(indexer): scan command reporting decode coverage per emitter"
```

---

### Task 5: `risex-indexer tail`, live shreds and audit rows

**Files:**
- Create: `bin/risex-indexer/src/tail.rs`; modify `bin/risex-indexer/src/main.rs`
- Test: `bin/risex-indexer/tests/tail.rs`

**Interfaces:**
- Consumes: `Shred`, `StreamItem`, `GapReason`, `StreamConfig`, `run_stream` (Task 3); `Emitters` (Task 4);
  `decode`, `event_name` (Task 2).
- Produces:

```rust
/// Assigns each tx its index within the block, since a shred carries no tx index.
#[derive(Default)]
pub struct TxCounter { /* current block, next index */ }
impl TxCounter {
    /// Index of the first tx of this shred. Resets when block_number changes.
    pub fn first_index(&mut self, shred: &Shred) -> u32;
    /// Call on StreamItem::Gap: indexes are unknown until the next block starts at shred 0.
    pub fn poison(&mut self);
    pub fn is_exact(&self) -> bool;
}

#[derive(serde::Serialize)]
pub struct AuditRow {
    pub block: u64,
    pub shred_idx: u32,
    pub first_tx_index: Option<u32>,          // None while the counter is poisoned
    pub events: Vec<(String, String)>,        // (emitter name, event name), in log order
    pub undecodable: u32,
    pub writes: BTreeMap<String, usize>,      // emitter name -> storage slots written
    pub silent: Vec<String>,                  // configured contracts written with no event of their own in this shred
}
pub fn audit_row(shred: &Shred, emitters: &Emitters, first_tx_index: Option<u32>) -> AuditRow;
```

CLI: `risex-indexer tail --config <path> --ws <url> [--audit <file.jsonl>] [--seconds <n>]`. It prints a status line
every 5 seconds (shreds, txs, logs, undecodable, gaps by reason) and, with `--audit`, appends one JSON line per shred
that touched a configured contract. On exit it prints the totals.

- [ ] **Step 1: Write the failing tests** in `bin/risex-indexer/tests/tail.rs`

```rust
fn shred(block: u64, idx: u32, txs: usize) -> Shred { /* build via serde_json from a template with `txs` empty txs */ }

#[test]
fn tx_index_runs_across_shreds_and_resets_per_block() {
    let mut c = TxCounter::default();
    assert_eq!(c.first_index(&shred(10, 0, 2)), 0);
    assert_eq!(c.first_index(&shred(10, 1, 1)), 2);
    assert_eq!(c.first_index(&shred(11, 0, 1)), 0);
    assert!(c.is_exact());
}

#[test]
fn gap_poisons_until_next_block_starts_at_zero() {
    let mut c = TxCounter::default();
    c.first_index(&shred(10, 0, 1));
    c.poison();
    c.first_index(&shred(10, 3, 1));
    assert!(!c.is_exact());
    c.first_index(&shred(11, 0, 1));
    assert!(c.is_exact());
}

#[test]
fn joining_mid_block_is_not_exact() {
    let mut c = TxCounter::default();
    c.first_index(&shred(10, 4, 1));
    assert!(!c.is_exact());
}

#[test]
fn silent_write_is_flagged() {
    // Emitters: a1 = "alpha", a2 = "beta". The shred (Task 3's SHRED constant) has one log from a1 and storage
    // writes on both a1 and a2. The a1 log's topic is unknown, so it counts as undecodable, not as an event.
    let row = audit_row(&parsed_shred(), &two_emitters(), Some(0));
    assert_eq!(row.writes, [("alpha".into(), 1), ("beta".into(), 1)].into_iter().collect());
    assert_eq!(row.silent, vec!["beta".to_string()]);
    assert_eq!(row.undecodable, 1);
    assert!(row.events.is_empty());
}

#[test]
fn writes_on_unconfigured_contracts_are_ignored() {
    let row = audit_row(&parsed_shred(), &Emitters::empty(), Some(0));
    assert!(row.writes.is_empty() && row.silent.is_empty());
}
```

`silent` uses "any log from that contract", decodable or not, so `alpha` is not silent above.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p risex-indexer --test tail`
Expected: compile errors.

- [ ] **Step 3: Implement `tail.rs` and the command.** Add `Emitters::empty()`. The command spawns `run_stream`,
  drains its channel, calls `TxCounter::poison` on every `StreamItem::Gap`, and counts gaps by `GapReason`. Stop on
  Ctrl-C or after `--seconds`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all --check`
Expected: all pass.

- [ ] **Step 5: Run it against mainnet for ten minutes**

Run: `cargo run -p risex-indexer --release -- tail --config config/mainnet.toml --ws <mainnet shred WebSocket URL> --audit recordings/audit.jsonl --seconds 600`

Take the WebSocket URL from the risk bot's config (`riskbot` reads it into `StreamConfig::ws_url`). Expected:
`undecodable` is 0, and `recordings/audit.jsonl` has rows. Save the printed totals, the gap counts, and
`jq -r '.silent[]' recordings/audit.jsonl | sort | uniq -c` into `docs/audit/2026-11-plan1-tail.md`. Those three
results are the input to Plan 2, and they answer two of the spec's open items: whether shreds on the public endpoint
carry storage changes for the RISEx contracts, and how often gaps occur.

- [ ] **Step 6: Commit**

```bash
git add -A && git commit -m "feat(indexer): tail command with per-shred audit rows"
```

---

## Out of this plan

The state reducer, undo journal, seal check, snapshots, bootstrap, views, metrics export, and the field-level audit.
`recordings/` is git-ignored; only the one fixture block is committed.
