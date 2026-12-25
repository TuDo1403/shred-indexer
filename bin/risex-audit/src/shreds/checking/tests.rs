#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use alloy::{
    primitives::{Address, B256, Log, U256, Uint},
    sol_types::SolEvent,
};
use risex_abi::RisexEvents::{DepositedCollateral, PlaceOrder};
use risex_config::Emitters;
use risex_dapp::Exact;
use serde_json::json;

use super::{CheckArgs, CheckReport, Checker, Field, apply_frames, check, key};
use crate::ctx::TOKEN;
use risex_layout::layout::Layout;
use risex_layout::locate::{Step, locate};
use risex_layout::roots::Roots;
use risex_state::{
    book::Book,
    gaps::Gaps,
    state::{Contracts, Funding, Market, State},
};

const ALICE: Address = Address::repeat_byte(0xaa);
const T: Address = Address::repeat_byte(0x70);

fn contracts() -> Contracts {
    let c = Address::repeat_byte;
    Contracts {
        perps_manager: c(1),
        orders_manager: c(2),
        collateral_manager: c(3),
        collateral_limit_keeper: c(9),
        fee_manager: c(4),
        funding: c(5),
        account_registry: c(6),
        oracle: c(7),
        stork: c(8),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    }
}

fn start() -> State {
    let mut state = State::new(contracts());
    state.register(ALICE, 9);
    state.set_token_decimals(T, 6);
    state
}

fn inputs() -> (Roots, Layout, Emitters) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit");
    (
        Roots::load(Path::new(&format!("{dir}/roots.toml"))).unwrap(),
        Layout::load(Path::new(&format!("{dir}/layout/layout.json"))).unwrap(),
        Emitters::parse(&format!(
            "chain_id = 1\n[emitters]\ncollateral_manager = \"{:#x}\"\n",
            contracts().collateral_manager
        ))
        .unwrap(),
    )
}

/// Alice (user 9) deposits 5 tokens.
fn deposit() -> Log {
    let event = DepositedCollateral {
        payer: ALICE,
        receiver: ALICE,
        token: T,
        amount: U256::from(5_000_000),
    };
    Log {
        address: contracts().collateral_manager,
        data: event.encode_log_data(),
    }
}

/// The shred of block `block`, index `idx`, as the node sends it: the first shred of a block holds a deposit and
/// lists `words` of the collateral manager; any other holds nothing. Its time is
/// `1_000 + block`, so that a time read from the wrong shred shows.
fn shred(words: &[(U256, U256)], block: u64, idx: u32) -> serde_json::Value {
    let mut shred = json!({
        "blockNumber": block, "blockTimestamp": 1_000 + block, "shredIdx": idx, "transactions": [],
    });
    if idx == 0 {
        let log = deposit();
        let storage: serde_json::Map<_, _> = words
            .iter()
            .map(|(slot, word)| (format!("{slot:#x}"), json!(format!("{word:#x}"))))
            .collect();
        shred["transactions"] = json!([{
            "transaction": {"hash": format!("0x{}", "11".repeat(32)), "input": "0x"},
            "receipt": {"status": "0x1", "logs": [{
                "address": log.address,
                "topics": log.data.topics(),
                "data": log.data.data,
            }]},
        }]);
        shred["stateChanges"] = json!({
            format!("{:#x}", contracts().collateral_manager): {"storage": storage},
        });
    }
    shred
}

/// The frame line `record` writes for that shred.
fn frame(words: &[(U256, U256)], block: u64, idx: u32) -> String {
    json!({"params": {"result": shred(words, block, idx)}}).to_string()
}

/// Applies the first shred of block 101, listing `words`.
fn apply(checker: &mut Checker<'_>, words: &[(U256, U256)]) {
    let text = shred(words, 101, 0).to_string();
    checker
        .shred(&serde_json::from_str(&text).unwrap())
        .unwrap();
}

/// A broken recording is not a pass: a frame that is not JSON before the last line, or a shred that does not
/// follow, leaves part of it unchecked.
#[test]
fn a_broken_recording_fails() {
    let i = inputs();
    let (slot, word) = alice_balance(&i.0, &i.1);
    let good = frame(&[(slot, word)], 101, 0);
    let run = |text: &str| {
        let mut c = checker(&i);
        assert!(apply_frames(&mut c, text, (101, 0)).unwrap());
        c.finish().0
    };
    assert!(!run(&format!("{good}\n")).failed());
    // The recorder was stopped in the middle of its last line.
    assert!(!run(&format!("{good}\n{{\"params\":{{\"res")).failed());
    // A garbled line with a frame after it.
    let report = run(&format!("{good}\nnot json\n{}\n", frame(&[], 101, 1)));
    assert_eq!(report.unparsed, 1);
    assert!(report.failed());
    // A gap in the shred indexes ends the run.
    let report = run(&format!("{good}\n{}\n", frame(&[], 101, 5)));
    assert!(report.stopped.is_some() && report.failed());
}

/// The recorder writes a newline after every complete frame, so a last line that has one was recorded whole: when it
/// is not JSON, it is a frame that was not checked.
#[test]
fn a_complete_last_frame_that_is_not_json_fails() {
    let i = inputs();
    let (slot, word) = alice_balance(&i.0, &i.1);
    let mut c = checker(&i);
    let text = format!("{}\nnot json\n", frame(&[(slot, word)], 101, 0));
    assert!(apply_frames(&mut c, &text, (101, 0)).unwrap());
    let report = c.finish().0;
    assert_eq!(report.unparsed, 1);
    assert!(report.failed());
}

/// `check` reads the file by line: a shred frame the recorder wrote with a newline between its tokens is two lines
/// that are not JSON and no shred, and the one that ends with a newline is followed by a blank line that is not JSON.
/// `record` counts the same lines (`tests/shreds_record.rs`).
#[test]
fn a_frame_holding_a_newline_is_read_by_line() {
    let i = inputs();
    let (slot, word) = alice_balance(&i.0, &i.1);
    let whole = frame(&[(slot, word)], 101, 0);
    let (head, tail) = whole.split_at(whole.find("\"result\"").unwrap());
    let mut c = checker(&i);
    assert!(!apply_frames(&mut c, &format!("{head}\n{tail}\n"), (101, 0)).unwrap());
    assert_eq!(c.finish().0.unparsed, 2);
    let mut c = checker(&i);
    assert!(apply_frames(&mut c, &format!("{whole}\n\n"), (101, 0)).unwrap());
    assert_eq!(c.finish().0.unparsed, 1);
}

/// A malformed event of a contract of ours is a finding however many other contracts' logs that do not decode
/// follow it: the reducer's rows of them hold only the last thousand, and a mainnet block has more.
#[test]
fn a_malformed_event_is_found_among_many_unknown_logs() {
    let i = inputs();
    let log = |address: Address, topic: u8, data: &str| json!({"address": address, "topics": [format!("0x{}", format!("{topic:02x}").repeat(32))], "data": data});
    let deposit_topic = DepositedCollateral::SIGNATURE_HASH;
    let malformed = json!({
        "address": contracts().collateral_manager, "topics": [deposit_topic], "data": "0x01",
    });
    let tx = |logs: Vec<serde_json::Value>| {
        json!({
            "transaction": {"hash": format!("0x{}", "11".repeat(32)), "input": "0x"},
            "receipt": {"status": "0x1", "logs": logs},
        })
    };
    let others = (0..1_001)
        .map(|_| log(Address::repeat_byte(0x99), 9, "0x"))
        .collect();
    let text = json!({
        "blockNumber": 101, "blockTimestamp": 1_000, "shredIdx": 0,
        "transactions": [tx(vec![malformed]), tx(others)],
    })
    .to_string();
    let mut c = checker(&i);
    c.shred(&serde_json::from_str(&text).unwrap()).unwrap();
    let report = c.finish().0;
    assert_eq!(report.undecodable, 1);
    assert!(report.failed());
}

/// The slot of Alice's balance and the word the reducer holds after the deposit.
fn alice_balance(roots: &Roots, layout: &Layout) -> (U256, U256) {
    let path = [Step::Member("balance"), Step::Key(T.into_word()), key(9)];
    let at = locate(roots, layout, TOKEN, &path).unwrap();
    let mut state = start();
    state.apply_tx(&[deposit()]);
    (at.slot, state.balance(T, 9).into_raw())
}

fn checker<'a>(i: &'a (Roots, Layout, Emitters)) -> Checker<'a> {
    Checker::new(start(), 100, &i.0, &i.1, &i.2)
}

/// Every member of every kind of field has a place in the layout: a member that has none is never compared.
#[test]
fn the_layout_places_every_member() {
    let i = inputs();
    let mut c = checker(&i);
    let fields = [
        (Field::Position(1, 9), 6),
        (Field::Gaps(1, 9), 2),
        (Field::Balance(T, 9), 1),
        (Field::OpenInterest(1), 1),
    ];
    for (field, members) in fields {
        assert_eq!(c.members(field).len(), members, "{field:?}");
    }
    assert_eq!(c.report.fields_unlocated, 0);
}

#[test]
fn words_equal_to_the_state_differ_in_nothing() {
    let i = inputs();
    let (slot, word) = alice_balance(&i.0, &i.1);
    let mut c = checker(&i);
    apply(&mut c, &[(slot, word)]);
    let (report, diffs) = c.finish();
    assert_eq!(report.fields_compared, 1, "{report:?}");
    assert_eq!(report.fields_different, 0, "{report:?}");
    assert_eq!(report.fields_unlisted_changed, 0, "{report:?}");
    assert!(diffs.is_empty());
}

#[test]
fn a_wrong_word_is_one_named_difference() {
    let i = inputs();
    let (slot, word) = alice_balance(&i.0, &i.1);
    let mut c = checker(&i);
    apply(&mut c, &[(slot, word + U256::from(1))]);
    let (report, diffs) = c.finish();
    assert_eq!(report.fields_different, 1, "{report:?}");
    assert_eq!(diffs.len(), 1);
    assert_eq!(
        (diffs[0].field.as_str(), diffs[0].kind.as_str()),
        ("balance", "different")
    );
}

#[test]
fn a_changed_field_the_shred_does_not_list_is_found() {
    let i = inputs();
    let mut c = checker(&i);
    apply(&mut c, &[]);
    let (report, diffs) = c.finish();
    assert_eq!(report.fields_unlisted_changed, 1, "{report:?}");
    assert_eq!(diffs[0].kind, "unlisted");
}

#[test]
fn a_slot_no_field_reaches_is_counted() {
    let i = inputs();
    let (slot, word) = alice_balance(&i.0, &i.1);
    let mut c = checker(&i);
    let stray = (U256::from(0x1234_5678_u64), U256::from(1));
    apply(&mut c, &[(slot, word), stray]);
    let (report, _) = c.finish();
    assert_eq!(report.slots_not_attributed, 1, "{report:?}");
    assert_eq!(report.fields_different, 0, "{report:?}");
}

/// A shred whose frame has no `stateChanges` gives its marks up, as the live run does (`Exact::give_up`): the gaps
/// the state held before the mark are no prior for it, so it is left and counted, not settled from them.
#[test]
fn a_shred_without_state_changes_gives_up_its_marks() {
    let i = inputs();
    let c = contracts();
    let mut state = start();
    state.set_market(
        1,
        Market {
            step_size: 1_000_000_000_000_000,
            step_price: 10_000_000_000_000,
            max_leverage: 20,
            maintenance_margin_factor: U256::ZERO,
            quote_token: T,
            open_interest: 0,
            funding: Funding::default(),
        },
    );
    state.set_book(1, Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0));
    state.seed_gaps(1, 9, Gaps { bid: 3, ask: 4 });
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit");
    let exact = Exact::load(
        Path::new(&format!("{dir}/roots.toml")),
        Path::new(&format!("{dir}/layout/layout.json")),
        c,
    )
    .unwrap();
    let mut checker = Checker::new(state, 100, &i.0, &i.1, &i.2).with_exact(exact);
    // Alice's resting placement in market 1, which has a book and no oracle: it marks her gaps.
    let mut event = PlaceOrder {
        protocol: c.perps_manager,
        marketId: 1,
        orderId: Uint::from((9u64 << 2) | 1),
        ..Default::default()
    };
    event.orderParams.sizeSteps = 2;
    event.orderParams.priceTicks = Uint::from(103 * 100_000u32);
    let log = Log {
        address: c.orders_manager,
        data: event.encode_log_data(),
    };
    let text = json!({
        "blockNumber": 101, "blockTimestamp": 1_000, "shredIdx": 0,
        "transactions": [{
            "transaction": {"hash": format!("0x{}", "11".repeat(32)), "from": ALICE},
            "receipt": {"status": "0x1", "logs": [{
                "address": log.address, "topics": log.data.topics(), "data": log.data.data,
            }]},
        }],
    })
    .to_string();
    checker
        .shred(&serde_json::from_str(&text).unwrap())
        .unwrap();
    let report = checker.finish().0;
    assert_eq!(report.marks.get("RestingGap"), Some(&1), "{report:?}");
    assert_eq!(
        (
            report.exact_patched,
            report.exact_unpatched,
            report.exact_from_prior
        ),
        (0, 1, 0),
        "{report:?}"
    );
}

/// The hash `--out-hash` gives in these tests.
const HASH: B256 = B256::repeat_byte(7);

/// Runs `check --out-snapshot` over the shreds `at`, whose frames list no words, from a snapshot of block 100 in `dir`.
/// Returns the result and where the snapshot would be written (`dir/end.snap`); the check's files go to `dir/out`.
fn check_to_snapshot(dir: &Path, at: &[(u64, u32)]) -> (eyre::Result<CheckReport>, PathBuf) {
    let audit = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit");
    let config = dir.join("config.toml");
    std::fs::write(
        &config,
        format!(
            "chain_id = 1\n[emitters]\ncollateral_manager = \"{:#x}\"\n",
            contracts().collateral_manager
        ),
    )
    .unwrap();
    let snapshot = dir.join("in.snap");
    let reducer = risex_state::reducer_version();
    rise_store::write(&snapshot, &reducer, 1, 100, B256::ZERO, 1_000, &start()).unwrap();
    let frames = dir.join("frames");
    std::fs::create_dir(&frames).unwrap();
    let lines: Vec<_> = at.iter().map(|&(b, i)| frame(&[], b, i)).collect();
    std::fs::write(frames.join("frames.jsonl"), lines.join("\n") + "\n").unwrap();
    let out_snapshot = dir.join("end.snap");
    let report = check(&CheckArgs {
        config,
        roots: format!("{audit}/roots.toml").into(),
        layout: format!("{audit}/layout/layout.json").into(),
        snapshot,
        frames,
        out: dir.join("out"),
        patch: false,
        out_snapshot: Some(out_snapshot.clone()),
        out_hash: Some(HASH),
    });
    (report, out_snapshot)
}

/// Shreds carry no end-of-block mark, so the last block of a recording may be cut: the snapshot is the state at the end
/// of the block before it, under that block's number, hash and time. Block 102 is cut here, and it deposits again.
#[test]
fn the_snapshot_is_of_the_last_block_the_recording_holds_whole() {
    let i = inputs();
    let dir = tempfile::tempdir().unwrap();
    let (report, snapshot) = check_to_snapshot(dir.path(), &[(101, 0), (102, 0), (102, 1)]);
    assert_eq!(report.unwrap().shreds, 3);
    let (header, state) =
        rise_store::read::<State>(&snapshot, &risex_state::reducer_version()).unwrap();
    assert_eq!(
        (header.block, header.block_hash, header.timestamp),
        (101, HASH, 1_101)
    );
    // One deposit: block 101's. Block 102's is in the cut block.
    assert_eq!(state.balance(T, 9).into_raw(), alice_balance(&i.0, &i.1).1);
}

/// A recording whose only block is the cut one holds no whole block: no snapshot, and nothing else written.
#[test]
fn a_recording_with_no_whole_block_refuses_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (report, snapshot) = check_to_snapshot(dir.path(), &[(101, 0), (101, 1)]);
    let error = report.unwrap_err().to_string();
    assert!(error.contains("no whole block"), "{error}");
    assert!(!snapshot.exists() && !dir.path().join("out").exists());
}

/// A check that stops (a gap in the shreds) before the last block has no state that ends the block before it: no
/// snapshot is written, and nothing of one is left (no temporary file, no lock held), but the check's report, which
/// says why it stopped, is returned and written, and it fails.
#[test]
fn a_check_that_stops_before_its_last_block_writes_no_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (report, snapshot) = check_to_snapshot(dir.path(), &[(101, 0), (101, 5), (102, 0)]);
    let report = report.unwrap();
    assert!(
        report
            .stopped
            .as_deref()
            .unwrap()
            .contains("does not follow")
    );
    assert!(report.failed());
    assert!(!snapshot.exists());
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("end.snap"))
        .collect();
    // The lock file may stay; the lock must not be held.
    assert!(
        names.iter().all(|name| name == "end.snap.lock"),
        "{names:?}"
    );
    drop(rise_store::FileLock::acquire(&dir.path().join("end.snap.lock")).unwrap());
    let written = std::fs::read_to_string(dir.path().join("out/report.json")).unwrap();
    assert!(written.contains("does not follow"), "{written}");
}

/// A `--out` that cannot be made is refused before the frames are applied, or the run is lost after them: the frames
/// here start at block 102, so applying them from the snapshot's block 100 would fail on that instead.
#[test]
fn an_out_that_cannot_be_made_is_refused_before_the_frames_are_applied() {
    let dir = tempfile::tempdir().unwrap();
    let audit = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit");
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "chain_id = 1\n[emitters]\ncollateral_manager = \"{:#x}\"\n",
            contracts().collateral_manager
        ),
    )
    .unwrap();
    let snapshot = dir.path().join("in.snap");
    let reducer = risex_state::reducer_version();
    rise_store::write(&snapshot, &reducer, 1, 100, B256::ZERO, 1_000, &start()).unwrap();
    let frames = dir.path().join("frames");
    std::fs::create_dir(&frames).unwrap();
    std::fs::write(frames.join("frames.jsonl"), frame(&[], 102, 0) + "\n").unwrap();
    let file = dir.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    let out = file.join("out");
    let error = check(&CheckArgs {
        config,
        roots: format!("{audit}/roots.toml").into(),
        layout: format!("{audit}/layout/layout.json").into(),
        snapshot,
        frames,
        out: out.clone(),
        patch: false,
        out_snapshot: None,
        out_hash: None,
    })
    .unwrap_err();
    let said = format!("{error:#}");
    assert!(
        said.contains(&format!("creating {}", out.display())),
        "{said}"
    );
}
