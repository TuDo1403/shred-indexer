# The account history service: what it answers and what it refuses

Date: 2026-11-23. Plan 37 (`docs/superpowers/plans/2026-11-20-risex-indexer-37-account-history.md` at `81f3780c`), which supersedes plan 21.
Built and measured on a copy (`data/api-work`) of the mainnet log of 2026-11-14: blocks 26,996,811 to 27,065,797 (68,987 blocks,
69 sealed segments to 27,065,179 and an open segment of 618 blocks), three anchors (27,032,810, 27,052,810, 27,065,179), 16
history snapshots. Release build, Apple silicon, 14 cores, 36 GB. `data/mainnet` was never written: the segments are links, the
anchors, snapshots and the open segment are copies.

## 1. What an auditor can ask

`shred-indexer api --log <dir>` (read-only HTTP; `docs/operations.md` section 16):

| Question | Endpoint | What it gives |
|---|---|---|
| Every transaction an account took part in | `GET /v1/accounts/{id}/txs?cursor&limit&order&from_block&to_block` | a page, newest first or oldest first, each transaction with its logs: decoded fields when today's ABI decodes the log, raw topics and data always; `covered` and `gaps`; `next` is a `block:tx` cursor |
| What one transaction did | `GET /v1/txs/{hash}` | the transaction with its logs, all 32 bytes of the hash compared in the log |
| An account's state at a sealed block or after a transaction | `GET /v1/state/accounts/{id}?block&tx` | `risex_views::account_view` (margin, balances, health per market) and the account's inexact marks |
| What the service holds | `GET /v1/status`, `/healthz`, `/openapi.json` | head, log and state ranges, stops, each index table's coverage, counters |

`{id}` is a user id or an address. Amounts that can pass 2^53 are decimal strings. The newest seconds are included: the open
segment is read from the log with the builder's naming rule.

**What is refused** (section 5 has the answers recorded): a cursor, range or state point outside what is covered is `404 not_covered`
with the first block outside and the covered ranges; a hash the covered ranges do not hold is `404 not_found` carrying those ranges
(a hash outside cannot be told from one that does not exist); an address no registration resolves is `404 not_found` with its pending
count; state before the first anchor, in a gap of the log, at or after a stop, or past the head is `not_covered`; a malformed
anything is `400`; every permit for a state replay out is `503` with `Retry-After`; a request past its time is `504`. A part of the
log the index has not caught up on is never hidden: it is in `gaps`.

## 2. Addresses from an anchor (Task 2)

Premise confirmed in the contracts at `v0.1.30` (read only): `AccountRegistry.getOrRegister` (`src/protocols/account/AccountRegistry.sol`)
is the only writer of `s_userIdByAccount` and `s_currentUserId`; it assigns `++s_currentUserId` only when the address maps to 0, and
nothing overwrites, removes or lowers an entry. The proxy is upgradeable, so this is the evidence for `v0.1.30`, not a guarantee for
a later contracts version.

The builder reads the registry of the newest anchor into `addr` before the segments, once per anchor and again whenever a new one
appears, in one batch that also moves the entries pending under those addresses. `BUILDER_VERSION` is 2. On `data/api-work`
(`shred-indexer index --once`, built without the anchors and then with them):

| | events only (as plan 18) | with the anchor |
|---|---|---|
| `addr` entries | 36 | 25,158 (36 + 25,122 learned) |
| `pend` entries | 4,594,619 | 3,172 (9 addresses that no registry holds) |
| `acct` entries | 9,283,767 | 9,286,420 (+2,653: the pairs plan 18 predicted) |
| unattributed logs | 4,706,948 | 3,321 |

`risex-audit index check` (which now expects the same table: events plus the newest anchor, a disagreement is a difference) reports
**0 differences** after the rebuild and on a build from scratch (23 s; the rebuild that learns the addresses takes 7 s).

## 3. Equal to the audit tools: 0 differences

`scripts/api-proof.py` against a running service. The audit tools read a copy whose open segment was sealed and indexed
(`data/api-work-sealed`: its `index check` is also 0 differences), so that the tail the service reads from the open segment is compared too.

- **Timelines.** 200 accounts, the 20 busiest and 180 at random (seed 7), paged **both ways** against `risex-audit index account`:
  **9,130,536 transactions, 133,675 pages, 0 differences** (position and the number of the account's logs, in order). Pages of 50,
  except the two accounts with millions of transactions (user 1109 with 4,868,201 and user 54 with 1,446,859), which are paged by
  500: at 50 they would be 129,000 pages, and the plan's 50 is kept for the other 198. The 200 hold 9.13 million of the index's
  9.29 million entries; 2,805 accounts appear in the log at all.
- **Hashes.** 2,000 hashes drawn from the log (one in 5,000 transactions, seed 11) against `risex-audit index tx` and their positions in
  the log: **0 differences**; 100 hashes drawn at random: `404 not_found` from the service and none found by the audit tool.
- **State.** 50 accounts at three points (the end of block 27,060,000; after transaction 40 of block 27,062,345; the head, 27,065,797,
  which is in the open segment) against `risex_views::account_view` over `risex-audit history state-at` (`stored`, `collateral`,
  `cross_balance`, `free_cross` and every position's size and quote): 150 comparisons, **0 differences**.

## 4. Equal to the chain

`risex-audit views --snapshot <state-at 27,060,000> --rpc https://archive.rpc.risechain.com` compares the views computed from that
snapshot with the contracts' own views at block 27,060,000 on the archive node: **25,158 accounts, 201,264 numbers and 648 market
numbers compared, 0 different**. The service's answers for 50 of those accounts at that block equal the same snapshot's views
(section 3), so they equal the chain's by that chain of equalities; the service was not itself compared with the node account by
account (the audit tool only compares a snapshot).

## 5. Every refusal, against the real directory

Recorded by one request each (`data/proof-out/refusals.txt`):

```
[cursor before the log]  GET /v1/accounts/1109/txs?cursor=26990000:0 -> 404 not_covered, block 26990000, covered [[26996811, 27065797]]
[cursor past the head]   GET /v1/accounts/1109/txs?cursor=27070000:5 -> 404 not_covered, block 27070000
[range before the log]   GET /v1/accounts/1109/txs?from_block=26990000 -> 404 not_covered, block 26990000
[range past the head]    GET ...?from_block=27065790&to_block=27090000 -> 200, clipped to the head, as_of 27065797
[unresolved address]     GET /v1/accounts/0x339c…f7c/txs -> 404 not_found, pending 2743 (2,735 in the index and 8 in the open segment)
[one pending entry]      GET /v1/accounts/0x529c…cea/txs -> 404 not_found, pending 1
[before the first anchor] GET /v1/state/accounts/1109?block=27000000 -> 404 not_covered, block 27000000, covered [[27032810,27052809],[27052810,27065178],[27065179,27065797]]
[past the head]          GET /v1/state/accounts/1109?block=27070000 -> 404 not_covered, block 27065798
[inside an anchor block] GET /v1/state/accounts/1109?block=27052810&tx=3 -> 404 not_covered, block 27052810
[the head, open segment] GET /v1/state/accounts/1109?block=27065797 -> 200, replay from 27065179, 618 blocks
[index behind the log]   (a copy where the tail is sealed and the index is not rebuilt)
                         GET /v1/accounts/1109/txs?limit=1 -> 200, covered [[26996811, 27065179]], gaps [[27065180, 27065797]], as_of 27065797
                         GET /v1/accounts/1109/txs?cursor=27065500:0 -> 404 not_covered, block 27065500
```

Not on this directory: a gap inside the log and a stop (it has neither: `risex-audit history status` shows `stops: []` and one
range of coverage); both are `not_covered` in the hand-built tests (`crates/risex-api/tests/source.rs`).

## 6. Latency and bounds

`api_load` (raw sockets, one connection a request) against `data/api-work`, request kinds: `recent` (an account's newest page,
accounts drawn uniformly from the 200: most are sparse, so most pages reach into old segments), `deep` (a page at a random position of
a timeline: a cold segment), `tx` (a hash drawn from the 2,000), `state` (a random account at a random block of the roughly 33,000 with
state, a third of them after a transaction). Cold is a fresh process; warm the same requests again in the same process. Requests per
cell are fewer than the plan's 2,000 where a cold segment costs 0.1 s (500 sequentially, 1,000 at 16 and 64; state 100 sequentially).
**A `503` is counted as an answer by the tool: read the status columns before the percentiles.**

Defaults (`--cache-mb 512`, `--heavy 7`, 4 cold segments, 10 s)

| kind | concurrency | phase | requests | p50 ms | p90 ms | p99 ms | max ms | 200 | 503 | 504 | other | requests/s | server RSS peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| recent | 1 | cold | 500 | 235.6 | 429.6 | 731.3 | 1613 | 500 | 0 | 0 | 0 | 4 | 1769 |
| recent | 1 | warm | 500 | 391.7 | 1033.9 | 2030.1 | 4257 | 500 | 0 | 0 | 0 | 2 | 1622 |
| recent | 16 | cold | 1000 | 1604.1 | 3702.5 | 6607.1 | 10002 | 999 | 0 | 1 | 0 | 9 | 6566 |
| recent | 16 | warm | 1000 | 2130.7 | 5213.8 | 8854.5 | 10005 | 995 | 0 | 5 | 0 | 6 | 6708 |
| recent | 64 | cold | 1000 | 4043.2 | 10001.8 | 10005.4 | 10015 | 841 | 0 | 159 | 0 | 13 | 7457 |
| recent | 64 | warm | 1000 | 7912.9 | 10005.0 | 10015.2 | 10024 | 578 | 0 | 422 | 0 | 9 | 7077 |
| deep | 1 | cold | 500 | 105.9 | 401.3 | 762.9 | 1058 | 500 | 0 | 0 | 0 | 6 | 2007 |
| deep | 1 | warm | 500 | 80.2 | 309.9 | 474.9 | 604 | 500 | 0 | 0 | 0 | 8 | 2011 |
| deep | 16 | cold | 1000 | 514.7 | 1529.3 | 2726.4 | 3633 | 1000 | 0 | 0 | 0 | 25 | 7379 |
| deep | 16 | warm | 1000 | 433.8 | 1474.8 | 3146.6 | 4713 | 1000 | 0 | 0 | 0 | 27 | 7921 |
| deep | 64 | cold | 1000 | 1231.4 | 6778.2 | 10002.4 | 10019 | 960 | 0 | 40 | 0 | 26 | 7651 |
| deep | 64 | warm | 1000 | 1322.1 | 7322.2 | 10002.8 | 10023 | 954 | 0 | 46 | 0 | 25 | 7780 |
| tx | 1 | cold | 2000 | 75.0 | 131.7 | 385.5 | 451 | 2000 | 0 | 0 | 0 | 11 | 1903 |
| tx | 1 | warm | 2000 | 76.3 | 136.8 | 409.7 | 722 | 2000 | 0 | 0 | 0 | 11 | 1583 |
| tx | 16 | cold | 2000 | 356.1 | 785.5 | 1646.5 | 3011 | 2000 | 0 | 0 | 0 | 37 | 7236 |
| tx | 16 | warm | 2000 | 307.0 | 621.0 | 1085.4 | 2072 | 2000 | 0 | 0 | 0 | 45 | 7428 |
| tx | 64 | cold | 2000 | 1134.1 | 3487.3 | 7984.3 | 10003 | 1994 | 0 | 6 | 0 | 39 | 7739 |
| tx | 64 | warm | 2000 | 1639.4 | 5085.3 | 10001.1 | 10006 | 1978 | 0 | 22 | 0 | 27 | 7290 |
| state | 1 | cold | 100 | 268.3 | 524.3 | 906.6 | 907 | 100 | 0 | 0 | 0 | 3 | 1364 |
| state | 1 | warm | 100 | 269.5 | 596.9 | 885.0 | 885 | 100 | 0 | 0 | 0 | 3 | 1364 |
| state | 16 | cold | 1000 | 0.6 | 1.2 | 11.1 | 521 | 7 | 993 | 0 | 0 | 1918 | 1768 |
| state | 16 | warm | 1000 | 0.5 | 1.0 | 2.0 | 965 | 7 | 993 | 0 | 0 | 1036 | 2423 |
| state | 64 | cold | 1000 | 2.2 | 4.3 | 8.3 | 820 | 7 | 993 | 0 | 0 | 1220 | 1996 |
| state | 64 | warm | 1000 | 3.1 | 4.1 | 5.1 | 934 | 8 | 992 | 0 | 0 | 1067 | 2908 |

`--cache-mb 16384`

| kind | concurrency | phase | requests | p50 ms | p90 ms | p99 ms | max ms | 200 | 503 | 504 | other | requests/s | server RSS peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| recent | 16 | cold | 1000 | 1.7 | 219.8 | 2890.0 | 5239 | 1000 | 0 | 0 | 0 | 122 | 5569 |
| recent | 16 | warm | 1000 | 0.8 | 1.6 | 2.7 | 19 | 1000 | 0 | 0 | 0 | 15760 | 4468 |
| recent | 64 | cold | 1000 | 1.6 | 1697.2 | 8338.0 | 10009 | 997 | 0 | 3 | 0 | 95 | 9762 |
| recent | 64 | warm | 1000 | 3.3 | 9.0 | 17.8 | 27 | 1000 | 0 | 0 | 0 | 12163 | 4994 |
| deep | 16 | cold | 1000 | 0.8 | 216.5 | 1324.5 | 2230 | 1000 | 0 | 0 | 0 | 199 | 10742 |
| deep | 16 | warm | 1000 | 0.7 | 1.6 | 3.0 | 95 | 1000 | 0 | 0 | 0 | 10554 | 6765 |
| deep | 64 | cold | 1000 | 1.2 | 1093.2 | 6541.6 | 8880 | 1000 | 0 | 0 | 0 | 107 | 11107 |
| deep | 64 | warm | 1000 | 3.6 | 6.1 | 14.1 | 44 | 1000 | 0 | 0 | 0 | 12737 | 3555 |
| tx | 16 | cold | 2000 | 1.2 | 5.5 | 864.9 | 1673 | 2000 | 0 | 0 | 0 | 460 | 9378 |
| tx | 16 | warm | 2000 | 1.0 | 1.9 | 6.6 | 378 | 2000 | 0 | 0 | 0 | 3835 | 5889 |
| tx | 64 | cold | 2000 | 5.6 | 372.5 | 4443.4 | 8010 | 2000 | 0 | 0 | 0 | 245 | 8804 |
| tx | 64 | warm | 2000 | 2.3 | 2.5 | 2.8 | 5 | 2000 | 0 | 0 | 0 | 27066 | 4598 |

State with `--heavy 16` (concurrency 16) and `--heavy 64` (concurrency 64)

| kind | concurrency | phase | requests | p50 ms | p90 ms | p99 ms | max ms | 200 | 503 | 504 | other | requests/s | server RSS peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| state | 16 | cold | 1000 | 516.3 | 1176.2 | 2558.4 | 4050 | 998 | 0 | 0 | 2 | 25 | 7535 |
| state | 16 | warm | 1000 | 472.2 | 1007.4 | 1990.4 | 2457 | 998 | 0 | 0 | 2 | 29 | 7547 |
| state | 64 | cold | 1000 | 1.8 | 3802.0 | 7511.1 | 10060 | 154 | 841 | 4 | 1 | 78 | 11116 |
| state | 64 | warm | 1000 | 0.7 | 3673.1 | 7739.4 | 10029 | 147 | 845 | 7 | 1 | 85 | 11231 |


**What this says.**

- A cold segment is the cost: 75 to 100 ms to decompress plus the decoding of its blocks, 190 MB decoded here (the cache's estimate
  of its size). One hash lookup costs one segment (75 ms p50 sequentially); a page costs one segment per distinct segment its
  transactions lie in, at most 4 per request. A decoded segment is far larger than the plan's 512 MB default budget allowed for:
  the default holds two of the 69, so warm is no faster than cold at the defaults (`recent`, 1 client: 236 ms cold, 392 ms warm).
  With a cache that holds them (16 GB here, 69 segments of ~190 MB), warm answers are 0.7 to 3.6 ms at p50 and 4,000 to 27,000
  requests a second at 16 to 64 clients.
- Cold throughput is bounded by the permits: 7 requests decompress at once, so about 8 to 45 requests a second at the defaults whatever
  the number of clients; the clients wait for a permit within the request's 10 s, and past it the answer is `504` (1 to 5 of 1,000 at
  16 clients, 159 of 1,000 for `recent` at 64, cold).
- **State is CPU-bound and refused beyond its permits:** a replay takes 270 ms (p50, one client), so 7 permits serve about 25 a
  second. At 16 and 64 clients with 7 permits 993 of 1,000 are `503` (the closed-loop client retries at once, so it finishes in half
  a second; a client that waits `Retry-After` is served). With `--heavy 16` and 16 clients all but 2 (the unregistered ones) are served,
  p50 0.5 s, p99 2.6 s; with `--heavy 64` and 64 clients the machine, not the permits, is the limit (841 of 1,000 `503`, 4 `504`).
- **Memory is not inside the cache budget.** Resident memory peaked at 1.4 to 2 GB for one client, 6.5 to 8 GB at 16 to 64 clients
  with a 512 MB cache, and 11 GB with a 16 GB cache. What is bounded is the cache (`the_cache_stays_inside_its_bytes`), not what a
  decompression holds while it runs: each of the permits holds a segment's raw bytes and its decoded blocks (several hundred MB),
  the allocator keeps what was freed, and the open segment is decoded once per change. Size `--heavy` and `--cache-mb` to the
  host: about `cache + heavy x 1 GB`.
- **Segments per page**: 1.22 on average over 100 deep pages at random positions of the 200 accounts, default cache, one at a time.
  **The sparse account** (user 17302, 50 transactions over many segments, oldest first, limit 500): 6 items in 324 ms, then the page
  ends with `partial: true` and a cursor after 4 segments, the cap. **The longest replay** (3,599 blocks after a history snapshot,
  from block 27,036,000 and 27,039,600): 535 and 545 ms; the head, 618 blocks from its anchor: 289 ms.

## 7. Beside a writer

A real writer was not possible (section 10), so the writer is `proof replay`: real mainnet blocks 27,064,794 to 27,065,797 (1,004
blocks) appended to the open segment of a copy at one a second, each append synced and timed, the segment sealed at 1,000
blocks, beside the standing index builder (`shred-indexer index --idle 5`). The copy holds the log to block 27,064,793, so the
service answers over a log that grows by a second and seals once. **Control**: the writer and the builder only. **Loaded**: the same
with the service under 16 concurrent clients for the whole 1,003 s (8 of `recent`, 8 of `deep`). Same hour, one after the other
(`scripts/api-beside.sh`).

| | control | loaded |
|---|---|---|
| appends p50 / p90 / p99 / max (ms) | 6.2 / 9.0 / 20.7 / 29.5 | 5.7 / 9.5 / 35.5 / 416 |
| the seal of 1,000 blocks (ms) | 654 | 871 |
| builder exit | 0 | 0 |
| service exit (SIGTERM) | | 0 |

The service under load beside the writer: 15,150 requests (6,277 `recent` p50 1.14 s / p99 4.3 s / max 9.9 s, 6.2 a second; 8,873 `deep`
p50 0.76 s / p99 3.8 s / max 8.7 s, 8.8 a second), **all answered `200`** (5 `404 not_covered` are cursors the load tool drew outside the
small copy's coverage) and **no `500` and no `internal error` in its log**. Its head was within **4 blocks** of the writer's at every one of
471 samples (median 1; the refresh is every 2 s); its resident memory peaked at 8.2 GB.

**The service does slow the writer through the machine**, which the plan expected: under 16 clients decompressing and decoding segments
the writer's appends are 1.7 times slower at p99 (20.7 to 35.5 ms) and the seal 1.3 times slower, with one append at 416 ms (its
interval is 1 s). The median is unchanged. A deployment that must not touch the writer's tail latency should cap `--heavy` and
`--cache-mb`, or run the service on another host over a copy.

**A defect this run found, fixed, and its proof.** The first loaded run (before the fix) answered **178 of 12,453 requests with `500`**:
the writer's seal removes `open.rxl`, and a request on the set opened before it (up to 2 s) read the missing file. Fixed in
`fix(api): a set whose open segment sealed under it opens again once` (a request that fails internally on a set older than 100 ms opens
the handles again once, by one thread, and asks again; a damaged segment is still internal; internal errors are now logged). A run with
three seals under load (`reseal`, 150 blocks with segments of 50) and then the full run above show none.

**Killed writers.** The builder and the writer killed with `kill -9` at 60 s (`scripts/api-beside.sh kill`): the service's head was
27,064,853 five seconds after the kill and 27,064,853 twelve seconds later (it had stopped), and an account's timeline still answered `200`.

## 8. Not slower

Nothing in the indexer's loop changed: `git diff` of the base to this branch touches no file of `risex-state`, `risex-reducer`,
`risex-order`, `risex-views`, `risex-log`, `risex-source`, `risex-monitor`, `risex-feed`, `risex-store`, `risex-history`, `risex-import`
or `risex-gate`; `serve.rs` (the metrics listener) was generalised and its 14 tests pass unchanged.

- **`alloc-count` against the merge base** (`scripts/gate-run.sh`, base built in a worktree, then `scripts/check-gate.sh`): every case
  within noise, allocations 0 % in ten cases, -0.01 % `reduce_all`, +0.14 % `sweep`, bytes at most 0.57 % lower: all `ok`. Instruction
  counts need Valgrind, which runs on Linux only; CI runs them there.
- **`risex-audit shadow` against the base binary**, 4,000 blocks from the anchor 27,052,810 (500,649 transactions): 0 errors,
  identical reports apart from timings (260.8 ms against 256.9 ms of applying), and `risex-audit diff-snapshots` of the two states:
  **0 different** over every field (`balance` 13,896, `position` 93,946, `registry` 25,156, `gaps` 2,366, ...).

## 9. Checks

`cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -D warnings`, `cargo test --workspace --doc`, the doc build with
warnings as errors, `cargo bench --no-run`, `scripts/check-loc.sh` (the rise is stated by the commits' `Lines-Added`),
`scripts/check-file-length.sh`, `scripts/check-metrics.sh`, `scripts/check-commits.sh a3b1a64..HEAD`, and `cargo nextest run --workspace`:
1,284 tests run, 1,284 passed (1,222 at the base: 62 added by this plan). `typos`, `cargo machete` and `cargo deny` are not installed here; CI runs them. No dependency was added: `risex-store`
moved from a dev-dependency to a dependency of `risex-index`, and `risex-api` uses crates already in the workspace and the lockfile
(`alloy`'s `dyn-abi` feature, whose crate was already locked).

## 10. What was not run, and what is known

- **No live indexer.** A live indexer needs a state snapshot near the tip; the newest snapshot here is nine days old and a bootstrap
  takes 15 to 25 minutes of archive reads (and an `--import` start was blocked by an unresolved mainnet market 21 oracle mismatch,
  plan 36). Section 7's writer is the real `OpenSegment` appending real mainnet blocks at one a second, with the real builder and the
  real service; it is not the indexer, so "the indexer exits 0" was not tested (the builder and the service both exit 0).
- The 20-minute run is 16.7 minutes (1,004 blocks at one a second); the link was not measured first because nothing here uses it.
- Latency cells have fewer requests than the plan's 2,000 where a cold segment costs 0.1 s (section 6).
- The service was not compared with the archive node account by account (section 4).
- An address registered in a sealed segment the builder has not yet indexed is unresolved in the open segment's tail, and the
  gaps say so; a hash inside a gap is `not_found` with the covered ranges.
- The index reader's bookkeeping directory (`index/secondary-*`) is the only thing the service writes; `docs/operations.md` says so.
- Cold performance is the design's limit: it follows from one zstd frame per segment (a format change, outside this plan).

## 11. The whole-branch review

A fresh-context review (read-only, the plan's Review Focus verbatim) found no Critical issue and approved with fixes.
**Fixed in one pass:** (1) the open segment's tail was built under a global mutex while waiting for a permit, so one waiting request
blocked warm ones and a timeout cascaded; it is now looked up under the lock and built outside it; (2) `refresh` read the open segment
twice while holding the index write lock, stalling every request every 2 s; the files are now read with no lock held, and refreshes
are serialised so an older set never replaces a newer one; (3) the default `--heavy` scaled with the cores (about a gigabyte a
permit): it is now 4 (`the_default_permits_do_not_scale_with_the_cores` failed first; 1 and 2 are timing and lock-order changes that
no deterministic test pins: the suite, 1,285 tests, passes). The latency tables of section 6 were measured at 7 permits before this
change and the beside-a-writer run before fixes 1 and 2; they were not repeated for lack of usage.

**Not fixed, ruled** (cost if wrong in brackets): the tail leaves out, without a gap, transactions naming an address that is unresolved in
the sealed segments and registered in the open one, and tail entries for addresses an anchor taught the index stay `pending` until the
open segment changes [a timeline lacks those transactions for up to one segment; rare, and the index covers them once sealed];
`to_block` alone is refused on a log not starting at genesis; inexact marks after `tx` in the same block are included; counters double-count
a few errors; `/v1/txs/{hash}` has no `as_of`; an unknown user id answers an empty page, which does not prove the account exists.

## 12. Reproduce

```
cargo build --release -p risex-indexer -p risex-audit -p risex-api --example proof --example api_load
# a copy: links to the segments, copies of anchors, snapshots and open.rxl; then
target/release/shred-indexer index --log data/api-work --once
target/release/examples/proof users data/api-work 7 > data/proof-out/users.json
target/release/examples/proof hashes data/api-work 11 > data/proof-out/hashes.json
target/release/examples/proof seal data/api-work data/api-work-sealed 27065180 27065797   # then index that copy
target/release/shred-indexer api --log data/api-work --listen 127.0.0.1:18080 --heavy 12 --cache-mb 4096 --timeout-secs 60 &
scripts/api-proof.py timelines; scripts/api-proof.py hashes; scripts/api-proof.py state
scripts/api-latency.sh data/api-work data/proof-out
scripts/api-beside.sh control|loaded|reseal|kill data/api-work data/beside
curl -s localhost:8080/v1/status    # and one request per endpoint: docs/operations.md section 16
```
