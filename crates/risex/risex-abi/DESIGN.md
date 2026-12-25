# risex-abi: design

Turns one EVM log (topics and data) into a typed event of the RISEx contracts, of the Stork oracle or of
an ERC-20 `Transfer`, or into an error that says why it could not. It holds no state, reads no file at run
time and interprets no event: what an event means is `risex-state`'s concern. Pure: no I/O, no clock.

## Files

| File | Responsibility |
|---|---|
| `src/lib.rs` | The generated bindings, the hand-written `ValueUpdate` (Stork) and `Transfer` (ERC-20), `Event`, `DecodeError`, `decode`, `decode_raw`, `event_name`, `abi_event` |
| `abi/risex_events.json` | The ABI the bindings are generated from: one entry per distinct event signature. Rebuilt by `scripts/sync-abi.sh`, never by hand |
| `abi/SOURCE` | The commit of the contracts repository the JSON was built from |
| `tests/abi_event.rs` | `abi_event` and `event_name` agree for every event of the JSON and for the two written by hand |
| `tests/decode.rs` | One recorded mainnet block decodes in full with fixed counts per event; the error cases; no panic on cut input |
| `benches/decode.rs` | `decode/fixture_block` |

## Invariants

- **A log never panics the decoder.** Truncated data and a missing indexed topic are `Malformed`.
- **"Unknown event" and "known event, bad payload" are distinct.** The name table is checked before the
  generated decoder runs, so the split does not depend on what that decoder returns for an unmatched
  selector.
- **The name table and the bindings describe the same events.** Both come from the one embedded JSON; a
  parse failure of it is a build defect and panics on first use.
- **One entry per signature, and no two entries with one topic0.** `scripts/sync-abi.sh` keys entries by
  signature plus indexed flags and fails when one signature has different indexed flags.

## Decisions and limits

- **Bindings are generated, not written by hand.** The JSON is the union of every event the contracts
  repository declares under `src/` and every event the file already held: a later release that drops an event
  leaves its logs in older blocks. The script keeps test and mock events out. Only Stork's `ValueUpdate`
  (a third-party oracle whose feeds the mark price depends on) and `Transfer` (no contract of the
  repository declares it; a collateral token's transfers to and from the collateral manager are the TVL the
  limit keeper reads) are declared by hand.
- **The emitter is not checked here.** The same topic0 from an unrelated contract decodes as well; whether
  the address is trusted is the caller's check, made with `risex-config`'s `Emitters`.
- **`Transfer` is tried only in the shape of an ERC-20's** (three topics, one data word). An ERC-721's is
  `UnknownTopic`, which allocates nothing. So `event_name` can name a `Transfer` that `decode` refuses.
- **`Event` is not boxed.** The large variant is the common one; a box would cost an allocation per event
  on the hot path to save stack on the rare Stork-only case.
- **`decode_raw` exists beside `decode`** so a caller holding a log in another form (a shred's wire log, a
  logged record) does not copy it into a `Log` first.
- **The topic0 tables hash with `foldhash`**, through the `HashMap` and `HashSet` aliases this crate exports (`risex-state`
  re-exports them and `risex-views` takes them from there, so the gate's `gate_fixed_hash` switch is in one place for the
  RISEx crates; `foldhash` is already in the tree through `alloy`): `decode/fixture_block`
  went from 8.2 to 6.8 µs (`docs/audit/2026-11-refactor.md`, fix 5.3a). The seed is random in production and
  fixed under `--cfg gate_fixed_hash`, so the gate counts the same instructions on every run.
- **One ABI, one contracts commit.** An event a later version adds is `UnknownTopic` until the script is
  run again; for a contract of ours that is how an upgrade shows, and by default it stops a run
  (`docs/architecture.md`). Blocks from before v0.1.30 are read only in part: in blocks 9,000,000 to
  9,000,999, 27.1 % of the tracked logs have a topic0 this ABI does not know
  (`docs/audit/2026-11-backfill.md`).
- **Events outside `src/` are not included** unless their artifact is named in the script's `EXTRA` list,
  which is empty.
