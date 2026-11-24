# risex-log: design

`risex-log` is the append-only event log: for every sealed block it keeps the logs of the tracked contracts,
as the chain gave them, in an open segment that is synced per block and in immutable compressed segments. It
owns the byte format, the writer thread, and the reader. It deliberately does not decode an event
(`src/lib.rs` header), does not hold anything of the pending state (plan 15, Global Constraints), does not
fetch blocks, and does not fill its own gaps: that is the backfill in `bin/risex-indexer/src/backfill.rs`.
The system around it is described in [`docs/architecture.md`](../../../docs/architecture.md), section 6.

## Boundaries

- **Depends on** (`Cargo.toml`): `risex-source` for the `Block` and `TxLogs` shapes, `alloy` primitives
  (`Address`, `B256`, `keccak256`), `zstd`, `serde` (for `LogStats`), `thiserror`, `tracing`.
- **Used by**: `bin/risex-indexer` (`main.rs` starts the writer with `spawn`, `sealed.rs` calls
  `LogHandle::push`, `run.rs` calls `finish`, `backfill.rs` calls `write_segment` and `Reader`);
  `bin/risex-audit` (`log.rs`, `shadow.rs`, `history.rs`, `index.rs`); `risex-history` and `risex-index`,
  which read through `Reader`.
- **I/O and threads**: `LogHandle::push` does no I/O; it clones an `Arc<Block>` and calls `try_send` on a
  bounded `std::sync::mpsc` queue. The conversion (`LoggedBlock::from_block`), every write, sync and the
  compression happen on one OS thread named `event-log` (`src/writer.rs`, `start` and `drain`). `Reader`,
  `OpenSegment` and `write_segment` are synchronous and run on the caller's thread.

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | The directory layout (module header), the public exports, `LogError`. |
| `src/record.rs` | `LoggedBlock`, `LoggedTx`, `LoggedLog`; `from_block` / `to_block`; the record's bytes (`encode`, `decode`); the bounds-checked cursor `Src`. |
| `src/segment.rs` | `Meta` and the segment header; the sealed segment file (`write_sealed`, `read_head`, `read_sealed`); file names; `sync_dir`. |
| `src/open.rs` | The open segment `open.rxl`: `scan`, `OpenSegment::{open, append, seal}`; `write_segment`; the shared `compress`. |
| `src/writer.rs` | The writer thread: `WriterConfig`, `LogHandle`, `LogStats`, `spawn`, and the `Appender` that skips, rolls and counts. |
| `src/reader.rs` | `Reader` (listing, coverage, labels) and the `Blocks` iterator. |

## Key types and functions

- `LoggedBlock::from_block(&Block, tracked)` keeps only logs whose address is in `tracked` and only
  transactions that have one. A block left with no transaction is still a block, so coverage has no hole.
- `LoggedBlock::to_block()` gives the reducer's input; `first_log_index` is the chain index of the first
  stored log.
- `encode` appends one record and leaves the buffer as it was on error. `decode` reads exactly one record; a
  record cut short or followed by extra bytes is `LogError::Damaged`, never a shorter block.
- `OpenSegment::open` keeps whole records, cuts a torn tail, and refuses a file written for another `Meta`.
  `append` requires `last + 1` and returns after `sync_data`. `seal` writes the sealed segment and removes
  the open file.
- `write_segment(dir, meta, blocks, level)` writes consecutive blocks as one sealed segment with the same
  bytes `seal` would write; nothing is written if they are not consecutive.
- `spawn(WriterConfig) -> LogHandle`. `push` never blocks and returns `false` when the block was not taken.
  `stats` returns `LogStats`; `finish` closes the queue and joins the thread.
- `Reader::open` lists segments from their heads. `coverage`, `coverage_of(label)`, `coverage_except(label)`
  give merged inclusive ranges; `sealed` gives unmerged sealed ranges; `label_at(block)` the contracts label;
  `blocks(from, to)` yields each block once, in order, and ends after the first error.
- `DEFAULT_LEVEL = 9`.

## How it works

### On-disk layout

```
<dir>/open.rxl                          the open segment
<dir>/segments/<first>-<last>.rxl       a sealed segment (decimal block numbers)
<dir>/segments/<first>-<last>.rxl.tmp   exists only while a sealed segment is being written
```

All integers are little-endian (`src/record.rs`, `src/segment.rs`, `src/open.rs` headers).

**Segment header**: magic (`RXLO` open, `RXLS` sealed), `format u16 = 1`, `chain_id u64`, `contracts` as a
`u8` length and that many bytes, `tracked` as a `u16` count and `[20]` each.

**Block record**: `number u64`, `hash [32]`, `timestamp u64`, `txs u32`; per transaction `tx_index u32`,
`tx_hash [32]`, `from [20]`, `logs u16`; per log `log_index u32`, `address u8` (the index of the contract in
the header's tracked list), `topics u8`, each topic `[32]`, `data_len u32`, the data. A record is
self-delimiting.

**Open segment**: the header, then for each block `len u32`, `check [4]` (the first four bytes of the
keccak256 of the record), the record.

**Sealed segment**: the header, `first u64`, `last u64`, `raw_len u64`, `body_len u64`, the body (the
records back to back as one zstd frame), then the keccak256 of everything before it, `[32]`.

### Write path

```mermaid
flowchart LR
  S[sealed side] -->|push Arc Block, try_send| Q[(bounded queue)]
  Q --> D[event-log thread: from_block]
  D --> A{block <= log end?}
  A -->|yes| K[skipped_known]
  A -->|not end + 1| G[gap: seal the open segment short]
  G --> W
  A -->|end + 1| W[append + sync_data]
  W -->|segment_blocks reached| R[seal: tmp, sync, rename, sync dir, remove open.rxl]
```

1. `push` tries the queue. A refusal increments `dropped`; one warning marks the start of a run of drops and
   one its end.
2. `Appender::new` opens `open.rxl` and takes the log's end from the sealed file *names* and the open range.
3. `Appender::take` skips a block at or below the end, rolls the segment on a jump (counting a gap), appends,
   and rolls again when the open segment holds `segment_blocks` blocks.
4. `OpenSegment::seal` re-scans the open file, compresses the records with `compress`, and `write_sealed`
   writes the temporary file, `sync_all`, `rename`, `sync_dir(segments)`; then `open.rxl` is removed and the
   directory synced.
5. On any sink error `drain` logs once, sets `failed`, and returns; the receiver is dropped, so later
   pushes return `false`.

### Read path

`Reader::open` reads each sealed file's head (at most 8,192 bytes, `HEAD_MAX`) without verifying the
checksum, and requires the head's range to equal the file name's. The open segment is scanned up to its last
whole record. `Blocks` loads one segment at a time: `read_sealed` verifies the whole-file keccak256, the
lengths and the decompressed size before any block is decoded; each record's number is checked against the
expected one.

## Invariants

- A block is on disk when `append` returns: `write_all` then `sync_data` (`src/open.rs`).
- The open segment's blocks are consecutive: `append` returns `OutOfOrder` otherwise, and `scan` treats a
  whole record that breaks the sequence as `Damaged` (`src/open.rs`; `tests/open.rs`
  `a_block_out_of_order_is_refused`).
- A crash leaves at most the last record torn; reopening keeps every whole record and truncates the rest
  (`tests/open.rs` `a_torn_tail_is_cut_off_and_the_rest_kept`,
  `a_flipped_byte_in_the_last_record_cuts_it_off`).
- A sealed segment appears under its final name only complete and synced, and is not modified afterwards
  (`write_sealed` in `src/segment.rs`; `tests/segment.rs`
  `sealing_leaves_no_open_file_and_no_temporary_file`).
- A seal interrupted after the rename and before the removal loses nothing: `OpenSegment::open` finds the
  sealed file of the same range and starts a fresh open file (`tests/open.rs`
  `a_seal_that_stopped_before_removing_the_open_file_is_finished`).
- Damaged bytes are an error naming the file, never shorter or empty data (`tests/record.rs`
  `a_record_cut_short_is_damaged_not_a_shorter_block`; `tests/segment.rs`
  `a_flipped_byte_in_a_sealed_segment_is_an_error_naming_it`).
- `push` never blocks (`tests/writer.rs` `a_full_queue_drops_without_blocking`).
- A block the log already holds is not written twice (`Appender::take`; `tests/writer.rs`
  `blocks_the_log_already_holds_are_skipped`).
- Overlapping sealed segments yield each block once (`tests/reader.rs`
  `overlapping_segments_give_each_block_once`).
- `write_segment` and `seal` produce identical files for the same blocks (`tests/segment.rs`
  `write_segment_equals_a_sealed_open_segment`).
- Readers never write; the open segment is not repaired by a reader (`src/reader.rs`, `Reader` doc).

## Decisions

- **Logs are stored raw; nothing is decoded.** Plan 15 fixes it as a constraint, and
  [`2026-11-backfill.md`](../../../docs/audit/2026-11-backfill.md) section 8 shows the effect: logs today's ABI
  cannot decode are stored all the same. Not done: storing decoded events.
- **The caller never waits; a full queue or a stopped writer leaves a gap.** Plan 15: "no disk call, no
  compression and no blocking send" on the loop. Not done: back-pressure from the log.
- **The writer is an OS thread, not a runtime worker**, because it syncs to disk (`spawn` doc).
- **zstd level 9**: the highest of five measured levels whose seal of 1,000 blocks takes under 2 seconds on
  one core ([`2026-11-event-log.md`](../../../docs/audit/2026-11-event-log.md) section 1). Levels 15 and 19
  were measured and not taken.
- **The log's end is read from file names at start-up, not from contents**, so one rotted old segment does
  not stop the indexer and start-up does not grow with the number of segments (`Appender::new` comment).
- **Every block at or below the end is skipped, also one in an older gap**: appending below the open segment
  would break the order, and filling old gaps is the backfill's work (`Appender::take` comment).
- **A block with no tracked log is stored** so coverage has no hole and its hash and timestamp are kept
  (`from_block` doc; plan 15, Review Focus 5).
- **`seal` and `write_segment` share `compress`** so a segment holds the same bytes whichever wrote it
  (`src/open.rs`).
- **The iterator ends after an error** rather than skip a block (`Blocks::next` comment).
- **Decode pre-allocation is bounded by the bytes left** so a damaged count cannot reserve memory
  (`MIN_TX`, `MIN_LOG` in `src/record.rs`).
- Stated without a recorded reason: keccak256 as the checksum and its truncation to four bytes per record;
  the contract stored as a `u8` index; 1,000 blocks per segment and a queue of 600 (defaults named in
  `WriterConfig` and `bin/risex-indexer/src/main.rs`); one zstd frame per segment.

## Failure modes

| What happens | How it shows | What the caller does |
|---|---|---|
| Crash in the middle of an append | Nothing: the torn tail is cut on the next `OpenSegment::open` | Re-applies the block; the writer appends it again. |
| A record that is not whole in `open.rxl` with a whole one after it | `LogError::DamagedOpen { path, at, whole_after }`; nothing is cut | Look at the file: the blocks after the damage were synced. A torn tail alone is still cut, with a `warn!` |
| A whole record out of sequence in `open.rxl` | `LogError::Damaged` from `open` or `Reader::open` | Cannot start the writer on this directory until the file is dealt with. |
| `open.rxl` written for another chain, label or tracked list | `LogError::Meta` | Use another directory, or remove the stale file (audit section 5, "Not covered"). |
| Queue full or writer stopped | `push` returns `false`; `LogStats.dropped` | Goes on; the blocks are a gap. |
| Disk error under the writer | `error!` once, `LogStats.failed = true`, later pushes `false` | Goes on without the log. |
| A block does not continue the log | `warn!`, `LogStats.gaps`, a new segment starts | Nothing; the backfill fills it. |
| A range the log lacks is read | `LogError::Gap { block }`, the first missing block; the iterator ends | Treats the range as unavailable. |
| A sealed segment is damaged or misnamed | `LogError::Damaged { path, why }` | Replace the segment (a backfill can rewrite the range). |
| A count the layout cannot hold, or an untracked address in `encode` | `LogError::Unencodable` | A caller bug or a block outside the format's limits. |

## Tests and proofs

- `tests/record.rs`: round trip, filtering by tracked list, the empty block, `to_block`, a short record,
  an untracked address.
- `tests/open.rs`: reopen, torn tail, flipped byte, out-of-order append, foreign `Meta`, interrupted seal.
- `tests/segment.rs`: sealed round trip, a flipped byte, no leftover files, `write_segment` equality and its
  refusal of a hole.
- `tests/reader.rs`: merged coverage, a gap, reading across segments, overlapping segments.
- `tests/writer.rs`: blocks present after `finish`, known blocks skipped, a jump, a full queue, a failed
  disk, a damaged old segment at start-up.
- `benches/codec.rs`: `encode` and `decode` per block and sealing and reading one segment, over
  `fixtures/replay`.
- [`docs/audit/2026-11-event-log.md`](../../../docs/audit/2026-11-event-log.md): size and speed per level,
  replay from the log equal to the live end state (0 differences), restarts with no gap and no duplicate.
- [`docs/audit/2026-11-backfill.md`](../../../docs/audit/2026-11-backfill.md) section 4: a backfilled segment
  byte-for-byte equal to the live writer's; section 5: SIGKILL leaves no partial segment.
- Design: [plan 15](../../../docs/superpowers/plans/2026-11-13-risex-indexer-15-event-log.md),
  [plan 17](../../../docs/superpowers/plans/2026-11-14-risex-indexer-17-backfill.md) (`write_segment`).
- `tests/damaged.rs`: the record, the sealed segment and the open file on arbitrary and damaged bytes (no panic, a bounded reservation, an error or what was written), the open file cut at every length, and a seal crashed after every step. The header of the open file has no checksum of its own (a changed byte is refused by the writer and read as another contract by a reader): [`2026-11-types-and-proofs.md`](../../../docs/audit/2026-11-types-and-proofs.md), section 4.

## Known limits

The crate has no `shortcut:` comment. From the code and the audit documents:

- A segment is one zstd frame, so reading any block decompresses the whole segment, about 75 to 80 ms
  ([`2026-11-state-engine.md`](../../../docs/audit/2026-11-state-engine.md) section 2).
- The open segment is not compressed: 132 to 177 KB a block (`2026-11-event-log.md` section 5).
- `finish` waits for the writer to drain; a disk that never answers would hold the process's exit. A real
  disk stall was proven by test only (`2026-11-event-log.md` section 5, "Not covered").
- Reading while another process writes was tested against files at rest only (same section).
- A changed contracts label or tracked list needs its own directory or the stale `open.rxl` removed by hand
  (same section).
- `Reader::open` reads every sealed segment's head; the cost at about 19,000 segments is not measured
  (`2026-11-backfill.md` section 11, deferred minors).
- Format limits (`Meta::check`, `encode`): at most 256 tracked contracts, a label of at most 255 bytes, at
  most 65,535 stored logs per transaction, 255 topics per log, and a record under 4 GiB.
