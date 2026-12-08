# The import through an `eth_call` override

Plan 38 (`docs/superpowers/plans/2026-11-23-risex-indexer-38-override-reader.md` at `81f3780c`). RISE mainnet, chain id 4153,
2026-11-23, release build of this branch, one macOS host. Endpoints: the archive node
`https://archive.rpc.risechain.com` unless a row says the public one, `https://rpc.risechain.com`. Nothing was
written to `data/mainnet`.

What changed: `RpcStorage` (the storage `risex-audit bootstrap` and `shred-indexer run --import` read through)
reads by default with `eth_call` and a state override: a 26-byte reader (`READER_CODE`) set as the code of the
contract being read, the slots as calldata, the words as the return data. Nothing is deployed and nothing is
sent as a transaction. The old route, `eth_getStorageAt` in batches of 100, is `Route::Batches`
(`bootstrap --http-batches`), the fallback, and what the new route is compared with.

## Before the code: the probes

| Probe (archive node) | Result |
|---|---|
| `eth_getStorageAt` batches of 100, N in flight | 8: 36 batches/s; 32: 127; 64: 150; 128: 63 and 256: 76, with 8 to 12 s tails. 32 in flight is the knee |
| the override reader on real slots | equal to `eth_getStorageAt` (`s_currentUserId` = 0x63ac) |
| one call, 50,000 slots | 1.8 s; 100,000 slots refused (request body) |
| 50,000-slot calls in parallel | 1: 36,000 slots/s; 4: 106,000; 8: 203,000; 16: 263,000 |

From these the plan estimated 115 s becoming about 20 s. It did not: the first live timing was 1.6× faster, and
the finished route is 3.3× faster, about 70 s.

## The timings (archive node, block 27,812,331, 3.4 million slots)

| Route | Seconds | HTTP requests |
|---|---|---|
| batches, first run | 236 | 33,934 |
| override, first version | **145** | 682 |
| override, with the spread (below) | 74 | 1,504 |
| paired, round 1: batches / override | 224 / **73** | 33,934 / 1,504 |
| paired, round 2: batches / override | 240 / **67** | 33,934 / 1,504 |

The batches took 115 s on the same node earlier in the day, and 224 to 240 s at this hour: the node's speed
changes by a factor of two within hours, so only the paired rows compare the routes. **About 3.3× faster.**

**Why not 5×: the first version read at one call's worth, 33,000 words/s.** `state::words` handed the storage
20,000 slots at a time, one call after another, and a book's 32,000-word read was one or two calls, so the 16
calls the probe needed in flight were not there. Two changes, both with tests: `state::CHUNK` is a whole wave
(50,000 slots × 16 calls), and a read is cut into calls of at most its length / 16 and at least 3,200 slots.
The position scan (1.5 million words) went from about 36 s to about 12 s.

**Where the 70 s goes now:** the position scan about 12 s, and the 59 order books about 50 s. A book is read
after the one before it, each in a few dependent rounds, so that part is latency and not throughput; the
override route does not change it. Running the markets at the same time is the next lever (not done here: it
means `import_state` reading through several storages at once).

**The final code, after the review's fixes** (the known-word check, `Untrusted`, `rpc.rs`), same block, same
node: **87 s**, 1,504 requests, 0 differences against the batches' snapshot. That is slower than the 67 to
73 s above only because the node was: the same binary took 69 s for the same import of another block an hour
earlier. **Peak memory of `bootstrap`: 341 MB** (`/usr/bin/time -l`), of which the state is a part; the review
had estimated 150 to 250 MB for the calls in flight alone and was not measured.

## Correctness

`risex-audit diff-snapshots <override> <batches>`: **0 differences**, four times (the first override
version, the spread one, round 2 of the pairs, and the final code), over 14,147 balances, 59 books, 459 fee tiers, 2,654 gap
entries, 59 markets, 59 oracles, 98,132 positions and 25,516 registry entries.

## `run --import` from an empty directory

`shred-indexer run --import --on-error continue --log … --seconds 60 …` (block 27,813,679): imported in
**73 s** with 1,504 requests, running from the snapshot 0.4 s later, **caught up 77 blocks in 6 s**: about 80 s
from an empty disk to following shreds, where plan 37's runs took about 2 minutes on the same flow when the
batches took 115 s. (Exit 1 is the market 21 oracle mismatch of `2026-11-start-from-scratch.md`, unchanged.)

## The public endpoint, which found a bug

`bootstrap --rpc https://rpc.risechain.com`, block 27,814,532.

- **First version: hung.** The public endpoint answers HTTP 413 (an nginx body-size limit) to a 50,000-slot
  call. The route took that for a lost connection, and `Patient` retried every 30 s: after 540 s it was
  still at "retrying (1/120)". Fixed: an HTTP 4xx other than 408 and 429 is a refusal like a JSON-RPC error
  answer (`a_body_size_limit_shrinks_the_calls_like_a_gas_cap`, `a_proxy_that_refuses_every_call_falls_back_to_batches`).
- **Fixed version: 230 s, 2,621 requests.** The route shrank its calls through four different refusals: 25,000
  (error -32003, gas required exceeds 64,000,000), 12,500 (HTTP 413), 6,250 (error -32000, intrinsic gas too low),
  3,125 (error -32003, gas required exceeds 12,000,000), and went on at 3,125 slots a call. About 40 s went on
  finding the size, 10 s a step.
- **The batches on the same endpoint and block did not finish in 540 s.**
- **Correct:** the public snapshot against an archive import of the same block: **0 differences**.

So the public endpoint now imports in under 4 minutes, where before it did not in 9; it was not usable for
`run --import` before this.

## Not measured

- Calls with a gas cap between 12 and 64 million other than the two seen, and other proxies.
- Starting the size from what the node says (the 12,000,000 in its error) instead of by halving: it would save
  the 40 s on the public endpoint.
- More than 16 calls in flight, or a different spread.
- Running the markets of the book import at the same time.
- A real node that ignores the override: the spot check against it is tested only on the fake node.
