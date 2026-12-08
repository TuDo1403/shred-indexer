# Types and proofs: what is now checked by a machine, what it found, and what was not verified

Convergence phase 5 (plan 33, `docs/superpowers/plans/2026-11-19-risex-indexer-33-types-and-proofs.md` at `81f3780c`; spec
`docs/superpowers/specs/2026-11-17-convergence-design.md` at `81f3780c` section 4). Branch cut from `origin/main` plus the plan. Everything below was run
on this machine (macOS, no Valgrind): the instruction half of the gate runs only on Linux in CI and was **not run**.

## 1. Summary

| | |
|---|---|
| Real defects found by a new test, each fixed with its failing input kept | **8**, in 8 commits (section 3; the eighth was found by the final review) |
| Found and not fixed | 3 (section 4): the open file's header has no checksum; one documented divergence is wider than its comment; serde's preallocation cap under a right checksum |
| Register rows moved | 15 of 17 (section 2) |
| Tests | 1,008 to 1,082 (74 added, none removed or changed); suite 105 s to 97.5 s by `nextest`'s own clock, under the 3-minute limit |
| `alloc-count` (`scripts/check-gate.sh`, ten cases) | all `ok`; only `sweep` differs (+0.14 % allocations, +0.06 % bytes; an unstable case with a 6 % slack); the nine others are equal |
| `risex-audit shadow` of head and `origin/main` over `fixtures/replay` (100 blocks, 13,023 transactions) | 0 errors both sides; `diff-snapshots`: **0 different fields** (13,860 balances, 54 books, 405 fees, 2,154 gap entries, 54 markets, 54 oracles, 93,434 positions, 25,100 registry entries) |
| Mainnet monitor equality (`monitor_log`, blocks 27,052,810 to 27,053,310 of a copy of `data/mainnet`, rollbacks every 37 blocks, marks perturbed every 211, batch of 4, the full pass compared after every block) | passes at 1, 2 and 4 shards |
| Source lines (`scripts/check-loc.sh origin/main`) | +193, all stated in the `Lines-Added` trailers (119 + 9 + 4 + 12 + 15 + 2 + 4 + 21 + 7) |

## 2. The register, row by row

Row numbers are the lines 71 to 87 of the spec's table. "Bound" is what the check covers; a model is only as large as its state count.

| Row | Invariant | Now checked by | Bound |
|---|---|---|---|
| 71 | Pending equals sealed once everything is sealed | `crates/risex-order/tests/model.rs`: the real `Orderer` and `Follower` through every interleaving of shreds (delivered, dropped, twice, a changed log, a changed time), gaps and seals | 2 blocks of 2 shreds: 2,265 states, 0.2 s (debug); 3 blocks of 2 shreds, behind `#[ignore]`: 84,497 states, 12.3 s debug, 1.9 s release |
| 72 | A faultless stream never rolls back | the same model, a second model with in-order whole shreds and any time for the seal | 3 blocks of 3 shreds: 245 states |
| 73 | `pending_tip >= next_sealed`; buffers within 64 blocks; pending begins with sealed | `always` properties of the model | as 71; the 64-block window is not reached (a bound of 3 blocks) and is covered by `tests/shreds.rs` only |
| 74 | A copy is of the blocks sent before the request | **assumed, not checked**: `bin/risex-indexer/tests/trust_model.rs` runs over a **stand-in** for the sealed side that answers a copy only when every block sent is applied, so its copy property cannot fail (section 5) | 2 blocks of 1 and of 2 shreds, 3 blocks of 1 shred, five chains (no cause, a cause in block 1 or 2, `Stop` or `Continue`): 1,245 to 22,362 states each, 0.01 to 0.9 s |
| 75 | Not "settled" before the sealed side passed the block | `Trust` (one pure value, `crates/risex-monitor/src/trust.rs`), its property test (2,000 sequences of its six calls with a reference kept beside it) and the same model; **found a defect** (section 3, finding 1) | as 74 |
| 76 | Nothing is published from a stand-in state | `Trust::may_publish`, in the model (a stop that ends the run with a copy unanswered) and the property test; the `bool` the pending side kept is gone | as 74 |
| 77 | The monitor equals the full pass after every flush | `crates/risex-views/tests/monitor_property.rs`: random populations (1 to 3 markets, 1 to 6 accounts, 1, 2 or 4 shards, wake on and off) and histories of mark moves, balance and position changes, flushes, seals, rollbacks, resets, stale reads and settles; ten counters assert every branch was reached | 256 cases, 0.7 s; 20,000, 1.8 s release; a reset that forgets the doubt, tried on purpose, fails it |
| 78 | The wake filter equals the exact recheck | **not in this phase's plan**; `tests/wake.rs` is unchanged (1,500 seeds, 20,000 ignored) | unchanged |
| 79 | A reset shard equals a fresh start, including doubt | the same property (resets with and without a doubt held; a rollback equals a fresh start from the restored state) and `Trust` (a completed rollback with nothing condemned leaves a value equal to a fresh one) | as 77 |
| 80 | A batch is of one block; verdict units match legs | `crates/risex-views/tests/monitor_batch_span.rs`; **no error added, by ruling** (section 6): the plan asked for an error, so no runtime check is new and the owner should confirm | the case, both profiles |
| 81 | Ported Solidity equals the contracts | `crates/risex-state/tests/sol.rs`, module `full_range`: **29 functions** (the commit message of `dac4ff2` says 31, a miscount) in 24 properties against references in 512-bit integers written from the Solidity at `v0.1.30` and Solady 0.1.26: the value where the contract returns one, an error exactly where it reverts, over inputs weighted to 0, 1, the maximum, powers of two, multiples of WAD and the neighbourhoods of 2^64, 2^128, 2^255 and 2^256. No mismatch. A wrong round-up and a wrapping sum, tried on purpose, fail them. `audit/mirror.lock` untouched | 256 cases, 0.4 s with the rest of the file; 20,000, 0.6 s release |
| 82 | Log: torn tail cut, a seal crash loses nothing | `crates/risex-log/tests/damaged.rs`: the open file cut at any length keeps its whole records and takes the next block; a seal crashed after each step (open file only, with the temporary file at every 97th byte and whole, renamed, and done), read by a reader before and by the writer after: each block once | 256 cases, 3 s with the rest of the file; 20,000, 246 s release (every case syncs files) |
| 83 | `decode(encode(x)) = x`; damage is an error | the same file for the record and the sealed segment; `crates/risex-source/tests/damaged.rs` for the envelope and the three readings of a shred frame (they agree); `crates/risex-store/tests/damaged.rs` for the snapshot; `crates/risex-index/tests/damaged.rs` for planted values. **Found six defects** (section 3, findings 2 to 7) | 256 cases each; 20,000 run once, all pass |
| 84 | Index keys sort numerically | `crates/risex-index/tests/damaged.rs`: byte order of every key builder against the order of its parts, with the edges of each part (not `kani`) | 256 cases |
| 85 | Book: every chunk event is the predicted chunk | `crates/risex-state/tests/book_reference.rs`: an eager queue of 184 lines written from `docs/research/2026-11-order-book-queue.md`, compared with the lazy book after every operation (per order open, consumed and unpaid steps; per level depth; per user the projected chunks, the totals with each order's own rounding and the owner index; at each settlement the walk's chunk against the oldest fill). Ten counters assert each branch. The stop condition was not reached | 256 cases, 0.6 s; 20,000, 0.95 s release; a wrong `fully_claimed`, tried on purpose, fails it |
| 86 | Stops durable and in order | **not in this phase's plan** | |
| 87 | A state with a cause counted against it is not called settled | `Trust::condemned` and the model (a cause passed over by `OnError::Continue`: never settled, and the doubt told again after a rollback; the model found the false settled of finding 8; the `Trust` guard itself is held by `tests/trust.rs`, since the model's frozen `cleared` also upholds it) | as 74 |

Not in the plan and not done: newtypes for ids, `kani`, TLA+, `shuttle`, `cargo fuzz`, a model of the sealed side's real code, and the u64 accumulators of
the book (the release overflow checks already panic on them).

## 3. The defects found

Each was found by a new test that failed on the code of `origin/main`, with the failing input kept in a named test or a seed file, and fixed in
its own commit. None has been seen on mainnet data: each needs a value no node produces or a file that damage cannot make (a bit flip fails a
checksum), so the effect is a panic, a reservation or a wrong signal on input outside the protocol, which is what the register rows ask a parser to
refuse. Each commit states `alloc-count`.

1. **`4b7dbea` A doubt was settled at the first failed block while a later failed transaction was unchecked.** `Monitor` kept one marker, the
   block of the first transaction that failed, and the sealed side's checks passing it ended the doubt. Pending runs ahead: with a failure at
   block 10 and another at block 11, the checks passing block 10 told the consumer the state was settled while a failed transaction of block 11
   sat in pending's state. If the sealed side then finds block 11 clean (pending's state differing from the sealed one) the doubt was never told
   again. Found by the model of the split; input (as a `Trust` call sequence, now `a_doubt_is_not_settled_while_a_later_failure_is_unchecked`):
   `failed(10)`, `failed(11)`, `sealed_through(10)` told `Settled`. Fixed: a doubt lasts until the checks pass the newest failed block in it.
   The mainnet replay output was equal byte for byte before and after (no range of it holds two failures a seal apart).
2. **`4f2952f` `LoggedBlock::from_block` panicked for a transaction whose first log index is `u32::MAX`.** It paired the logs with `(first..)`, whose
   next step overflows `u32` even for one log. Input `first = 4294967295`, one log. The index now saturates (a comment states why).
3. **`02fb8fe` A sealed segment's claimed raw length was reserved whole.** `zstd::bulk::decompress(body, raw_len)` reserves `raw_len`: a file with
   a right checksum and `raw_len = 2^34` reserved 17,179,871,777 bytes for a file of 342 bytes, and 2^62 or more aborts the process. The records are
   now read through a streaming decoder limited to `raw_len + 1` bytes into a buffer reserved at the smaller of `raw_len` and 32 times the body
   (mainnet segments are 10.3 to 11.0 times: one allocation). A mainnet segment copy (26,996,811 to 26,997,810) reads 1,000 blocks and 177,684
   transactions after the change; it was not read by the old binary for a byte-for-byte comparison.
4. **`addaa5a` A block numbered `u64::MAX` overflowed three places.** An open file whose record `u64::MAX` is followed by another panicked in
   `scan` (`open.rs:61`) and so in `OpenSegment::open` and `Reader::open`; one holding only that record opened and then panicked at the next
   append (`open.rs:183`); `write_segment` panicked on consecutive blocks ending there; an append of that number was accepted. The record is
   now unencodable, a record or a sealed segment's last block of that number is damage, and `write_segment` uses a checked successor.
5. **`a9504bc` `Reader::blocks(first, u64::MAX)` never ended after an error.** It ended an iterator by setting its position to `u64::MAX`, which
   ends it only when the range's end is below that; on a log that holds 5 to 14 the items were ten blocks, `Err(Gap)` for 15 and then
   `Err(Gap)` for ever, so a caller that collects them never returned. A flag now ends it.
6. **`ed10db6` A receipt whose log index is `u64::MAX` panicked `parse_envelope`; one whose first index fits 32 bits and later ones do not was
   accepted.** `txs_from_receipts` paired logs with `(first..)` (overflow at `u64::MAX`), and checked only the first index against 32 bits where
   the block's readers count up from it. Both are errors now (`logIndex does not fit in u32`).
7. **`5a7de94` Index reads took positions from fixed offsets of keys of any length.** The five reads that walk a table (`pending`, `account_txs`,
   `tx_candidates`, `blocks_with`, `inexact`) panicked on a key shorter than its layout (`keys.rs:25`, `:68` and slices in `store.rs`) and read an
   entry out of the wrong bytes from a key of another length. A test that plants one key of each wrong length under each read's prefix (four
   lengths, three fillers, both directions) had 38 reads panic or read an entry. Each read now checks the length after the prefix test and returns
   `IndexError::Corrupt`.

8. **(final review) A doubt was settled by a step that could already read the sealed side's condemnation.** Under `OnError::Continue`:
   in the seal arm `pending.rs` asked `sealed_through(cleared)` before it read `progress.condemned()`, so a doubt at or below `cleared` was
   settled and `Suspect` followed in the same step; in the rollback arm the sealed side's copy is answered after every block sent is applied,
   so its condemnation was readable when `restore` returned, but `Publisher::rolled_back` told `Settled` and republished verdicts from the
   condemned state, and `Suspect` came only at the next seal (up to a block). Found by the reviewer, not by the model, because the model
   mirrored the same order; the model now has two properties (`settled` is never told by a step that can read the condemnation; a rollback
   answered by a condemned sealed side leaves the consumer suspicious), failing before the change and passing after. Fixed: the condemnation is
   read and told before the settling and before `rolled_back`. The chain that mixes a settle with a condemnation (3 blocks of 1 shred, a cause
   in block 2) moved from the ignored bound into the suite.

## 4. Found and not fixed

- **The open file's header is not checksummed.** A changed byte in its tracked-contract list is read by `Reader` as another contract (the logs
  are attributed to the wrong address) and refused by the writer, which holds the list it expects. A sealed segment's checksum covers its header.
  Closing it needs a change of the file format (a header check) or a cross-check with a sealed segment of the same label, which would reject
  directories the writer accepts: an owner decision. The test pins the writer's refusal (`a_changed_byte_in_the_header_of_the_open_file_is_refused_by_the_writer`);
  the seed that found it is kept in `crates/risex-log/tests/damaged.proptest-regressions`.
- **`skewSize` differs from the contract on a wider set than its comment says.** The comment says an order size above `type(int256).max` is an
  error here; in fact the port errors wherever the result is above 2^255 - 2^127 (for example `buy = 2^255 - 1` with a position of 5 gives 2^255 + 4,
  which the contract returns and the port refuses). Order sizes are below 2^128, so it cannot be reached; the comment was not changed (the test states the bound).
- **A snapshot body damaged under a right checksum reserves up to serde's cautious cap**, a megabyte a container (2.1 MB for a 1,314-byte file at
  the worst case found), not what the damaged length claims. Only a crafted file can do it: a flipped byte fails the checksum.

## 5. The abstraction of the split's model, and what it cannot show

`trust_model.rs` runs the real `Orderer` and the real `Trust` and stands in for `sealed.rs` (`SealedSide::on_block`, `Progress`,
`copy_for_pending`) with: `sent` and `passed` counters; `cleared` (the last block whose checks passed; it stands still after a cause is passed
over), `condemned` (the first cause passed over), `stopped` (the cause the run ended on). A chain either carries a cause in one block or none, and
`stop` says whether a cause ends the run (`OnError::Stop`) or the run goes on (`OnError::Continue`). A copy is answered only once every block sent
before the request is applied, which is what the channel's order gives the real code. The pending side's handling of each item is `pending.rs`'s
`on_item` for the calls that reach `Trust`.

It leaves out: the reducer and its state (a pending transaction fails when the model says so, independently of the chain's cause, which stands for
a pending state that differs from the sealed one and for a cause only the sealed side checks); storage reads, files and snapshots; the channel's
capacity and the hurry; a stop that cannot be recorded; more than one shard; time; the `MAX_AHEAD` window. The copy property is a property of the
channel the model assumes, not one it proves. The model is not a proof of `sealed.rs`: a change there that the abstraction does not mirror is not seen.

## 6. Rulings

- Task 1: `Trace` is copied into `model.rs` and not moved to `tests/common`, so `follower.rs` stays untouched.
- Task 2: `finish_monitor` keeps its `bool` parameter because the existing test passes it; `pending.rs` passes `!monitor.may_publish()`. `Monitor::recover`
  takes the doubt as a parameter so that `rolled_back` republishes without it and tells it after, as before. `Trust::condemned` also blocks
  the settling of an earlier doubt, which the old code did not (the corner needs a failure at B1 and a cause at B2 > B1 with the checks in
  between).
- Task 3: a pending failure and a sealed-side cause are independent in the model; the coverage properties are per chain (a cause in the first
  block keeps the checks from advancing, so nothing settles there).
- Task 5: no mismatch; `skewSize` left as documented (section 4).
- Task 7: `from_block` saturates and does not return a `Result` (its callers include existing tests); the reservation ratio of 32 and the
  refusal of `u64::MAX` are stated at their sites.
- Task 8: none of the five sums is reachable (a test drives each to the largest values the reducer accepts); the code is unchanged and the bounds
  are held by `crates/risex-state/tests/wrap_bounds.rs`. The profit bound is 2^200, not 2^128: a first attempt at 2^128 found a profit of 3.57e38
  (funding `i128::MIN`, a sell of `u64::MAX`), a magnitude the funding owed (below 2^196) allows; two profits are still far from 2^255.
- Task 9: no error is added for the third `debug_assert`. Unlike the other two of phase 1, release does not publish the wrong thing: a batch of
  two blocks is published whole at the next flush and tagged with the later block, so a rollback after the seal of the earlier one still
  publishes everything (a republish that was not needed, never one missed). A returned error would change the signature of `Publisher::note_tx`
  and an existing test helper, for a state `Monitor::before_tx` already prevents. The cost if wrong: a caller that forgets to flush at a change
  of block is not told.
- The model and property tests keep to the suite budget by running the larger bounds behind `#[ignore]` (the models) or by `PROPTEST_CASES`.

## 7. What was not verified

- The instruction half of the speed gate (Linux, Valgrind). CI is the judge.
- `typos`, `cargo machete` and `cargo deny` are not installed here. By hand: the one new package family (`stateright` and eight small crates, all MIT or
  Apache-2.0) is allowed by `deny.toml`'s list; every `proptest` and `stateright` entry is used by a test; the advisory database was not consulted.
- A mainnet segment read by the old and the new binary compared byte for byte (finding 3); the segment reads, as above.
- `bin/risex-indexer/src/pending.rs` with a real channel and a real sealed side: only `trust_model.rs`'s abstraction and the existing tests.
- Compaction of a level at 32,768 entries, a book seeded from storage, and both sides at one tick are not in the book reference.
- The shred stream's `Feed::on_text` itself: its three readings are tested through the public wire types it calls; its private functions are not
  reached from outside the crate.
- No model checks more than 3 blocks of 2 shreds (orderer) or 3 blocks of 1 shred and 2 of 2 (split).
- Rows 78 and 86.

## 8. Reproducing

```bash
cargo nextest run --workspace                                   # 1,082 tests
cargo test --release -p risex-order --test model -- --ignored   # 3 blocks of 2 shreds
cargo test --release -p risex-indexer --test trust_model -- --ignored
PROPTEST_CASES=20000 cargo test --release -p risex-state --test sol --test wrap_bounds
cargo test --release -p risex-state --test book_reference -- --ignored   # 20,000 cases
cargo test --release -p risex-views --test monitor_property -- --ignored   # 20,000 cases
PROPTEST_CASES=20000 cargo test --release -p risex-log --test damaged   # 4 minutes
RISEX_MONITOR_LOG=<copy of data/mainnet> RISEX_MONITOR_FROM=27052810 RISEX_MONITOR_TO=27053310 RISEX_MONITOR_ROLLBACKS=37 \
  RISEX_MONITOR_PERTURB=211 RISEX_MONITOR_SHARDS=<1|2|4> RISEX_MONITOR_BATCH=4 \
  cargo test --release -p risex-indexer --test monitor_log -- --ignored
```
