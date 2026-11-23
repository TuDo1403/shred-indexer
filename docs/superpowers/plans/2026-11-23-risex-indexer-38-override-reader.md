# The Import Reads Storage Through an `eth_call` Override: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `risex-audit bootstrap` and `shred-indexer run --import` read the chain's storage through `eth_call` with a code override, 50,000 slots a call and 16 calls at a time, in place of 100-slot `eth_getStorageAt` batches: about 115 s becomes about 20 s, with the same snapshot.

**Architecture:** `RpcStorage`, the one `Storage` implementation the importer reads the network through, gains a second route. The route sends a 26-byte reader (a loop of `SLOAD` and `MSTORE`) as the code of the contract being read, with the slots as calldata, and gets the words back as the return data. `import_state` and the `Storage` trait do not change. The route is the default; a node that rejects it (an error answer, not a lost connection) first gets smaller calls and then the old batches, and a node that answers wrongly is a hard error, caught by comparing a few words against `eth_getStorageAt`.

**Tech Stack:** Rust 1.96, `alloy` (`RootProvider::client().request`), `serde_json` (already a workspace dependency, new to this crate), `tokio`. No new package in `Cargo.lock`.

**Spec:** none. The decisions are in conversation of 2026-11-23, and the probes behind them are in the "Measured" section below.

## Measured (archive node, 2026-11-23, probes in the session's scratchpad `exp/`)

- The HTTP route is at its ceiling: 32 batches in flight gave 127 batches/s, 64 gave 150, and 128 and 256 gave less with 8 to 12 s tails. The import itself ran at about 295 requests/s (29,000 slots/s) and took 115 s for 33,938 requests (3.4 million slots).
- The override works: an `eth_call` with `stateOverride {<address>: {code: <reader>}}` returned the same words as `eth_getStorageAt` on real slots (`s_currentUserId` = 0x63ac), on the archive node. The public endpoint accepted an override of empty code; it was not tried with the reader or at size.
- One call of 50,000 slots took 1.8 s; 100,000 slots was refused (the request body). Calls in parallel: 1 gave 36,000 slots/s, 4 gave 106,000, 8 gave 203,000, 16 gave 263,000.
- At 263,000 slots/s, 3.4 million slots take about 13 s. The dependent rounds of the book import (about 20 at 0.2 to 0.6 s) bring it to about 20 s. Not measured as a whole.

## Decisions

1. **The route is a mode of `RpcStorage`, chosen by `Route`**: `Route::Override` (the default, with fallback) or `Route::Batches` (forced: today's route, kept to compare against and for a node that has no override). `Patient` passes it through; `bootstrap` gets `--http-batches` to force it.
2. **Chunks of 50,000 slots, 16 calls in flight.** A call of 50,000 cold reads costs about 105 million gas, which a node may cap. An error answer to a call halves the chunk size for the rest of the run, down to 1,000; an error answer at 1,000 turns the route to `Batches` for the rest of the run, with one `WARN`. A lost connection or a timeout is retried as before (`retry`, 60 s per call) and never changes the route.
3. **A wrong answer is never used.** The reply must be exactly 32 bytes a slot. After each call, the first and last slot and up to two slots whose word is not zero are read again with one `eth_getStorageAt` request and must equal. A mismatch fails the import, naming the contract, the slot and both words. (A node that ignores the override runs the real contract on the slots as calldata: it reverts, which is an error answer, or answers with words that this check does not forgive.)
4. **Where it lives:** `crates/risex-import/src/reader.rs` (the reader's bytes, the codec, the route), because `import.rs` is 708 lines of the 800 allowed. `import.rs` gains the `Route` field and one branch in `RpcStorage::words`.

## Global Constraints

- `Storage` and `import_state` are not changed. The snapshot of the new route equals the HTTP route's in every compared field: `risex-audit diff-snapshots` shows **0** differences (Task 4).
- No network in any test: the tests run a fake node on `127.0.0.1` that answers `eth_call` by running the reader's bytes in a small EVM written in the test, and `eth_getStorageAt` from a map.
- `risex-import` gains one dependency, `serde_json.workspace = true`, already in `Cargo.lock`. `cargo machete` and `cargo deny` run in CI and are not installed here; check use by hand.
- No file over 800 lines (`scripts/check-file-length.sh`); every public item documented (the doc build has warnings as errors); `cargo clippy --workspace --all-targets -- -D warnings` clean.
- Commits: Conventional Commits, first line at most 100 characters, no attribution lines, new commits only, no history rewriting, never `.serena/`. A commit that raises `scripts/check-loc.sh` carries `Lines-Added: <n> <reason>`. If the signing agent fails, `git -c commit.gpgsign=false commit` (the repo's earlier plans say unsigned). No push, merge or pull request without the owner.
- Out of scope, decided: reading fewer slots (the position scan stays whole: only events could say which pairs hold a position, and an import built from events would inherit their bugs), computing the mapping slots in the EVM, `eth_getStorageAt` batches larger than 100, and the dependent rounds of the book import.

## Review Focus

1. **A node that ignores the override** and answers wrong words of the right length: the spot check must fail the import. Test: `a_node_that_ignores_the_override_fails_the_spot_check` (Task 2).
2. **A node that caps gas or body size:** the chunk shrinks until it is accepted, and the words are all there and in order. A node that rejects every call falls back to batches with the same words. Tests: `a_gas_cap_shrinks_the_chunk_and_the_words_are_complete`, `a_node_that_rejects_the_override_falls_back_to_batches` (Task 2).
3. **A reply of the wrong length:** an error naming the slots asked and the bytes got, not a short list of words. Test: `a_reply_of_the_wrong_length_is_an_error` (Task 2).
4. **A node that never answers an `eth_call`:** the call times out and is retried, and the read fails instead of hanging. Test: `a_node_that_never_answers_an_override_call_fails_the_read` (Task 2).
5. **Calls that finish out of order:** the words come back in slot order. Test: `calls_that_finish_out_of_order_keep_the_slot_order` (Task 2, the fake node delays the first chunk).

---

### Task 1: The reader's bytes and the codec

**Files:**
- Create: `crates/risex-import/src/reader.rs`, `crates/risex-import/tests/mini_evm/mod.rs` (a test helper), `crates/risex-import/tests/reader_code.rs`.
- Modify: `crates/risex-import/src/lib.rs` (`pub mod reader;`).

**Interfaces (produced):**
```rust
// reader.rs
/// The reader: for each 32-byte word of calldata, `SLOAD` it and return all the results (assembly in the doc).
pub const READER_CODE: [u8; 26];      // 6000 5b 80361115 601557 8035548152 602001 600256 5b 366000f3
pub const OVERRIDE_CHUNK: usize = 50_000;
pub const OVERRIDE_FLOOR: usize = 1_000;
pub const OVERRIDE_CONCURRENT: usize = 16;
pub fn encode_slots(slots: &[U256]) -> Vec<u8>;                              // 32 bytes each, big-endian
pub fn decode_words(bytes: &[u8], expected: usize) -> eyre::Result<Vec<U256>>; // Err unless bytes.len() == 32 * expected
// tests/mini_evm/mod.rs
pub fn run(code: &[u8], calldata: &[u8], storage: &BTreeMap<U256, U256>) -> Vec<u8>; // the 14 opcodes of the reader, panics on any other
```

- [ ] **Step 1: Write the failing tests** in `tests/reader_code.rs`, with `mini_evm::run` as the oracle for the bytes: `empty_calldata_returns_nothing` (`run(&READER_CODE, &[], &map)` is empty); `one_slot_returns_its_word`; `three_slots_return_their_words_in_order_and_zero_for_a_missing_one` (words `[0x63ac, 0, u256::MAX]`); `encode_then_run_then_decode_is_the_identity_on_5000_slots` (the slots are spread, with values for every 7th); `decode_words_refuses_a_wrong_length` (0, 31, 33 and 64 bytes for `expected = 1`: each an error whose text contains `expected 32 bytes, got`).
- [ ] **Step 2: Run them to see them fail** (`cargo nextest run -p risex-import --test reader_code`): they do not compile, `reader` is missing.
- [ ] **Step 3: Implement `reader.rs` and `mini_evm::run`.** The reader's assembly goes in the doc comment, one opcode a line, with the offsets of the two jump targets (2 and 21). `mini_evm::run` interprets `PUSH1, JUMPDEST, DUP1, DUP2, CALLDATASIZE, GT, ISZERO, JUMPI, CALLDATALOAD, SLOAD, MSTORE, ADD, JUMP, RETURN` over a `Vec<U256>` stack and a `Vec<u8>` memory, checks that every `JUMP` and `JUMPI` lands on a `JUMPDEST`, and panics on any other opcode.
- [ ] **Step 4: Run them to see them pass.**
- [ ] **Step 5: Commit** `feat(import): the slot reader's bytes, checked against a small EVM`, with `Lines-Added`.

### Task 2: The override route in `RpcStorage`

**Files:**
- Create: `crates/risex-import/tests/fake_node/mod.rs` (a test helper), `crates/risex-import/tests/override_route.rs`.
- Modify: `crates/risex-import/src/reader.rs` (the route), `crates/risex-import/src/import.rs` (`Route`, the field, one branch in `words`), `crates/risex-import/Cargo.toml` (`serde_json`).

**Interfaces:**
- Consumes: Task 1's `READER_CODE`, `encode_slots`, `decode_words`, the three constants; `retry`; `BATCH_TIMEOUT`.
- Produces:
```rust
// import.rs
/// How `RpcStorage` reads: through an `eth_call` override (falling back to batches) or by batches alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route { Override, Batches }
impl RpcStorage {
    #[must_use] pub const fn with_route(self, route: Route) -> Self;   // default Route::Override
    pub const fn route(&self) -> Route;      // the route in use now: Batches after a fallback
    pub const fn chunk(&self) -> usize;      // slots a call carries now: OVERRIDE_CHUNK, or less after a rejection
}
// reader.rs
pub(crate) enum Answer { Words(Vec<U256>), Rejected(String) }   // Rejected: the node answered with a JSON-RPC error
pub(crate) async fn read_chunk(provider: &RootProvider, contract: Address, block: u64, slots: &[U256]) -> eyre::Result<Answer>;
// tests/fake_node/mod.rs
pub struct FakeNode { pub url: Url, /* counters */ }
pub enum CallMode { Honor, Ignore, Reject, GasCap(usize), Hang, DelayFirst(Duration), ShortReply }
impl FakeNode { pub fn start(storage: BTreeMap<U256, U256>, mode: CallMode) -> Self;
                pub fn calls(&self) -> usize; pub fn batches(&self) -> usize; pub fn max_calls_in_flight(&self) -> usize; }
```

- [ ] **Step 1: Write the fake node** (`tests/fake_node/mod.rs`): a blocking `std::net::TcpListener` on `127.0.0.1:0`, a thread a connection, HTTP/1.1 with keep-alive, a JSON-RPC body that is an object or an array. `eth_getStorageAt` answers from the map (zero for a missing slot). `eth_call` with a `stateOverride` whose `code` is `READER_CODE` runs `mini_evm::run` on the calldata and returns the bytes as hex; a call whose override is absent or other code answers a JSON-RPC error. `CallMode` changes `eth_call`: `Ignore` answers `32 * n` zero bytes whatever the storage, `Reject` answers `{"code": -32602}` always, `GasCap(n)` answers `{"code": -32000, "message": "out of gas"}` for a call of more than `n` slots, `Hang` reads the request and never answers, `DelayFirst(d)` sleeps `d` before answering a call whose first slot is the smallest asked so far. It counts `eth_call` requests, `eth_getStorageAt` batch requests, and the most `eth_call`s open at once.
- [ ] **Step 2: Write the failing tests** in `tests/override_route.rs`, each with `#[tokio::test(flavor = "multi_thread")]` and a storage map where slot `i * 3` holds `i + 1` for `i` below 130,000 (so the words are distinct, and a third of the slots hold a word):
  - `the_override_route_reads_every_slot_in_order`: 130,000 slots asked at once with `Honor`; the words equal the map's; `calls()` is 3 (50,000, 50,000, 30,000); `max_calls_in_flight()` is at most 16; `route()` is `Override`.
  - `calls_that_finish_out_of_order_keep_the_slot_order`: the same with `DelayFirst(300 ms)`; the words are still equal to the map's.
  - `a_gas_cap_shrinks_the_chunk_and_the_words_are_complete`: `GasCap(12_000)` and 60,000 slots; the words equal the map's; `chunk()` is 6,250 afterwards (50,000 halved three times); `route()` is `Override`.
  - `a_node_that_rejects_the_override_falls_back_to_batches`: `Reject`; 5,000 slots; the words equal the map's; `route()` is `Batches`; `batches()` is 50; a second `words` call sends no `eth_call`.
  - `batches_alone_never_send_an_eth_call`: `with_route(Route::Batches)`; `calls()` is 0.
  - `a_node_that_ignores_the_override_fails_the_spot_check`: `Ignore`, and slot 0 holds 1; the error text contains `disagrees with eth_getStorageAt` and the slot.
  - `a_reply_of_the_wrong_length_is_an_error`: `ShortReply` (the node answers one word too few); `words` of 100 slots is an error whose text contains `expected 32 bytes, got`, and `route()` is still `Override` (a wrong answer is not a rejection).
  - `a_node_that_never_answers_an_override_call_fails_the_read`: `Hang`, `with_batch_timeout(200 ms)`; the read returns an error containing `no answer within` in under 30 s.
- [ ] **Step 3: Run them to see them fail** (`cargo nextest run -p risex-import --test override_route`): they do not compile, `Route` is missing.
- [ ] **Step 4: Implement** `read_chunk` (one `eth_call` with the three parameters `{to, data}`, the block as hex, and `{contract: {code}}`; a JSON-RPC error response is `Answer::Rejected(message)`, any other error is `Err`); the spot check (one JSON-RPC batch of `eth_getStorageAt` for the first slot, the last slot and up to two slots whose word is not zero, each compared; a mismatch is `Err`); and `RpcStorage::words` for `Route::Override`: slots in chunks of `self.chunk`, `retry` and `tokio::time::timeout(self.batch_timeout, ..)` around each, `buffered(OVERRIDE_CONCURRENT)` to keep the order; on a `Rejected` anywhere, halve `self.chunk` (not below `OVERRIDE_FLOOR`) and redo the whole call, and at the floor set the route to `Batches`, log one `warn!` with the node's message, and redo the call by batches. `self.requests` counts every HTTP request, the spot checks too. Log one `info!` at the first call that names the route and the chunk.
- [ ] **Step 5: Run them to see them pass,** then `cargo nextest run -p risex-import` (the existing `rpc_timeout` and `relayers` tests included).
- [ ] **Step 6: Commit** `feat(import): read storage through an eth_call override, with fallback to batches`, with `Lines-Added`.

### Task 3: Wire it in, and the documents

**Files:**
- Modify: `crates/risex-import/src/state.rs` (`Patient::with_route`), `bin/risex-audit/src/bootstrap.rs` (`--http-batches`), `crates/risex-import/DESIGN.md`, `bin/risex-audit/DESIGN.md`, `bin/risex-indexer/DESIGN.md` (the import section and the failure table), `docs/audit/2026-11-bootstrap-shadow.md` is not edited (it is a record).
- Test: `bin/risex-audit/tests/bootstrap.rs` is unchanged; add `crates/risex-import/tests/patient.rs`.

**Interfaces:**
- Consumes: Task 2's `Route`.
- Produces: `impl Patient { #[must_use] pub const fn with_route(self, route: Route) -> Self }`; `BootstrapArgs.http_batches: bool` (`--http-batches`, "read storage by `eth_getStorageAt` batches only: the route before the override, to compare against").

- [ ] **Step 1: Write the failing test** `patient_with_the_batch_route_never_sends_an_eth_call` in `tests/patient.rs`: a `FakeNode` in `Honor` mode, `Patient::new(node.url, 1).with_route(Route::Batches)`, `words` of 250 slots: the words equal the map's, `calls()` is 0, and `requests()` is 3. And `patient_by_default_uses_the_override`: the same without `with_route`: `calls()` is 1 and `batches()` is 1 (the spot check).
- [ ] **Step 2: Run it to see it fail;** **Step 3: implement** `Patient::with_route` and `--http-batches` (`bootstrap::run` builds `Patient::new(..)` and applies `.with_route(Route::Batches)` when the flag is given); **Step 4: run it to see it pass.**
- [ ] **Step 5: Documents:** `risex-import/DESIGN.md` (the route, the three decisions on chunks, fallback and the spot check, the 26 bytes with their assembly, the new limits: needs `eth_call` state overrides and about 105 million gas a 50,000-slot call, or the fallback), the audit's command table row for `bootstrap --http-batches`, and `risex-indexer/DESIGN.md`'s import paragraph (the time, and that `--rpc` need not be an archive node only if it serves overrides and the block's state).
- [ ] **Step 6: The whole suite and the gates:** `cargo nextest run --workspace`, clippy, `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace`, `scripts/check-file-length.sh`, `scripts/check-commits.sh origin/main..HEAD`.
- [ ] **Step 7: Commit** `feat(import): bootstrap --http-batches, and the override route in the documents`, with `Lines-Added`.

### Task 4: Live proof and write-up

Archive node `https://archive.rpc.risechain.com`, release build of this branch, every output in a scratch directory.

- [ ] **Step 1: Time both routes at one block** `B` (the node's newest, minus 20): `risex-audit bootstrap … --block B --http-batches --out http.snap` and the same without the flag, `--out override.snap`. Record seconds, requests, and whether the log says it fell back or shrank the chunk.
- [ ] **Step 2: `risex-audit diff-snapshots override.snap http.snap --out diff.jsonl`:** expect exit 0 and `different: {}`.
- [ ] **Step 3: `--import` from an empty directory with the new route:** `shred-indexer run --import --on-error continue --log … --seconds 120 …` as in `docs/audit/2026-11-start-from-scratch.md`; record the time to `running from the snapshot` and to `caught up`.
- [ ] **Step 4: The public endpoint:** the same `bootstrap` with `--rpc https://rpc.risechain.com` (no `--http-batches`); record what it did (accepted, shrank, or fell back) and the time.
- [ ] **Step 5: Write `docs/audit/2026-11-override-reader.md`:** the commands, the table of both routes (seconds, requests, slots a second), the diff, the endpoint results, the figures that did not hold against the estimate of about 20 s, and what was not measured.
- [ ] **Step 6: Commit** `docs(audit): the import through an eth_call override, timed and compared`.

## Expected gain

About 115 s becomes about 20 s on the archive node (13 s of reads at 263,000 slots/s, about 7 s of dependent rounds): the figures of the probes, not of the import. The HTTP route stays as the fallback and as the thing the new route is compared with.
