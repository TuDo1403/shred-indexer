# rise-log: design

The append-only event log: for every sealed block, the logs of the tracked contracts as the chain gave them,
in an open segment synced per block and in immutable zstd segments. It owns the byte format (documented in
`record.rs`, `segment.rs` and `open.rs`), the writer thread and the reader. It decodes no event, holds nothing of
the pending state, fetches no block and does not fill its own gaps (the backfill does). `LogHandle::push` does no
I/O: it clones an `Arc<Block>` and `try_send`s on a bounded queue; the conversion, every write, sync and the
compression happen on one OS thread, `event-log`. `Reader`, `OpenSegment` and `write_segment` run on the caller's.

## Files

| File | Responsibility |
|---|---|
| `src/lib.rs` | The directory layout (`open.rxl`, `segments/<first>-<last>.rxl`), exports, `LogError`, `lock` (the directory's `LOCK`, the one way it is taken), `is_log` (whether the writer has opened a log, a disk error an error) and `require_log` (it, and the refusal of a directory that is no log) |
| `src/record.rs` | `LoggedBlock`, `LoggedTx`, `LoggedLog`; `from_block` and `to_block`; `encode`, `decode` over a bounds-checked cursor |
| `src/segment.rs` | `Meta` and the header; the sealed file (`write_sealed`, `read_head`, `read_sealed`); names: `sealed_path`, and a sealed file is listed only under its name |
| `src/misnamed.rs` | `Misnamed` (a file of a log directory that reads as a range under another name: not read) and `warn_misnamed`, whose memo of what it said is process-wide state; every `Reader` listing calls it |
| `src/open.rs` | The open segment: `scan`, `frame_at` (a record's frame, read without the record), `OpenSegment::{open, append, seal}`; `write_segment`; the shared `compress` |
| `src/writer.rs` | `WriterConfig`, `LogHandle`, `LogStats`, `spawn`, and the `Appender` that skips, rolls and counts |
| `src/reader.rs`, `src/reader/blocks.rs` | `Reader` (listing, `refresh`, coverage, labels), `sealed_names` (the ranges from file names alone, cheap to call often); `blocks.rs`: the `Blocks` iterator |

## Invariants

- **A block is on disk when `append` returns** (`write_all`, `sync_data`). The open segment's blocks are consecutive
  (`OutOfOrder`; a whole record breaking the sequence is `Damaged`).
- **A crash leaves at most the last record torn**: reopening keeps every whole record and cuts the tail. A record
  that is not whole with a whole one after it is `DamagedOpen`, and nothing is cut (synced blocks follow it).
- **A sealed segment appears under its final name only complete and synced (`rise_store::write_atomic`), and is
  never modified.** A seal stopped after the rename and before the removal loses nothing: `open` finds the file.
- **Damaged bytes are an error naming the file, never shorter or empty data**; decode pre-allocation is bounded by the
  bytes left, so a damaged count cannot reserve memory. `Blocks` ends after an error rather than skip a block.
- **`push` never blocks**; a block the log already holds is not written twice; overlapping sealed segments yield
  each block once; `write_segment` and `seal` write identical bytes (they share `compress`).
- **Readers never write**: the open segment is not repaired by a reader. They list it by its frames and hash only its last record. A
  damaged length or number in a middle record is an error at listing; only a torn last one is a tail. `Blocks` reads the open file the
  same way: a record before the first block asked for is passed by its frame, not read or hashed (a changed one does not fail a read of
  the records after it), and a record it returns is hashed and numbered. `refresh` reuses the heads it has; `open_lenient` and
  `refresh_lenient` name damaged sealed heads, for the backfill alone.

## Decisions and limits

- **Logs are stored raw, nothing decoded**: logs today's ABI cannot decode are stored all the same (`docs/audit/2026-11-backfill.md`,
  section 8). A block with no tracked log is stored too, so coverage has no hole and its hash and timestamp are kept.
- **The caller never waits**: a full queue or a stopped writer leaves a gap, which the backfill fills. No back-pressure from the log: no
  disk call, no compression and no blocking send on the loop. The writer is an OS thread, not a runtime worker, because it syncs to disk.
- **zstd level 9**: the highest of five measured levels whose seal of 1,000 blocks takes under 2 s on one core
  (`docs/audit/2026-11-event-log.md`, section 1); 15 and 19 were measured and not taken.
- **The log's end is read from file names at start-up, not contents**, so one rotted old segment does not stop the
  indexer and start-up does not grow with the number of segments. Every block at or below the end is skipped, also
  one in an older gap. A block that does not continue the open file rolls it, though it continues the log (a backfill
  wrote above it). A block the format cannot hold is left out and the next one is a gap.
- Without a recorded reason: keccak256 as the checksum (four bytes a record); the contract as a `u8` index; the default segment size and queue length (`DEFAULT_SEGMENT_BLOCKS`, `DEFAULT_QUEUE_BLOCKS`), which are choices, not measurements.
- Format limits (`Meta::check`, `encode`): 256 tracked contracts, a 255-byte label, 65,535 logs a transaction.
- **One zstd frame per segment**: reading any block decompresses the whole segment, 75 to 80 ms
  (`docs/audit/2026-11-state-engine.md`, section 2). The open segment is not compressed: 132 to 177 KB a block.
- A changed contracts label or tracked list needs its own directory or the stale `open.rxl` removed by hand
  (`LogError::Meta`); the open file's header has no checksum of its own (`docs/audit/2026-11-types-and-proofs.md`, section 4).
- **Proven**: a reader in another process while a stand-in writer, `proof replay`, makes the same `OpenSegment::append` and `seal` calls (`docs/audit/2026-11-account-history.md`, section 7). **Not proven**: the live writer, `serve`'s `event-log` thread, beside such a reader; a disk stall (`finish` would hold the exit); a cold first listing of 19,000 segments (warm `refresh`: 9 ms).
- Tests: `tests/*.rs` (damaged: no panic, a bounded reservation, the open file cut at every length, a seal crashed
  after every step); `docs/audit/2026-11-event-log.md`, `2026-11-backfill.md`, sections 4 and 5 (replay; backfill).
