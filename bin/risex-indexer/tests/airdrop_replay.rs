//! The airdrop over the replay fixture: the amounts a replay writes equal a pass that reads every user's balance of the
//! token after every block, every proof verifies against the root, and `run` and `serve` will not take the plugin.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{collections::BTreeMap, path::Path};

use alloy::primitives::{Address, B256, U256, U512};
use rise_history::apply_block_with;
use rise_plugin::Dapp;
use risex_airdrop::merkle::{Tree, leaf, verify};
use risex_dapp::{Risex, history::LABELS};
use risex_testkit::{FIRST, replay_fixture};

fn fixture() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ))
}

/// The collateral token of the fixture's config: the one `[tokens]` lists.
fn token() -> Address {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mainnet.toml");
    let tokens = risex_config::Emitters::load(Path::new(config))
        .unwrap()
        .token_decimals();
    let [token] = tokens.keys().copied().collect::<Vec<_>>()[..] else {
        panic!("{tokens:?}")
    };
    token
}

/// What the definition says, read straight off the state: every block of `from..=to` counts each user's balance of the
/// token after it, a balance below zero as zero, and the amount is the sum over the number of blocks, rounded down.
/// The state is carried through the fixture's blocks from the first, with no host and no plugin.
fn brute_force(token: Address, from: u64, to: u64) -> BTreeMap<Address, U256> {
    let (state, blocks) = replay_fixture(100);
    let mut risex = Risex::new(state);
    let mut sums = std::collections::HashMap::<u32, U512>::new();
    for block in &blocks {
        apply_block_with(&mut risex, block, None, |risex, tx| {
            let errors = risex.apply(block.number, block.timestamp, tx, None).errors;
            assert_eq!(errors, 0, "block {}", block.number);
        });
        if (from..=to).contains(&block.number) {
            for ((held, user), balance) in risex.state.balances() {
                if held == token && !balance.is_negative() {
                    *sums.entry(user).or_default() += U512::from(balance.into_raw());
                }
            }
        }
    }
    let blocks = U512::from(to - from + 1);
    sums.into_iter()
        .filter_map(|(user, sum)| {
            let amount = U256::saturating_from(sum / blocks);
            (!amount.is_zero()).then(|| (risex.state.account(user).unwrap(), amount))
        })
        .collect()
}

/// A line of `proofs.jsonl`: the address, the amount and the proof.
type Line = (Address, U256, Vec<B256>);

/// A replay of `from..=to` with the airdrop on `token`: the `(address, amount, proof)` lines, the root document, and the
/// files' names.
fn replay(token: Address, from: u64, to: u64) -> (serde_json::Value, Vec<Line>, tempfile::TempDir) {
    let out = tempfile::tempdir().unwrap();
    let given = [format!("airdrop:token={token:#x}")];
    let plugins = risex_indexer::plugins::for_replay(&given, out.path()).unwrap();
    let report =
        rise_engine::replay::replay::<Risex>(fixture(), LABELS, from, to, plugins, out.path())
            .unwrap();
    assert!(report.healthy(), "{report:?}");
    let root = std::fs::read_to_string(out.path().join("root.json")).unwrap();
    let proofs = std::fs::read_to_string(out.path().join("proofs.jsonl")).unwrap();
    let lines = proofs
        .lines()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            (
                line["address"].as_str().unwrap().parse().unwrap(),
                U256::from_str_radix(line["amount"].as_str().unwrap(), 10).unwrap(),
                line["proof"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|node| node.as_str().unwrap().parse().unwrap())
                    .collect(),
            )
        })
        .collect();
    (serde_json::from_str(&root).unwrap(), lines, out)
}

/// The replay's lines against the pass: the same users with the same amounts, in order of address, every proof good
/// against the root, and the root the tree of the pass's amounts. Returns the number of users and the total.
fn agree(from: u64, to: u64) -> (usize, U512) {
    let token = token();
    let want = brute_force(token, from, to);
    let (root, lines, _out) = replay(token, from, to);
    let got: BTreeMap<_, _> = lines.iter().map(|(a, n, _)| (*a, *n)).collect();
    assert_eq!(got.len(), lines.len(), "an address twice");
    assert!(want.len() > 1_000, "{}", want.len());
    assert_eq!(got, want);
    assert!(
        lines.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "ordered by address, ascending"
    );
    let tree = Tree::new(want.iter().map(|(a, n)| (*a, *n))).unwrap();
    assert_eq!(root["root"], format!("{:#x}", tree.root()));
    let total: U512 = want.values().map(|amount| U512::from(*amount)).sum();
    assert_eq!(root["total"], total.to_string());
    assert_eq!(root["count"], want.len());
    for (address, amount, proof) in &lines {
        assert!(verify(proof, tree.root(), leaf(*address, *amount)));
    }
    (want.len(), total)
}

#[test]
fn the_amounts_of_a_replay_equal_a_pass_that_reads_every_balance_at_every_block() {
    let (users, total) = agree(FIRST, FIRST + 99);
    eprintln!("whole range: {users} users, total {total}");
}

/// A range that begins after the fixture's first block, from the state history holds before it.
#[test]
fn a_range_in_the_middle_averages_over_its_own_blocks() {
    let (users, total) = agree(FIRST + 30, FIRST + 59);
    eprintln!("middle range: {users} users, total {total}");
}

#[test]
fn a_token_nobody_holds_ends_the_replay_saying_so_and_a_missing_token_is_refused_before_it_starts()
{
    let out = tempfile::tempdir().unwrap();
    let given = [format!("airdrop:token={:#x}", Address::repeat_byte(0x42))];
    let plugins = risex_indexer::plugins::for_replay(&given, out.path()).unwrap();
    let error = rise_engine::replay::replay::<Risex>(
        fixture(),
        LABELS,
        FIRST,
        FIRST + 4,
        plugins,
        out.path(),
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("no user"), "{error:#}");
    assert!(!out.path().join("root.json").exists());
    let refused = risex_indexer::plugins::for_replay(&["airdrop".to_owned()], out.path())
        .err()
        .unwrap();
    assert!(refused.to_string().contains("token"), "{refused}");
}

fn shred_indexer() -> std::process::Command {
    std::process::Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
}

/// The command, as a process: the files are written, and `run` and `serve` refuse the plugin by name.
#[test]
fn the_replay_command_writes_the_files_and_run_and_serve_refuse_the_plugin() {
    let out = tempfile::tempdir().unwrap();
    let spec = format!("airdrop:token={:#x}", token());
    let ran = shred_indexer()
        .args(["replay", "--log"])
        .arg(fixture())
        .args([
            "--from",
            &FIRST.to_string(),
            "--to",
            &(FIRST + 9).to_string(),
        ])
        .args(["--plugin", &spec, "--out"])
        .arg(out.path())
        .output()
        .unwrap();
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let root: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.path().join("root.json")).unwrap()).unwrap();
    assert!(root["count"].as_u64().unwrap() > 1_000, "{root}");

    for args in [["run", "--plugin"], ["serve", "--plugins-enabled"]] {
        let refused = shred_indexer().args(args).arg(&spec).output().unwrap();
        assert!(!refused.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains("airdrop") && stderr.contains("replay-only"),
            "{args:?}: {stderr}"
        );
    }
}
