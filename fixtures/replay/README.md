# The replay fixture

100 recorded mainnet blocks (26,946,853 to 26,946,952: 13,023 transactions with a log of a tracked contract,
62,146 logs) and the state before and after them, small enough for git. The benchmarks of the reducer, the
orderer and the log codec read it, and `crates/risex/risex-dapp/tests/history_fixture.rs` replays it in CI.

It is a log directory, so `History::open` and `Reader::open` read it as they read any other:

| File | What |
|---|---|
| `anchors/26946852.snap` | the state as of block 26,946,852, imported from the chain |
| `segments/26946853-26946952.rxl` | the 100 blocks as one sealed event-log segment |
| `end.snap.zst` | the state after block 26,946,952, zstd-compressed; not part of the log layout |

The end state is kept as a snapshot and compared as a state. A hash of its bytes would not do: a snapshot's
bytes follow the iteration order of the state's hash maps, so two encodings of the same state differ.

## How it was made

From `recordings/replay-26946853` (git-ignored: the start snapshot and 1,000 recorded blocks), with the
binaries of commit `2190085`:

```bash
risex-audit log pack --config config/mainnet.toml --dir recordings/replay-26946853/blocks \
  --from 26946853 --to 26946952 --log fixtures/replay --segment-blocks 100
rm fixtures/replay/open.rxl    # the empty open segment the packer leaves
risex-audit history anchor --log fixtures/replay --snapshot recordings/replay-26946853/start.snap
risex-audit shadow --snapshot recordings/replay-26946853/start.snap --dir recordings/replay-26946853/blocks \
  --from 26946853 --to 26946952 --out-snapshot end.snap --out shadow-out
zstd -19 end.snap -o fixtures/replay/end.snap.zst
```

Check: `risex-audit history state-at --log fixtures/replay --block 26946952 --out-snapshot at.snap`, then
`risex-audit diff-snapshots --out diff.jsonl at.snap end.snap`: 0 different.

The anchor and the end state were made again at contracts v0.1.31 (plan 39), when the reducer string
changed: the recording's `start.snap` is the older reducer's, so the anchor was imported again from the archive
node at the same block, and the end state is its shadow replay over the same recorded blocks. The segment is
unchanged. The commands:

```bash
risex-audit bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json \
  --rpc https://archive.rpc.risechain.com --block 26946852 --out start.snap
risex-audit shadow --snapshot start.snap --dir recordings/replay-26946853/blocks \
  --from 26946853 --to 26946952 --out-snapshot end.snap --out shadow-out
git rm fixtures/replay/anchors/26946852.snap
risex-audit history anchor --log fixtures/replay --snapshot start.snap
zstd -19 end.snap -o fixtures/replay/end.snap.zst
```

Checks: the shadow replay has 0 errors; `end.snap` against a fresh import at block 26,946,952
(`risex-audit diff-snapshots`): 0 different; `history state-at` at 26,946,952 against `end.snap`: 0 different.

The fixture was made again at state revision 6 (the manager's limits and token balances), which refuses the
revision-5 anchor and changes the tracked contracts: the keeper and the collateral token. The segment is packed
again from the recordings with the new config (62,154 logs, 8 more: the token's transfers), the anchor is
imported again at block 26,946,852 with the manager's balance, the keeper's policy and the global bucket, and the
end state is its shadow replay (0 errors):

```bash
risex-audit log pack --config config/mainnet.toml --dir recordings/replay-26946853/blocks \
  --from 26946853 --to 26946952 --log new --segment-blocks 100    # then new/segments/* replaces the segment
risex-audit bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json \
  --rpc https://archive.rpc.risechain.com --block 26946852 --out start.snap
risex-audit shadow --snapshot start.snap --log new --from 26946853 --to 26946952 --out-snapshot end.snap --out shadow-out
```

Checks: `end.snap` against a fresh import at block 26,946,952 (`risex-audit diff-snapshots`): 0 different in
every area, the limits included (the manager's balance moved by the 300 USDC withdrawal of block 26,946,876);
`history state-at` at 26,946,952 against `end.snap`: 0 different.

## When it must be made again

When `STATE_REVISION` or the log's `FORMAT` changes, the files no longer read: make them again from the
recordings with the new binaries. When the reducer's results change on purpose, only `end.snap.zst` changes;
say why in the commit.
