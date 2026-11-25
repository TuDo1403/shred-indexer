//! The plugin's two halves: what is extracted of a state, and what the worker makes of the frames: each user's
//! time-weighted balance, and the two files it ends with.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, B256, I256, U256};
use rise_plugin::{At, Effects, Frame, Keys, Plugin, TxView, Worker};
use rise_source::TxLogs;
use risex_airdrop::{
    Airdrop, AirdropRecord, AirdropWorker,
    merkle::{Tree, leaf, verify},
};
use risex_dapp::Risex;
use risex_state::{state::State, touched::Touched};

/// The address of user `user` in these tests.
fn account(user: u32) -> Address {
    Address::left_padding_from(&user.to_be_bytes())
}

fn record(user: u32, balance: u64) -> Frame<AirdropRecord> {
    Frame::Record(AirdropRecord {
        user,
        account: Some(account(user)),
        balance: U256::from(balance),
    })
}

const fn time(block: u64) -> Frame<AirdropRecord> {
    Frame::Time { block, ts: 0 }
}

/// A worker that has taken the frames.
fn fed(frames: impl IntoIterator<Item = Frame<AirdropRecord>>) -> AirdropWorker {
    let mut worker = AirdropWorker::default();
    let mut fx = Effects::default();
    for frame in frames {
        worker.on(frame, &mut fx);
    }
    worker
}

/// The amount of `user`, if it is in the list.
fn amount(worker: &AirdropWorker, user: u32) -> Option<U256> {
    worker
        .amounts()
        .into_iter()
        .find(|(address, _)| *address == account(user))
        .map(|(_, amount)| amount)
}

#[test]
fn an_amount_is_the_balance_at_the_end_of_each_block_summed_and_divided_by_the_blocks() {
    // The records before a block's time are what the block ended with: user 1 held 100 in block 10, and 300 in the
    // three after it; user 2 held nothing in block 10 and 50 in the three after it.
    let worker = fed([
        Frame::Reset,
        record(1, 100),
        Frame::Commit(At::default()),
        time(10),
        record(1, 300),
        record(2, 50),
        Frame::Commit(At::default()),
        time(11),
        time(12),
        time(13),
    ]);
    assert_eq!(amount(&worker, 1), Some(U256::from(1_000 / 4)));
    // 150 over 4 blocks, rounded down.
    assert_eq!(amount(&worker, 2), Some(U256::from(37)));
}

#[test]
fn what_a_user_held_at_the_start_counts_from_the_first_block_whatever_changed_in_it() {
    // The start's balance is replaced by what the first block ended with: 700 is block 10's balance, not 100's.
    let worker = fed([
        Frame::Reset,
        record(1, 100),
        Frame::Commit(At::default()),
        record(1, 600),
        record(1, 700),
        Frame::Commit(At::default()),
        time(10),
    ]);
    assert_eq!(amount(&worker, 1), Some(U256::from(700)));
    // Unchanged from the start, a balance counts in every block.
    let worker = fed([Frame::Reset, record(1, 90), time(10), time(11), time(12)]);
    assert_eq!(amount(&worker, 1), Some(U256::from(90)));
}

#[test]
fn a_user_who_comes_later_is_zero_before_and_a_zero_amount_is_left_out() {
    let worker = fed([
        Frame::Reset,
        time(10),
        record(1, 4),
        time(11),
        time(12),
        time(13),
    ]);
    // 4 for three of four blocks is 3.
    assert_eq!(amount(&worker, 1), Some(U256::from(3)));
    // 3 for one of four blocks is 0.75: nothing, and the user is not in the list.
    let worker = fed([
        Frame::Reset,
        time(10),
        time(11),
        time(12),
        record(1, 3),
        time(13),
    ]);
    assert_eq!(amount(&worker, 1), None);
    assert!(worker.amounts().is_empty());
}

#[test]
fn a_user_whose_account_is_known_late_counts_from_the_first_balance_and_one_with_none_is_left_out()
{
    let nameless = |user, balance: u64| {
        Frame::Record(AirdropRecord {
            user,
            account: None,
            balance: U256::from(balance),
        })
    };
    let worker = fed([
        Frame::Reset,
        nameless(1, 40),
        nameless(2, 40),
        time(10),
        record(1, 40),
        time(11),
    ]);
    assert_eq!(amount(&worker, 1), Some(U256::from(40)));
    // No address to give it to.
    assert_eq!(amount(&worker, 2), None);
    assert_eq!(worker.amounts().len(), 1);
}

#[test]
fn the_sum_does_not_overflow_a_uint256() {
    // 2^255 - 1 over 2^40 blocks: the sum is far past 2^256, and the average is the balance.
    let balance = (U256::from(1) << 255) - U256::from(1);
    let mut worker = AirdropWorker::default();
    let mut fx = Effects::default();
    worker.on(
        Frame::Record(AirdropRecord {
            user: 1,
            account: Some(account(1)),
            balance,
        }),
        &mut fx,
    );
    worker.on(time(1), &mut fx);
    worker.on(time(1 << 40), &mut fx);
    assert_eq!(amount(&worker, 1), Some(balance));
}

#[test]
fn a_reset_forgets_everything_and_the_list_is_in_address_order() {
    let worker = fed([
        record(9, 10),
        time(1),
        Frame::Reset,
        record(5, 10),
        record(3, 10),
        record(7, 10),
        time(20),
    ]);
    let addresses: Vec<_> = worker.amounts().into_iter().map(|(a, _)| a).collect();
    assert_eq!(addresses, [account(3), account(5), account(7)]);
}

/// The two files of a worker that has taken `frames`, read back.
fn finished(
    frames: impl IntoIterator<Item = Frame<AirdropRecord>>,
) -> (serde_json::Value, Vec<serde_json::Value>) {
    let out = tempfile::tempdir().unwrap();
    fed(frames).finish(out.path()).unwrap();
    let root = std::fs::read_to_string(out.path().join("root.json")).unwrap();
    let proofs = std::fs::read_to_string(out.path().join("proofs.jsonl")).unwrap();
    (
        serde_json::from_str(&root).unwrap(),
        proofs
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
    )
}

#[test]
fn the_files_hold_the_root_the_total_the_count_and_a_proof_for_each_user_by_address() {
    let (root, proofs) = finished([
        Frame::Reset,
        record(30, 1_000),
        record(10, 2_000),
        record(20, 3),
        record(40, 5_000),
        time(1),
        time(2),
    ]);
    // User 20's 3 over two blocks is 3, and each of the others holds its balance in both.
    let want = [(10, 2_000_u64), (20, 3), (30, 1_000), (40, 5_000)];
    let addresses: Vec<_> = proofs.iter().map(|p| p["address"].clone()).collect();
    assert_eq!(
        addresses,
        want.iter()
            .map(|(user, _)| format!("{:#x}", account(*user)))
            .collect::<Vec<_>>()
    );
    assert_eq!(root["count"], 4);
    assert_eq!(root["total"], "8003");
    let tree = Tree::new(want.map(|(user, amount)| (account(user), U256::from(amount)))).unwrap();
    assert_eq!(root["root"], format!("{:#x}", tree.root()));
    for (line, (user, amount)) in proofs.iter().zip(want) {
        // Amounts are decimal strings: they are uint256.
        assert_eq!(line["amount"], amount.to_string());
        let proof: Vec<B256> = line["proof"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node.as_str().unwrap().parse().unwrap())
            .collect();
        assert!(verify(
            &proof,
            tree.root(),
            leaf(account(user), U256::from(amount))
        ));
    }
}

#[test]
fn an_amount_past_a_u64_is_written_whole_in_decimal() {
    let big = U256::from(10).pow(U256::from(30));
    let (root, proofs) = finished([
        Frame::Reset,
        Frame::Record(AirdropRecord {
            user: 1,
            account: Some(account(1)),
            balance: big,
        }),
        time(1),
    ]);
    assert_eq!(proofs[0]["amount"], big.to_string());
    assert_eq!(root["total"], big.to_string());
    assert_eq!(proofs[0]["proof"], serde_json::json!([]));
    assert_eq!(root["root"], format!("{:#x}", leaf(account(1), big)));
}

#[test]
fn with_no_user_to_commit_to_it_says_so_and_writes_no_root() {
    let out = tempfile::tempdir().unwrap();
    let error = fed([Frame::Reset, time(1), time(2)])
        .finish(out.path())
        .unwrap_err();
    assert!(error.to_string().contains("no user"), "{error}");
    assert!(!out.path().join("root.json").exists());
}

fn option(text: &str) -> Result<Airdrop, String> {
    Airdrop::from_options(Some(text))
}

#[test]
fn the_option_is_the_token_and_anything_else_is_refused_naming_it() {
    let token = "0xe436820ba0c69702c1d3e601d421c0ef38262739";
    assert_eq!(
        option(&format!("token={token}")).unwrap().token(),
        token.parse::<Address>().unwrap()
    );
    for bad in [
        "token=",
        "token=nothing",
        "token=0x1234",
        &format!("token={token},token={token}"),
    ] {
        assert!(option(bad).unwrap_err().contains("token"), "{bad}");
    }
    assert!(Airdrop::from_options(None).unwrap_err().contains("token"));
    let unknown = option(&format!("token={token},speed=3")).unwrap_err();
    assert!(
        unknown.contains("speed") && unknown.contains("token"),
        "{unknown}"
    );
    assert!(option("0xe436").unwrap_err().contains("token"));
}

/// A plugin for the fixture's token, and the fixture's state: it holds one token's balances.
fn started() -> (Airdrop, State, Address, Vec<AirdropRecord>) {
    let state = risex_testkit::replay_state();
    let tokens: Vec<_> = state.balance_tokens().collect();
    let [token] = tokens[..] else {
        panic!("{tokens:?}")
    };
    let mut airdrop = option(&format!("token={token:#x}")).unwrap();
    let mut all = Vec::new();
    Plugin::<Risex>::full(&mut airdrop, &state, &Keys::all(), &mut all);
    (airdrop, state, token, all)
}

/// Notes a transaction that touched `users`, then extracts.
fn extracted(airdrop: &mut Airdrop, state: &State, users: &[u32]) -> Vec<AirdropRecord> {
    let logs = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs: Vec::new(),
    };
    let touched = Touched {
        users: users.to_vec(),
        ..Touched::default()
    };
    let view = TxView::<Risex> {
        at: At::default(),
        logs: &logs,
        touched: &touched,
        failed: false,
    };
    Plugin::<Risex>::note(airdrop, &view);
    let mut out = Vec::new();
    Plugin::<Risex>::extract(airdrop, state, &mut out);
    out
}

#[test]
fn the_full_set_is_every_holder_of_the_token_with_its_account_and_a_balance_of_zero_or_more() {
    let (_, state, token, all) = started();
    let held: Vec<_> = state.balances().filter(|((t, _), _)| *t == token).collect();
    assert_eq!(all.len(), held.len());
    assert!(all.len() > 10_000, "{}", all.len());
    let mut negative = 0;
    for ((_, user), balance) in held {
        let got = all.iter().find(|r| r.user == user).unwrap();
        assert_eq!(got.account, state.account(user));
        // A balance below zero is a debt, not a share of the airdrop.
        negative += usize::from(balance.is_negative());
        assert_eq!(
            got.balance,
            if balance.is_negative() {
                U256::ZERO
            } else {
                balance.into_raw()
            }
        );
    }
    assert!(negative > 0, "the fixture holds a balance below zero");
}

#[test]
fn a_flush_says_the_balance_of_each_user_the_transactions_touched_once() {
    let (mut airdrop, mut state, token, all) = started();
    let (a, b) = (all[0].user, all[1].user);
    // Nothing is said of what nothing touched.
    assert!(extracted(&mut airdrop, &state, &[]).is_empty());
    state.set_balance(token, a, I256::try_from(5_000_000_i64).unwrap());
    let mut got = extracted(&mut airdrop, &state, &[a, b, a]);
    got.sort_by_key(|r| r.user);
    let mut want = vec![(a, U256::from(5_000_000)), (b, all[1].balance)];
    want.sort_by_key(|(user, _)| *user);
    assert_eq!(
        got.iter().map(|r| (r.user, r.balance)).collect::<Vec<_>>(),
        want
    );
    // Said once: the next flush has nothing noted.
    assert!(extracted(&mut airdrop, &state, &[]).is_empty());
}
