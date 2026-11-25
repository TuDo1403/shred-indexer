# Platform convergence, phase 1: the proofs

Head `c922fed` (later commits are handoff docs), base `13ee848`. Apple M4, 10 cores, 32 GB, macOS; release builds, except the nextest proofs, which ran in the test profile; data under
`/Volumes/Cache/risex-proofdata`, built here from the archive RPC. The machine was shared: the one-minute load ran from 3 to 15 during the proofs.
Reproduce: `docs/audit/2026-11-state-changes.md` section 7; `fixtures/replay/README.md`.

| Proof | Command (short) | Data | Result |
|---|---|---|---|
| 1a, 1b | `nextest -p risex-dapp --test history_fixture`; `-p risex-gate --test cases` | committed | 1/1; 12/12 |
| 2 | `shadow --log fixtures/replay` 100 blocks; `diff-snapshots` vs fresh import 26,946,952 | committed | 0 errors, 0 different (balance 13,860, position 93,434, limits 3) |
| 2 | `shadow --log` 1,000 blocks 26,946,853..26,947,852 vs fresh import 26,947,852 | backfill | 0 errors, 0 different |
| 3a | `nextest -p risex-indexer --test monitor,monitor_shards,monitor_batch,monitor_split` | none | 30/30 |
| 3b | `monitor_log` 27,052,810..27,065,178, rollbacks 50, shards 1/2/4, wake `1` and `0` | mainnet-r6 | 6 runs: 0 differences, 12,368 blocks, 247 rollbacks |
| 3c | `risex-risk` `monitor_replay`, `monitor_batch`, `monitor_property`, `wake` `--ignored` | committed | all pass |
| 4a | `nextest -p rise-feed -p risex-risk -p risex-watch`; `-p risex-indexer --test feed,feed_full` | committed | 132/134 (2 parked load-flaky, each 3/3 alone); 7/7 |
| 4b | `feed_log` (shards 1/2/4, wake 1/0), `feed_join_log` (1 shard, wake on: the test fixes both), `feed_two_process` (120 blocks, pace 400 %) | mainnet-r6 | 0 differences (6.26 M frames, 21.3 GB); join pass; two-process equal, 0 lost |
| 5 | `seal_cost` 12,368 blocks: reference; plain; `RISEX_PENDING_THREAD=1`; `RISEX_ALTER_EVERY=50` | mainnet-r6 | the three equal the reference; reference vs fresh import 27,065,178: 0 different |
| 6a, 6b | `history_mainnet_log` blocks 26,946,901,26,946,951; `state-at` 26,946,952 | committed | pass; 0 different vs shadow and vs fresh import |
| 6e | `nextest -p rise-history -p risex-index -p risex-api`; `-p risex-audit --test history,log,index` | none | 122/122; 10/10 |
| funding | `funding_log` | mainnet-r6 | 162/162, 0 unannounced, 0 for a settled interval |
| drift, stale | `drift_log`, `stale_log` | mainnet-r6 | 9 raises / 8 clears; stale 0 raises (1 s: 106/0; outage: 3/3) |
| delist | `delist_log`; `history_delist` (not vacuous) | delist-27529170 | 35 users (32+1+1+1) = 35 settled; 0 from 27,529,353; replay passes |
| limits | `limits_log` | mainnet-r6 | 3 syncs, each tvl equal to the mirror; intents 0, 0, 4, 15, 20 at 500, 50, 10, 3, 1 bps |
| airdrop | `airdrop_replay` | committed | 100 blocks: 13,853 users, 21229211351782278036056306; 30 blocks: 21229330921705153475871053 |
| index | `shred-indexer index --once`; `risex-audit index history --samples 10000 --seed 1` | mainnet-r6 | 0 different (8,584 compared, 1,416 fell back) |
| tools | `typos`, `cargo deny check`, `cargo machete` in `risex-gate-local:1.96` | head tree | deny ok; machete (0.9.1) none unused; typos fails (below) |

## The gate

`scripts/check-gate.sh base-13ee848.json head-c922fed.json 13ee848..c922fed`: no case fails. New: `delist_extract`, `drift_extract`,
`funding_extract`, `limits_extract`, `stale_extract`. Warnings, all within bounds: `reduce_all` +1.07 %, `sweep` +1 %, `reduce_oracle` +0.66 %,
`reduce_reporting` +0.65 % (instructions). `feed_read` -6.93 %; every allocation and byte figure is under 0.25 %.

## Not run, and not 0

- **Live protocol: not run.** It moves to phase 3's closing run, after a later task fixes the script. Reasons: the base (state 5) cannot read the
  snapshot the head's `risex-audit bootstrap` writes (state 6), so both base runs exit 1; the public RPC answered 429 to the head runs; the
  script checks the load before every round and its own four processes leave it above 3; and the machine idled at load about 3.3. `--force` was not used.
  The one head-only round it produced is invalid and not a comparison.
- **`typos` fails at c922fed**, fixed in task 17c. Causes: a misspelt test name in `risex-dapp/tests/dapp.rs`, and hits in tracked
  `docs/superpowers/handoff/` files (commit hashes read as words, and two hyphenated or plural words).
- The 3b transaction count is 2,673,221 against the ledger's 2,673,107 on the old log; this is the new backfill.
