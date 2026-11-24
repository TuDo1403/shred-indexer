# rise-feed: design

`rise-feed` is how another process on the same host follows a plugin: the host hands the plugin's frames to a
`Writer` (a `rise_plugin::Tap`), which writes each once into a ring in a shared file; a `Mirror` in any process reads
them back and hands them to the plugin's own `Worker`, the code the in-process host runs. It knows no plugin: the
bytes of a record are the plugin's `Codec` (for risk, `crates/plugins/risex-risk/src/codec.rs`). Decisions:
[`2026-11-18-consumer-feed-design.md`](../../../docs/superpowers/specs/2026-11-18-consumer-feed-design.md) §11; what the
slice cost: [`docs/audit/2026-11-feed-ring.md`](../../../docs/audit/2026-11-feed-ring.md).

## Boundaries

- **Depends on** `rise-plugin` (`Codec`, `Tap`, `Worker`, `Plugin`, `Frame`), `memmap2`, `thiserror`. No dapp, no plugin.
- **Used by** `risex-risk`'s tests, `bin/risex-indexer` (the writer), `bin/risex-watch` (a mirror), `risex-gate`.
- **`unsafe`** is in `src/map.rs` only: one block, a mapping as `&[AtomicU64]` (pointer page aligned, length a multiple of 8,
  owned by the `Map`, only ever accessed through atomics). The crate root denies it.

| File | Responsibility |
|---|---|
| `src/frame.rs` | The header and the markers; `encode` and `decode` over any `Codec`; `MAX_FRAME` (59,008) |
| `src/ring.rs` | The ring: `Writer`, `Reader`, the block index, the rule that tells a reader it was lapped |
| `src/tap.rs` | `Writer` as the host's frame sink, with its counts |
| `src/full.rs` | The full-set file the sealed side writes beside the ring, from a fresh plugin's `full` |
| `src/mirror.rs` | `Mirror<W: Worker>`: a `Reader` and the worker it feeds; `Reading` and its one transition `on` |

## The format

A frame is a header and a payload in whole 8-byte words, little-endian: `len_words: u32`, `kind: u8`, `plugin: u8`, two
zero bytes. Kinds 3 to 7 are the markers (suspect, settled, reset, commit, lost); 0 is the ring's filler; any other is a
record of the plugin's codec, which is given everything after the header, padding included. The **plugin id** is in every
frame (risk's is 0, so its bytes, and the ring's `VERSION` 2, are what they were before frames had one): a reader opened
for another id refuses a frame as `ReadError::Unsupported` and never parses it. Every codec's `MAX_BYTES` is const-asserted
to fit `MAX_FRAME`. `decode` refuses a non-zero byte where the format says zero, so two byte strings never decode to
one frame. One ring per plugin: `--feed F` is risk's. The ring has no frame for `Frame::Time` yet.

The file is a header (magic `RISEFEED`, version, capacity, run id; `written` alone on a 64-byte line; the block index of
1,024 entries of three words: block, ring position, doubt in force) and `capacity` data words, a power of two. A reader
refuses another magic or version (`Unsupported`) and a size the header does not have (`Malformed`).

## The rule

One writer, any number of readers, no lock. The writer stores a frame's words and then `written` (release); a frame is
contiguous (one that does not fit is put at word 0 after a filler). A reader loads `written` (acquire), copies the frame,
and loads `written` again: if the writer could have reached what it copied (a distance of `GUARD = 2 * MAX_FRAME / 8` words
under the capacity) it is **lapped**. The second load is what a torn copy is caught by; `tests/ring_model.rs` shows the rule
over every interleaving and that it fails without it. The fences are those of a sequence lock; `tests/ring.rs` runs a
writer at full speed against readers. The block index is read as a sequence lock too (`tests/index_model.rs`). A `Reader`
never resynchronises by itself: lapped, late, of another run, a lost marker, all return an error and keep returning it.

## Joining late

The full set (`RISEFULL`, version, run id, block, frame count, the frames, an FNV-1a checksum) is written under a temporary
name, synced and renamed; a damaged or truncated file is an error and no frame of it is applied. `Mirror::join` reads it,
asks the index for the first entry above its block, hands the frames to a fresh worker, the entry's doubt, one commit whose
rows are not reported, and follows the ring from the entry. Anything that cannot be exact (another run, a damaged file, no
entry yet, an overwritten place) waits, looking every 50 ms, then returns the last error. `Mirror::open` joins when the
first frame is gone; `rejoin` replaces a lapped mirror. A mirror opened at the first frame is not handed the opening
`Reset` (its worker has nothing to forget), so its first commit reports what a shard fed the same records reports.

## What an operator must not do

- Truncate or shrink the file under a running process (a bus error); the writer never shrinks one it maps and retires a
  ring of another size. Given a file that is not a ring it refuses and touches nothing.
- Put the file on storage that is not memory or on a network file system; run two writers on one path (no lock).
- Expect a full set without `--feed-full-every`: a late reader then waits and exits.
