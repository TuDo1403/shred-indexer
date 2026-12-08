# Platform convergence: the closing checks

Candidate `dd0cbb74` (its code is the final code; the commits after it change docs only). Bases: task 0's head `13ee848` for the
gate and the live protocol, and `fbeecfa` for the proofs that compare two binaries (2, 5). `13ee848` is state revision 5 and cannot
read the revision-6 proof data. Apple arm64, 14 cores, macOS; release builds, the nextest proofs in the test profile. The data are
clones of `/Users/tudo/risex-proofdata`, built from the archive RPC. The machine was shared: the one-minute load ran from 3 to 35.
Phase 1's proofs at `c922fed` are in this file's history.

| Check | Command (short) | Data | Result |
|---|---|---|---|
| Gate | `scripts/check-gate.sh base head 13ee848..dd0cbb74` (Valgrind, Linux arm64) | 18 cases | rc 0: `feed_write`, `monitor_replay`, `reduce_reporting` accepted (allocations, see below); `sweep` warns +1.25 % instructions; every other case flat or lower (`reduce_reporting` -29.73 %, `orderer` -7.65 %, `feed_read` -6.77 %) |
| 1a, 1b | `nextest -p risex-dapp --test history_fixture`; `-p risex-gate --test cases` | committed | 1/1; 15/15 |
| 2 | `shadow --log fixtures/replay` 100 blocks; candidate and `fbeecfa`; `diff-snapshots` each against the other and a fresh import at 26,946,952 | committed | 13,023 txs, 0 errors; `different {}` three times |
| 2 | `shadow --dir replay-26946853/blocks --snapshot start-r6.snap` 1,000 blocks; fresh import at 26,947,852 | recording | 238,778 txs, 0 errors; `different {}` three times |
| 3a | `nextest -p risex-indexer --test monitor,monitor_shards,monitor_batch,monitor_split` | none | 30/30 |
| 3b | `monitor_log` 27,052,810..27,065,178, rollbacks 50, shards 1/2/4, wake 1/0 | mainnet-r6 | 6 runs: 12,368 blocks, 247 rollbacks, 0 differences |
| 3c | `risex-risk` `monitor_replay`, `monitor_batch`, `monitor_property`, `wake` `--ignored` | committed | all pass |
| 4a | `nextest -p rise-feed -p risex-risk -p risex-watch`; `-p risex-indexer --test feed,feed_full` | committed | 148/148 (5 skipped); 7/7 |
| 4b | `feed_log` (shards 1/2/4, wake 1/0), `feed_join_log`, `feed_two_process` (120 blocks, pace 400 %) | mainnet-r6 | 0 differences (6.26 M frames, 21.3 GB each); join and two-process equal |
| 5 | `fbeecfa`'s `seal_cost` writes the reference; the candidate's: plain, `RISEX_PENDING_THREAD=1`, `RISEX_ALTER_EVERY=50` | mainnet-r6 | 12,368 blocks to 27,065,178; the three equal the reference |
| 6a, 6b | `history_mainnet_log` 26,946,901, 26,946,951; `history state-at` 26,946,952 | committed | equal; `different {}` against the shadow and a fresh import |
| 6e | `nextest -p rise-history -p risex-index -p risex-api`; `-p risex-audit --test history,log,index` | none | 211/211; 24/24 |
| Suite | `cargo nextest run --workspace --locked --no-fail-fast` | | 2,142 run, 2,142 passed, 28 skipped |
| Lines | `scripts/check-loc.sh 13ee848`; `scripts/check-loc.sh 9dcdb5e9` (the last round) | | 40,990 to 59,600 (+18,610); the last round +8 (a warning text, doc lines, a constant) |
| Live | `scripts/live-compare.sh`, 1,200 s, 3 rounds, `--force` | mainnet | no valid round, so no verdict (below) |

## The gate's accepted cases

`monitor_replay` and `feed_write` allocate six more times per pass than `13ee848` (20,322 to 20,328, +0.03 % against a 0.02 % bound),
while their instructions fall 5.59 % and 5.95 %. The six came in two steps, each within the bound when it landed:
- +2 before `fbeecfa`;
- +4 in phase 3's touched-set change, which took `reduce_reporting` 29.97 % lower.

The record is in `2026-11-converge-baseline.md`. `reduce_reporting`'s +5 is accepted by the trailer of the state's revision-6 change.

## The live protocol: not shown

The rounds were forced. The link answered `eth_blockNumber` in 0.44 to 0.9 s, against the protocol's 0.3 s, and the load stayed
above 3. Every one of the twelve runs exited 0 with `states_equal` true, and none had a reducer, snapshot or queue error or an
overflow. Even so, all three rounds are invalid, for two reasons:
- 17 sealed-block fetches timed out at 10 s and recovered, in base and head runs alike;
- the `shred_to_verdict` sample counts differ by more than 5 % in each round.

An invalid round counts for nothing, so this does not show that the head is no worse than the base. It needs a run on a link that
meets the protocol. The base ran with its own config and versions file through a copy of the script: `13ee848` refuses today's
`versions.toml` `layout` key. With that, the base does not follow the USDC.e transfers the candidate tracks.
