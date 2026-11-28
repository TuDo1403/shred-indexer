# Requests from c-ingest (`rise-source`, `rise-order`), rounds 1 and 2

1. **`bin/risex-audit/src/shreds/checking.rs:513` (`words_of`, and the uses of `Shred::state_changes` at ~424, 428, 516)**:
   read the frames as `ShredRaw` and decode the words with the function the live path uses
   (`RawStorage::words`, or its single-pass `&str` successor, request 2). Why: it is the only user of
   `Shred::state_changes` and `AccountChange` outside the crate, so the audit does not test the decoder the live run
   uses, and the two keep a second decoder, a third copy of the header fields (`ShredNoState`) and the
   `state_changes.clear()` in `on_text` alive. Finding I4. Once this lands, c-ingest deletes `Shred::state_changes`,
   `ShredNoState` and makes `AccountChange` private. (`StateChanges::Parsed` has no user: the audit calls
   `Shred::deserialize` itself; it went in round 2.)
2. **`crates/risex/risex-dapp/src/exact.rs:46-60` (`shred_words`) and `:149`**: call one function that takes the
   shred's `&str` and the contracts and returns their words in one scan (c-ingest adds it with request 1's change);
   `RawStorage::new` there copies the text again just to call `words`, which scans the whole text once per contract.
   Finding M6 (also `StreamItem` then carries the `Arc<str>`).
   **Done** (`45c6071a`, `b423a2c7`): `rise_source::shred::words_of(text, [contracts])` reads the text once for all of them, and
   `shred_words` takes the borrowed `&str` (`at_shred_end` no longer copies it). Over the 200 recorded shreds of `benches/frames`, a
   throwaway bench gave 787 to 926 µs (copy and two scans) against 509 to 536 µs (one scan) for all 200, about 2.6 µs against 3.9 µs
   to 4.6 µs per shred (`p2-wave-b7-report.md`).
3. **`crates/dev/risex-gate/src/lib.rs:625-628` (`parse_frames`)**: follow the frame type when `ShredNoState` goes
   (`ShredRaw`, with `Skip` dropping the borrowed slice). Finding I4.
4. **`docs/benchmarking.md` §1**: `shred_parse` measures four ways, not three; the `rise-order orderer` row goes (the
   bench was removed, the gate case `orderer` runs the same loop); add `rise-source envelope` (`parse_envelope` over
   `fixtures/26708390.json`: 651 allocations and 124 µs, from 8,331 and 337 µs). Findings I5, I7.
5. **If M11 is taken** (catch-up deep-clones every transaction in `on_sealed`, measured first): consumers of
   `Block.txs` (`rise-log`, `rise-engine`, `risex-dapp`, tests) take `Arc<TxLogs>`.

Edits made outside the group because the workspace did not compile without them (mechanical, no behaviour):
`crates/dev/risex-testkit/src/lib.rs` and `bin/risex-indexer/tests/trust_model.rs` lose `Tx.to` and `Tx.input` (I2)
and take `starting_tx_index: None, starting_log_index: None` on their `Shred` literals (I3); `Cargo.lock`.

Round 2: `crates/dev/risex-gate/src/lib.rs` imports `Frame` and `ShredNoState` from `rise_source::shred` now that `wire`
is private (N4); one `use` line, no behaviour.

# c-engine round 1b

No entry is addressed to `bin/risex-indexer`, `rise-engine`, `rise-plugin` or the plugins: requests 1 to 4 are for `risex-audit`,
`risex-dapp`, `risex-gate` and `docs/benchmarking.md`; request 5 is conditional on M11, which c-ingest did not take. The edit to
`bin/risex-indexer/tests/trust_model.rs` that c-ingest made to compile is in the tree and is not undone.

# c-verify round 1: what was done with the entries addressed to `risex-audit`, `risex-gate` and `docs/benchmarking.md`

1. **Done for `risex-audit`** (f463cd4): `shreds check` reads the frames as `Frame<ShredRaw>`, the words with `RawStorage::words` and
   the patch's words with `shred_words`. **Not done**: deleting `Shred::state_changes`, `ShredNoState` and the privacy of
   `AccountChange` is c-ingest's, with the literals in the crate's tests and bench and in three other crates; filed as request 1
   of `c-verify.md`.
3. **Not done**: `parse_frames` still reads `Frame<ShredNoState>`; `ShredNoState` exists until request 1 of `c-verify.md` lands, and the case's
   counts move with it (the stream's Skip path then reads `ShredRaw`).
4. **Done** (ab99bb5): `shred_parse` is four ways, the `orderer` bench row is gone, `rise-source envelope` is in the table with its
   figures.

Round 2 of `c-verify`: requests 1 (the deletions) and 3 (`parse_frames`) are done, in 30a0ae0; the bench is three ways now.

# c-reducer round 1: what was done with the entry addressed to `risex-dapp`

2. **Not done**: `rise-source` has no single-scan function yet (`RawStorage::words` is still one scan per contract, and `shred_words` calls it
   for two contracts); `risex-dapp` takes it when c-ingest adds it. `RawStorage::new` is still the copy of the text.
   **Done** by c-ingest (`45c6071a`, `b423a2c7`), see request 2 above.
