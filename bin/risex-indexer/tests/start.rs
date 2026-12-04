//! Choosing where a run starts: the indexer's own snapshot, or what the event log can reach.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Mutex},
    thread,
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    providers::RootProvider,
    sol_types::SolEvent,
};
use common::{ALICE, CM, TOKEN, config, imported_config, run_start, start_from, state};
use rise_history::{Coverage, add_anchor, apply_block, record_stop};
use rise_log::{LoggedBlock, Meta, OpenSegment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::DepositedCollateral;
use risex_dapp::Risex;
use risex_import::state::ImportReport;
use risex_indexer::{
    import::{ImportAt, ImportFiles, Next, import_at_tip, save_and_start, start_or_import},
    start::{Located, StartFrom, Unusable, find_start, locate},
};
use risex_state::state::State;

/// Block `number`: one deposit of ALICE, of an amount that depends on the number.
fn block(number: u64) -> Block {
    let event = DepositedCollateral {
        payer: ALICE,
        receiver: ALICE,
        token: TOKEN,
        amount: U256::from(number * 1_000),
    };
    Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: vec![TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(0x40),
            from: ALICE,
            first_log_index: 0,
            logs: vec![Log {
                address: CM,
                data: event.encode_log_data(),
            }],
        }],
    }
}

fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    }
}

/// Seals blocks `first..=last` as a segment of the log in `dir`.
fn log(dir: &Path, first: u64, last: u64) {
    let mut open = OpenSegment::open(dir, &meta()).unwrap();
    for number in first..=last {
        open.append(&LoggedBlock::from_block(&block(number), &meta().tracked))
            .unwrap();
    }
    open.seal(3).unwrap();
}

/// The state after blocks `first..=last` applied to `state()`.
fn replayed(first: u64, last: u64) -> State {
    let mut risex = Risex::new(state());
    for number in first..=last {
        assert!(apply_block(&mut risex, &block(number), None).is_none());
    }
    risex.state
}

/// Writes `state` as the snapshot of `number` at `path`.
fn snapshot(path: &Path, number: u64, state: &State) {
    let b = block(number);
    rise_store::write(
        path,
        &risex_state::reducer_version(),
        4153,
        number,
        b.hash,
        b.timestamp,
        state,
    )
    .unwrap();
}

/// A token a config lists and a state may or may not follow.
const DAI: Address = Address::repeat_byte(0x71);

/// [`state`] as an import under a config that also lists [`DAI`] leaves it.
fn state_with_dai() -> State {
    let mut state = state();
    state.set_token_decimals(DAI, 18);
    state
}

/// A log directory holding blocks 101 to 120 and the anchor at 100, a state of `anchor`.
fn history_from(anchor: &State) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    log(dir.path(), 101, 120);
    let file = dir.path().join("anchor.snap");
    snapshot(&file, 100, anchor);
    add_anchor::<Risex>(dir.path(), &file).unwrap();
    dir
}

/// A log directory holding blocks 101 to 120 and the anchor at 100.
fn history() -> tempfile::TempDir {
    history_from(&state())
}

/// A log directory holding blocks 101 to 120 in its open segment alone, with the anchor at 100. The writer makes
/// `segments` before the open segment, so no run leaves a log like this one: it was damaged by hand.
fn open_only() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
    for number in 101..=120 {
        open.append(&LoggedBlock::from_block(&block(number), &meta().tracked))
            .unwrap();
    }
    drop(open);
    fs::remove_dir(dir.path().join(rise_log::SEGMENTS_DIR)).unwrap();
    let anchor = dir.path().join("anchor.snap");
    snapshot(&anchor, 100, &state());
    add_anchor::<Risex>(dir.path(), &anchor).unwrap();
    dir
}

fn anchors(dir: &Path) -> Vec<u64> {
    Coverage::load(dir).unwrap().anchors().to_vec()
}

#[test]
fn with_only_an_own_snapshot_it_is_taken_and_becomes_an_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let (own, log) = (dir.path().join("own.snap"), dir.path().join("log"));
    snapshot(&own, 105, &replayed(101, 105));
    let start = start_from(Some(&own), Some(&log));
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (105, StartFrom::Own, 0)
    );
    assert_eq!(start.state, replayed(101, 105));
    assert_eq!(anchors(&log), [105]);
}

#[test]
fn with_no_log_the_own_snapshot_is_taken_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &replayed(101, 105));
    let start = start_from(Some(&own), None);
    assert_eq!((start.header.block, start.from), (105, StartFrom::Own));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn history_ahead_of_the_own_snapshot_is_taken() {
    let dir = history();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &replayed(101, 105));
    let start = start_from(Some(&own), Some(dir.path()));
    // The replay continues from the own snapshot: 15 blocks, not the 20 since the anchor.
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 15)
    );
    assert_eq!(start.header.block_hash, block(120).hash);
    assert_eq!(start.header.timestamp, block(120).timestamp);
    assert_eq!(start.header.chain_id, 4153);
    assert_eq!(start.state, replayed(101, 120));
    // The own snapshot is inside a range: the log reproduces it, so it is not kept as an anchor.
    assert_eq!(anchors(dir.path()), [100]);
}

#[test]
fn history_alone_starts_from_the_end_of_the_log() {
    let dir = history();
    let start = start_from(None, Some(dir.path()));
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 20)
    );
    assert_eq!(start.state, replayed(101, 120));
}

#[test]
fn an_own_snapshot_at_the_logs_end_is_taken_and_needs_no_anchor() {
    let dir = history();
    let own = dir.path().join("own.snap");
    snapshot(&own, 120, &replayed(101, 120));
    let start = start_from(Some(&own), Some(dir.path()));
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::Own, 0)
    );
    assert_eq!(anchors(dir.path()), [100]);
}

/// A log that cannot be listed (a sealed segment whose head is damaged) can say no range, so nothing knows that the own
/// snapshot lies outside every one: it starts the run, and is not registered in the log as an anchor.
#[test]
fn an_own_snapshot_is_not_registered_in_a_log_that_cannot_be_listed() {
    let dir = history();
    damage(dir.path());
    let own = dir.path().join("own.snap");
    snapshot(&own, 130, &replayed(101, 130));
    let start = start_from(Some(&own), Some(dir.path()));
    assert_eq!((start.header.block, start.from), (130, StartFrom::Own));
    assert_eq!(anchors(dir.path()), [100]);
}

#[test]
fn an_own_snapshot_past_the_logs_end_is_taken_and_becomes_an_anchor() {
    let dir = history();
    let own = dir.path().join("own.snap");
    snapshot(&own, 130, &replayed(101, 130));
    let start = start_from(Some(&own), Some(dir.path()));
    assert_eq!((start.header.block, start.from), (130, StartFrom::Own));
    assert_eq!(anchors(dir.path()), [100, 130]);
}

#[test]
fn an_own_snapshot_after_a_gap_is_taken_and_becomes_an_anchor() {
    let dir = tempfile::tempdir().unwrap();
    log(dir.path(), 101, 110);
    log(dir.path(), 115, 120);
    let anchor = dir.path().join("anchor.snap");
    snapshot(&anchor, 100, &state());
    add_anchor::<Risex>(dir.path(), &anchor).unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 118, &replayed(101, 118));
    let start = start_from(Some(&own), Some(dir.path()));
    assert_eq!((start.header.block, start.from), (118, StartFrom::Own));
    assert_eq!(anchors(dir.path()), [100, 118]);
}

#[test]
fn an_own_snapshot_older_than_history_and_outside_every_range_is_not_used() {
    let dir = history();
    let own = dir.path().join("own.snap");
    snapshot(&own, 50, &state());
    let start = start_from(Some(&own), Some(dir.path()));
    assert_eq!((start.header.block, start.from), (120, StartFrom::History));
    assert_eq!(anchors(dir.path()), [100]);
}

/// What `run` fails with when it refuses the start (what it says, and what it holds for `downcast_ref`).
fn refusal(next: Next) -> eyre::Report {
    let Next::Fail(error) = next else {
        panic!("`run` starts or imports on a state it must refuse: {next:?}");
    };
    error
}

/// What a refusal says.
fn said(error: &eyre::Report) -> String {
    format!("{error:#}")
}

#[test]
fn nothing_to_start_from_says_to_import() {
    let dir = tempfile::tempdir().unwrap();
    let config = imported_config();
    let error = said(&refusal(run_start(None, None, &config, false)));
    assert!(error.contains("risex-audit bootstrap"), "{error}");
    // Nor does a log with no anchor, or an own snapshot that is not there.
    log(dir.path(), 101, 110);
    let none = dir.path().join("none.snap");
    let error = said(&refusal(run_start(
        Some(&none),
        Some(dir.path()),
        &config,
        false,
    )));
    assert!(error.contains("risex-audit bootstrap"), "{error}");
    assert!(matches!(
        run_start(Some(&none), Some(dir.path()), &config, true),
        Next::Import
    ));
}

/// A snapshot of another reducer is whole, and a build that means something else by a state cannot use it: `run`
/// fails naming both reducers, as an error `serve` tells from damage (`Unusable`) and imports again on, and
/// `--import` imports over it. A snapshot that is only damaged is not that, and neither is an old one beside a log
/// that cannot be read.
#[test]
fn a_snapshot_of_another_reducer_is_refused_naming_both_and_is_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    let other = "0.1.0+contracts-v0.1.31+state-5";
    let config = imported_config();
    let b = block(100);
    rise_store::write(&own, other, 4153, 100, b.hash, b.timestamp, &state()).unwrap();
    let error = refusal(run_start(Some(&own), None, &config, false));
    let named = error.downcast_ref::<Unusable>().unwrap();
    assert!(matches!(named, Unusable::Reducer { found, .. } if found == other));
    let message = said(&error);
    assert!(
        message.contains(other)
            && message.contains(&format!("state-{}", risex_state::STATE_REVISION))
            && message.contains("risex-audit bootstrap"),
        "{message}"
    );
    assert!(matches!(
        run_start(Some(&own), None, &config, true),
        Next::Import
    ));

    // A snapshot that is there and cannot be read is no refusal, and no "nothing": the start says it, leading with it.
    fs::write(&own, b"junk").unwrap();
    let error = locate(Some(&own), None, &config).unwrap_err();
    assert!(error.downcast_ref::<Unusable>().is_none(), "{error:#}");
    let message = said(&error);
    let lead = format!(
        "the indexer's own snapshot {} cannot be read (",
        own.display()
    );
    assert!(message.starts_with(&lead), "{message}");
    assert!(!message.contains("nothing to start from"), "{message}");

    // Beside a log that is damaged the old snapshot is not what stops the start: the log is.
    let log = history();
    damage(log.path());
    rise_store::write(&own, other, 4153, 100, b.hash, b.timestamp, &state()).unwrap();
    let error = locate(Some(&own), Some(log.path()), &config).unwrap_err();
    assert!(error.downcast_ref::<Unusable>().is_none(), "{error:#}");
}

/// An own snapshot that is there and cannot be read leads the error, also beside a log that cannot give a state: the
/// error says the snapshot first, and then the log.
#[test]
fn an_own_snapshot_that_cannot_be_read_beside_a_damaged_log_leads_with_the_snapshot() {
    let log = history();
    damage(log.path());
    let own = log.path().join("own.snap");
    fs::write(&own, b"junk").unwrap();
    let error = locate(Some(&own), Some(log.path()), &imported_config()).unwrap_err();
    let message = said(&error);
    let lead = format!(
        "the indexer's own snapshot {} cannot be read (",
        own.display()
    );
    assert!(message.starts_with(&lead), "{message}");
    assert!(message.contains("the log:"), "{message}");
    assert!(!message.contains("nothing to start from"), "{message}");
    // With the log's state to start from instead, the snapshot is only set aside.
    let log = history();
    let own = log.path().join("own.snap");
    fs::write(&own, b"junk").unwrap();
    let Located { found, refused, .. } =
        locate(Some(&own), Some(log.path()), &imported_config()).unwrap();
    assert_eq!(found.map(|start| start.header.block), Some(120));
    assert_eq!(refused, None);
}

/// A state is the config's only if it was imported under it: the contracts it acts on and the collateral tokens it
/// follows are the ones the config names. `run` refuses a state of another config, naming what differs, and
/// `--import` imports over it. The same state under the config it was imported with starts the run, from the
/// snapshot or from the log's anchor.
#[test]
fn a_state_imported_under_another_config_is_refused_by_run_naming_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &state());
    let under = imported_config();
    assert!(matches!(
        run_start(Some(&own), None, &under, false),
        Next::Start(_)
    ));

    // A token listed since: the state does not follow it.
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let error = refusal(run_start(Some(&own), None, &listed, false));
    let named = error.downcast_ref::<Unusable>().unwrap();
    assert!(
        matches!(named, Unusable::Config { block: 105, .. }),
        "{named:?}"
    );
    let message = said(&error);
    assert!(message.contains(&DAI.to_string()), "{message}");
    assert!(message.contains("risex-audit bootstrap"), "{message}");
    assert!(matches!(
        run_start(Some(&own), None, &listed, true),
        Next::Import
    ));

    // The state the log reaches is judged as the snapshot is.
    let log = history();
    assert!(matches!(
        run_start(None, Some(log.path()), &under, false),
        Next::Start(_)
    ));
    let error = refusal(run_start(None, Some(log.path()), &listed, false));
    assert!(said(&error).contains(&DAI.to_string()), "{error:#}");
}

/// A contract that moved is the same: the reducer would go on acting on the old address and ignore the new one's
/// events, with no cause.
#[test]
fn a_state_imported_with_another_address_is_refused_by_run_naming_the_contract() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &state());
    let (old, new) = (
        state().contracts().collateral_limit_keeper,
        Address::repeat_byte(0x9b),
    );
    let moved = config(new, &[(TOKEN, 6)]);
    let message = said(&refusal(run_start(Some(&own), None, &moved, false)));
    assert!(message.contains("collateral_limit_keeper"), "{message}");
    assert!(
        message.contains(&old.to_string()) && message.contains(&new.to_string()),
        "{message}"
    );
    assert!(matches!(
        run_start(Some(&own), None, &moved, true),
        Next::Import
    ));
}

/// Damages the first sealed segment of the log in `dir`.
fn damage(dir: &Path) {
    let segment = fs::read_dir(dir.join("segments"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(segment, b"damaged").unwrap();
}

/// A snapshot of another config is set aside when it is read, as another reducer's is, before the choice: beside a log
/// that cannot give a state it is not what stops the start, the log is, and `--import` does not import over it. The
/// same snapshot under the config it was imported with is taken, as
/// `a_damaged_log_does_not_keep_an_own_snapshot_from_starting`.
#[test]
fn a_snapshot_of_another_config_beside_a_damaged_log_fails_naming_the_log() {
    let log = history();
    damage(log.path());
    let own = log.path().join("own.snap");
    snapshot(&own, 100, &state());
    assert!(matches!(
        run_start(Some(&own), Some(log.path()), &imported_config(), false),
        Next::Start(_)
    ));
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let error = locate(Some(&own), Some(log.path()), &listed).unwrap_err();
    assert!(error.downcast_ref::<Unusable>().is_none(), "{error:#}");
    // The message leads with the snapshot set aside and why, then the log.
    let message = format!("{error:#}");
    assert!(
        message.starts_with("the indexer's own snapshot cannot be used"),
        "{message}"
    );
    let (why, log) = (message.find(&DAI.to_string()), message.find("the log:"));
    assert!(why.expect(&message) < log.expect(&message), "{message}");
}

/// A snapshot of another config inside the log's range is not offered to history either (`History::offer` vouches that
/// a state is the log's): the start is the history's, not the refused state replayed to the log's end.
#[test]
fn a_snapshot_of_another_config_inside_the_logs_range_is_not_offered_to_history() {
    let log = history();
    let own = log.path().join("own.snap");
    snapshot(&own, 110, &state_with_dai());
    let Located { found, .. } = locate(Some(&own), Some(log.path()), &imported_config()).unwrap();
    let start = found.expect("the history fits the config");
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 20)
    );
    assert_eq!(start.state, replayed(101, 120));
}

/// A snapshot of another config is not held, so it is not what the choice is made between: the history that fits is
/// taken though the snapshot is newer, and the snapshot is not registered as an anchor of the log.
#[test]
fn a_snapshot_of_another_config_beside_a_history_that_fits_starts_from_the_history() {
    let log = history();
    let own = log.path().join("own.snap");
    snapshot(&own, 130, &state_with_dai());
    let Located { found, refused, .. } =
        locate(Some(&own), Some(log.path()), &imported_config()).unwrap();
    let start = found.expect("the history fits the config");
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 20)
    );
    assert_eq!(start.state, replayed(101, 120));
    assert_eq!(refused, None);
    assert_eq!(anchors(log.path()), [100]);
}

/// The state the log gives is checked when it is chosen. Refused, the start is no state and the refusal: an own
/// snapshot that fits and is older (outside every range, so that the log is not offered it) is not taken in its
/// place. A refusal made earlier (the own snapshot's, another reducer's) is the one kept.
#[test]
fn a_history_the_config_refuses_is_no_state_and_an_older_snapshot_does_not_replace_it() {
    let under = imported_config();
    let log = history_from(&state_with_dai());
    let own = log.path().join("own.snap");
    snapshot(&own, 50, &state());
    let Located { found, refused, .. } = locate(Some(&own), Some(log.path()), &under).unwrap();
    assert!(found.is_none());
    let Some(Unusable::Config {
        own: snapshot_refused,
        block: refused_at,
        why,
    }) = refused
    else {
        panic!("{refused:?}")
    };
    assert_eq!((snapshot_refused, refused_at), (false, 120));
    assert!(why.contains(&DAI.to_string()), "{why}");

    // The own snapshot refused first: its refusal stays.
    snapshot(&own, 50, &state_with_dai());
    let Located { found, refused, .. } = locate(Some(&own), Some(log.path()), &under).unwrap();
    assert!(found.is_none());
    assert!(
        matches!(
            refused,
            Some(Unusable::Config {
                block: 50,
                own: true,
                ..
            })
        ),
        "{refused:?}"
    );

    // Another reducer's snapshot is not replaced by the log's refusal either.
    let b = block(100);
    let other = "0.1.0+contracts-v0.1.31+state-5";
    rise_store::write(&own, other, 4153, 100, b.hash, b.timestamp, &state()).unwrap();
    let Located { found, refused, .. } = locate(Some(&own), Some(log.path()), &under).unwrap();
    assert!(found.is_none());
    assert!(
        matches!(&refused, Some(Unusable::Reducer { found, .. }) if found == other),
        "{refused:?}"
    );
}

/// What `run` says when it refuses a state leads with the state refused and why, and names `--import` before it
/// names `risex-audit bootstrap`; nothing in it says that nothing was there.
#[test]
fn run_refuses_a_state_leading_with_the_state_and_names_import() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &state());
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let message = said(&refusal(run_start(Some(&own), None, &listed, false)));
    let import = message.find("--import").expect(&message);
    assert!(
        message.starts_with("the indexer's own snapshot cannot be used"),
        "{message}"
    );
    assert!(message.contains(&DAI.to_string()), "{message}");
    assert!(
        import < message.find("risex-audit bootstrap").expect(&message),
        "{message}"
    );
    assert!(
        message.find(&DAI.to_string()).unwrap() < import,
        "{message}"
    );
    assert!(!message.contains("nothing to start from"), "{message}");

    // The log's state, and another reducer's snapshot.
    let log = history();
    let message = said(&refusal(run_start(None, Some(log.path()), &listed, false)));
    assert!(
        message.starts_with("the state the event log reaches cannot be used"),
        "{message}"
    );
    // A state to import must come after the log's last block, which the refusal names.
    assert!(
        message.contains("risex-audit bootstrap` after block 120 and give it"),
        "{message}"
    );
    let b = block(100);
    let other = "0.1.0+contracts-v0.1.31+state-5";
    rise_store::write(&own, other, 4153, 100, b.hash, b.timestamp, &state()).unwrap();
    let message = said(&refusal(run_start(Some(&own), None, &listed, false)));
    assert!(
        message.starts_with("the indexer's own snapshot cannot be used"),
        "{message}"
    );
    // The reason comes before the remedy, as the config kind's does.
    let remedy = message.find("--import").expect(&message);
    assert!(message.find(other).expect(&message) < remedy, "{message}");
}

/// What `import_at_tip` reads of the chain's block `block`.
const fn import_at(block: u64) -> ImportAt {
    ImportAt {
        chain_id: 4153,
        block,
        hash: B256::repeat_byte(block as u8),
        timestamp: 1_000 + block,
    }
}

/// An import the log reaches past is refused before anything is written: the node the import read is behind the log,
/// and a start from it would replay blocks the log holds. An import at the log's end or past it starts from itself,
/// and is an anchor of the log: the state the chain gave, which the old anchor's range does not run on through.
#[test]
fn an_import_the_log_reaches_past_is_refused_naming_both_blocks_and_writes_nothing() {
    let log = history();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.snap");
    let save = |log: &Path, block: u64| {
        save_and_start(
            state(),
            ImportReport::default(),
            import_at(block),
            &out,
            Some(log),
        )
    };
    let error = save(log.path(), 110).unwrap_err().to_string();
    assert!(
        error.contains("110") && error.contains("120") && error.contains("behind the log"),
        "{error}"
    );
    assert!(!out.exists());
    // A snapshot already there is left as it was.
    snapshot(&out, 99, &state());
    let before = fs::read(&out).unwrap();
    assert!(save(log.path(), 119).is_err());
    assert_eq!(fs::read(&out).unwrap(), before);
    assert_eq!(anchors(log.path()), [100]);

    for block in [120, 121] {
        let log = history();
        let (start, _) = save(log.path(), block).unwrap();
        assert_eq!(
            (start.header.block, start.from, start.replayed),
            (block, StartFrom::Import, 0)
        );
        assert_eq!(anchors(log.path()), [100, block]);
    }
}

/// Answers the JSON-RPC requests on `stream`: `eth_blockNumber` with `block`, anything else with an error. Every method
/// asked is recorded in `asked`, in order.
fn answer(stream: TcpStream, block: u64, asked: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim().to_ascii_lowercase();
            if line.is_empty() {
                break;
            }
            if let Some(n) = line.strip_prefix("content-length:") {
                length = n.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let method = request["method"].as_str().unwrap().to_owned();
        let reply = if method == "eth_blockNumber" {
            serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": format!("{block:#x}") })
        } else {
            let error = serde_json::json!({ "code": -32601, "message": "not served" });
            serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "error": error })
        };
        asked.lock().unwrap().push(method);
        let reply = reply.to_string();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            reply.len()
        );
        if reader.get_mut().write_all(head.as_bytes()).is_err()
            || reader.get_mut().write_all(reply.as_bytes()).is_err()
        {
            return;
        }
    }
}

/// A node at block `block` that records every method it is asked. Its threads end with the test process.
fn fake_node(block: u64) -> (url::Url, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = url::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let seen = Arc::clone(&seen);
            thread::spawn(move || answer(stream.unwrap(), block, &seen));
        }
    });
    (url, asked)
}

/// The import asks the log before it reads anything of the chain: a node behind the log is refused after its block
/// number and no other request, not after minutes of reads.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_behind_the_log_is_refused_before_it_reads_the_chain() {
    let log = history();
    let (rpc, asked) = fake_node(110);
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(rpc.clone());
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.snap");
    let files = ImportFiles {
        roots: Path::new("roots.toml"),
        layout: Path::new("layout.json"),
        relayers: None,
        versions: Path::new("versions.toml"),
    };
    let error = import_at_tip(
        &provider,
        &rpc,
        &imported_config(),
        files,
        (&out, Some(log.path())),
    )
    .await
    .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("110") && message.contains("120") && message.contains("behind the log"),
        "{message}"
    );
    assert_eq!(*asked.lock().unwrap(), ["eth_blockNumber"]);
    assert!(!out.exists());
}

/// A log whose reach cannot be read fails the import naming the log.
#[test]
fn a_log_whose_reach_cannot_be_read_fails_the_import_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let segments = rise_log::SEGMENTS_DIR;
    std::os::unix::fs::symlink(segments, dir.path().join(segments)).unwrap();
    let at = ImportAt {
        chain_id: 4153,
        block: 110,
        hash: B256::ZERO,
        timestamp: 0,
    };
    let out = dir.path().join("out.snap");
    let error =
        save_and_start(state(), ImportReport::default(), at, &out, Some(dir.path())).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("how far the log") && message.contains(&dir.path().display().to_string()),
        "{message}"
    );
    assert!(!out.exists());
}

#[test]
fn an_own_snapshot_that_does_not_read_is_set_aside_when_history_reaches() {
    let dir = history();
    let own = dir.path().join("own.snap");
    fs::write(&own, b"junk").unwrap();
    let start = start_from(Some(&own), Some(dir.path()));
    assert_eq!((start.header.block, start.from), (120, StartFrom::History));
}

#[test]
fn a_stop_is_not_replayed_through() {
    let dir = history();
    record_stop(dir.path(), 112, "a reducer error").unwrap();
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &replayed(101, 105));
    let start = start_from(Some(&own), Some(dir.path()));
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (111, StartFrom::History, 6)
    );
    assert_eq!(start.state, replayed(101, 111));
}

#[test]
fn a_damaged_log_does_not_keep_an_own_snapshot_from_starting() {
    let dir = history();
    // A sealed segment that is not what its name says.
    damage(dir.path());
    let own = dir.path().join("own.snap");
    snapshot(&own, 105, &replayed(101, 105));
    let start = start_from(Some(&own), Some(dir.path()));
    assert_eq!((start.header.block, start.from), (105, StartFrom::Own));
}

#[test]
fn find_start_with_nothing_on_disk_is_none() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        risex_indexer::start::find_start(None, None)
            .unwrap()
            .is_none()
    );
    // Nor does a log with no anchor, or an own snapshot that is not there.
    log(dir.path(), 101, 110);
    let found =
        risex_indexer::start::find_start(Some(&dir.path().join("none.snap")), Some(dir.path()));
    assert!(found.unwrap().is_none());
}

/// A directory is a log once the writer has opened it, by its `segments` directory or its open segment
/// (`rise_log::is_log`): the start reads one that holds only the open segment, and `--import` does not import over it.
#[test]
fn a_log_holding_only_its_open_segment_is_not_a_new_log() {
    let dir = open_only();
    let found = find_start(None, Some(dir.path())).unwrap();
    let Next::Start(start) = start_or_import(
        Located {
            found,
            refused: None,
            reach: None,
        },
        true,
    ) else {
        panic!("`--import` imports over a log whose open segment the start can read");
    };
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 20)
    );
    assert_eq!(start.state, replayed(101, 120));
}

/// A log directory that cannot be looked at is the disk's error, and is not a new log that a start may import over.
#[test]
fn a_log_directory_that_cannot_be_looked_at_is_an_error_and_not_a_new_log() {
    let dir = tempfile::tempdir().unwrap();
    let segments = rise_log::SEGMENTS_DIR;
    // A link to itself: looking at `segments` fails with ELOOP, which is not "not found".
    std::os::unix::fs::symlink(segments, dir.path().join(segments)).unwrap();
    let error = find_start(None, Some(dir.path())).unwrap_err().to_string();
    assert!(error.contains("nothing to start from"), "{error}");
    assert!(
        error.contains("the log:") && error.contains(segments),
        "{error}"
    );
}

/// `find_start` reads back what an import has just written, for `run` and for `serve` alike: what it says to do is
/// about that file, and names no setting of either command (`--snapshot` is `run`'s, which `serve` has not).
#[test]
fn find_start_with_a_broken_log_and_no_snapshot_is_an_error() {
    let dir = history();
    damage(dir.path());
    let error = risex_indexer::start::find_start(None, Some(dir.path()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("nothing to start from"), "{error}");
    assert!(error.contains("the log:"), "{error}");
    assert!(
        error.ends_with("look at its file and the disk it is on"),
        "{error}"
    );
    assert!(!error.contains("--snapshot"), "{error}");
}

/// What the read-back's error says of where a start came from is in the words of the docs: the snapshot, the log, the
/// chain.
#[test]
fn a_start_is_said_to_come_from_the_snapshot_the_log_or_the_chain() {
    let said = [StartFrom::Own, StartFrom::History, StartFrom::Import].map(|from| from.to_string());
    assert_eq!(
        said,
        [
            "the indexer's own snapshot",
            "the log's state",
            "the state imported from the chain"
        ]
    );
}

/// An import at a block where the log already has an anchor is not registered over it: an anchor is never rewritten.
/// The import is refused naming the block and what to do; its snapshot is written, so that the minutes of reads are not
/// lost, and the anchor is as it was.
#[test]
fn an_import_at_a_block_that_has_another_anchor_is_refused_and_says_what_to_do() {
    let log = history();
    let anchor = log.path().join("anchors").join("120.snap");
    let b = block(120);
    let other = "0.1.0+contracts-v0.1.31+state-5";
    rise_store::write(&anchor, other, 4153, 120, b.hash, b.timestamp, &state()).unwrap();
    let kept = fs::read(&anchor).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.snap");
    let error = save_and_start(
        state(),
        ImportReport::default(),
        import_at(120),
        &out,
        Some(log.path()),
    )
    .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("block 120 already has a different anchor")
            && message.contains("move the file this error ends with aside")
            && message.contains("`run` needs `--import`"),
        "{message}"
    );
    // The anchor's own error stays in the chain, as the source of the message.
    assert!(error.chain().count() > 1, "{error:?}");
    assert_eq!(fs::read(&anchor).unwrap(), kept);
    assert_eq!(anchors(log.path()), [100, 120]);
    assert!(
        out.exists(),
        "the import is kept for the start that follows"
    );
}

/// An own snapshot is the log's state, which history may be offered, only when the anchor of the range that holds it is
/// the config's: an import under another config, below the log's end, is not replayed over the blocks the old config
/// recorded. The start refuses it naming its block, the log's reach and the anchor, as it refuses an import behind
/// the log; and `--import` imports in its place.
#[test]
fn a_snapshot_that_fits_inside_a_range_whose_anchor_does_not_is_refused_naming_both_blocks() {
    let log = history();
    let own = log.path().join("own.snap");
    snapshot(&own, 110, &state_with_dai());
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let Located { found, refused, .. } = locate(Some(&own), Some(log.path()), &listed).unwrap();
    assert!(
        found.is_none(),
        "started from block {:?}",
        found.map(|start| (start.header.block, start.from))
    );
    let Some(Unusable::Config {
        own: true,
        block: 110,
        why,
    }) = refused
    else {
        panic!("{refused:?}")
    };
    for named in ["110", "120", "100", &DAI.to_string()] {
        assert!(why.contains(named), "{named}: {why}");
    }
    assert_eq!(anchors(log.path()), [100]);
    let message = said(&refusal(run_start(
        Some(&own),
        Some(log.path()),
        &listed,
        false,
    )));
    assert!(
        message.starts_with("the indexer's own snapshot cannot be used"),
        "{message}"
    );
    assert!(matches!(
        run_start(Some(&own), Some(log.path()), &listed, true),
        Next::Import
    ));
}

/// An anchor another reducer wrote is no state of this build's, so a snapshot inside its range is no more the log's.
#[test]
fn a_snapshot_inside_a_range_whose_anchor_another_reducer_wrote_is_refused() {
    let log = history();
    let b = block(100);
    let other = "0.1.0+contracts-v0.1.31+state-5";
    let anchor = log.path().join("anchors").join("100.snap");
    rise_store::write(&anchor, other, 4153, 100, b.hash, b.timestamp, &state()).unwrap();
    let own = log.path().join("own.snap");
    snapshot(&own, 110, &replayed(101, 110));
    let Located { found, refused, .. } =
        locate(Some(&own), Some(log.path()), &imported_config()).unwrap();
    assert!(found.is_none());
    let Some(Unusable::Config {
        own: true,
        block: 110,
        why,
    }) = refused
    else {
        panic!("{refused:?}")
    };
    assert!(why.contains(other) && why.contains("120"), "{why}");
}

/// The normal restart: the own snapshot lies inside the range of the anchor the run's own import registered, which
/// fits, so history is offered it and replays the log from it to the end.
#[test]
fn a_restart_inside_the_range_of_its_own_runs_anchor_is_offered_to_history() {
    let log = history();
    let own = log.path().join("own.snap");
    snapshot(&own, 110, &replayed(101, 110));
    let Located { found, refused, .. } =
        locate(Some(&own), Some(log.path()), &imported_config()).unwrap();
    let start = found.expect("the anchor fits the config");
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (120, StartFrom::History, 10)
    );
    assert_eq!(start.state, replayed(101, 120));
    assert_eq!(refused, None);
    assert_eq!(anchors(log.path()), [100]);
}

/// An anchor that is damaged cannot say whether the snapshot is the log's: history is not offered the snapshot, and the
/// snapshot is not refused for it either. It competes by its block alone, as one outside every range does.
#[test]
fn a_snapshot_inside_a_range_whose_anchor_is_damaged_is_not_offered_and_not_refused() {
    let log = history();
    fs::write(log.path().join("anchors").join("100.snap"), b"damaged").unwrap();
    let own = log.path().join("own.snap");
    snapshot(&own, 110, &replayed(101, 110));
    let Located { found, refused, .. } =
        locate(Some(&own), Some(log.path()), &imported_config()).unwrap();
    let start = found.expect("a damaged log does not keep an own snapshot from starting");
    assert_eq!(
        (start.header.block, start.from, start.replayed),
        (110, StartFrom::Own, 0)
    );
    assert_eq!(refused, None);
}

/// The listed config's snapshot at exactly the log's last block, inside the range of an anchor of the old config, is
/// refused like one below it: nothing replays, but the old anchor's range would run on through the run's blocks.
#[test]
fn a_snapshot_of_the_new_config_at_the_logs_last_block_inside_an_old_anchors_range_is_refused() {
    let log = history();
    let own = log.path().join("own.snap");
    snapshot(&own, 120, &state_with_dai());
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let Located { found, refused, .. } = locate(Some(&own), Some(log.path()), &listed).unwrap();
    assert!(
        found.is_none(),
        "started from block {:?}",
        found.map(|start| (start.header.block, start.from))
    );
    let Some(Unusable::Config {
        own: true,
        block: 120,
        why,
    }) = refused
    else {
        panic!("{refused:?}")
    };
    assert!(
        why.contains("100") && why.contains(&DAI.to_string()),
        "{why}"
    );
    assert_eq!(anchors(log.path()), [100]);
}

/// The import that an anchor of another reducer at its block refused is kept as `state.snap`; the anchor is moved
/// aside, as the error says, and the next start does what the manual says: the snapshot lies inside the old anchor's
/// range and is refused, so `serve` imports again, and that import is registered as the anchor.
#[test]
fn an_import_refused_for_an_anchor_at_its_block_is_made_again_once_the_anchor_is_moved_aside() {
    let log = history();
    let anchor = log.path().join("anchors").join("120.snap");
    let b = block(120);
    let other = "0.1.0+contracts-v0.1.31+state-5";
    rise_store::write(&anchor, other, 4153, 120, b.hash, b.timestamp, &state()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.snap");
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let save = || {
        save_and_start(
            state_with_dai(),
            ImportReport::default(),
            import_at(120),
            &out,
            Some(log.path()),
        )
    };
    assert!(save().is_err());
    fs::rename(&anchor, dir.path().join("120.snap.aside")).unwrap();
    // The next start: the kept import is inside the range of the old config's anchor, so it is refused.
    let Located { found, refused, .. } = locate(Some(&out), Some(log.path()), &listed).unwrap();
    assert!(found.is_none());
    assert!(
        matches!(
            refused,
            Some(Unusable::Config {
                own: true,
                block: 120,
                ..
            })
        ),
        "{refused:?}"
    );
    // And the import made again is registered.
    let (start, _) = save().unwrap();
    assert_eq!((start.header.block, start.from), (120, StartFrom::Import));
    assert_eq!(anchors(log.path()), [100, 120]);
    let Located { found, refused, .. } = locate(Some(&out), Some(log.path()), &listed).unwrap();
    assert_eq!(
        found.map(|start| (start.header.block, start.from)),
        Some((120, StartFrom::Own))
    );
    assert_eq!(refused, None);
}

/// With a log given, every refusal of the start names the block to import after: the log's last block, whichever state
/// was refused first. Here the own snapshot is, at read, beside a log of the old config.
#[test]
fn run_names_the_block_to_import_after_whichever_state_it_refused_first() {
    let log = history();
    let own = log.path().join("own.snap");
    snapshot(&own, 115, &state());
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let message = said(&refusal(run_start(
        Some(&own),
        Some(log.path()),
        &listed,
        false,
    )));
    assert!(
        message.starts_with("the indexer's own snapshot cannot be used"),
        "{message}"
    );
    assert!(
        message.contains("risex-audit bootstrap` after block 120 and give it"),
        "{message}"
    );
    // The in-range refusal says it too.
    snapshot(&own, 110, &state_with_dai());
    let message = said(&refusal(run_start(
        Some(&own),
        Some(log.path()),
        &listed,
        false,
    )));
    assert!(message.contains("after block 120 and give it"), "{message}");
    // With no log there is no block to name.
    let message = said(&refusal(run_start(
        Some(&own),
        None,
        &imported_config(),
        false,
    )));
    assert!(!message.contains("after block"), "{message}");
}

/// A snapshot that is there and cannot be read ends the start in its own error whatever the log gives: beside a log
/// whose state is refused it is not dropped, and `--import` does not import over it.
#[test]
fn an_unreadable_snapshot_beside_a_refused_log_state_is_named_and_not_imported_over() {
    let log = history();
    let own = log.path().join("own.snap");
    fs::write(&own, b"junk").unwrap();
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let error = locate(Some(&own), Some(log.path()), &listed).unwrap_err();
    assert!(error.downcast_ref::<Unusable>().is_none(), "{error:#}");
    let message = said(&error);
    let lead = format!(
        "the indexer's own snapshot {} cannot be read (",
        own.display()
    );
    assert!(message.starts_with(&lead), "{message}");
    assert!(
        message.contains("the state the event log reaches cannot be used"),
        "{message}"
    );
    assert_eq!(fs::read(&own).unwrap(), b"junk");
}

/// Every error the start ends in, with a refusal among its reasons, names the block to import after when a log is
/// given. The block `run` names, read from the message.
const AFTER_120: &str = "risex-audit bootstrap` after block 120 and give it";

/// An unreadable snapshot beside a log whose state the config refuses.
#[test]
fn an_unreadable_snapshot_beside_a_refused_log_names_the_block_to_import_after() {
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let log = history();
    let own = log.path().join("own.snap");
    fs::write(&own, b"junk").unwrap();
    let message = said(&locate(Some(&own), Some(log.path()), &listed).unwrap_err());
    assert!(message.contains(AFTER_120), "{message}");
}

/// An unreadable snapshot beside an anchor another reducer wrote.
#[test]
fn an_unreadable_snapshot_beside_another_reducers_anchor_names_the_block_to_import_after() {
    let log = history();
    let b = block(100);
    let other = "0.1.0+contracts-v0.1.31+state-5";
    let anchor = log.path().join("anchors").join("100.snap");
    rise_store::write(&anchor, other, 4153, 100, b.hash, b.timestamp, &state()).unwrap();
    let own = log.path().join("own.snap");
    fs::write(&own, b"junk").unwrap();
    let message = said(&locate(Some(&own), Some(log.path()), &imported_config()).unwrap_err());
    assert!(message.contains(AFTER_120), "{message}");
}

/// A refused snapshot beside a log whose anchor is damaged: the log opens, so its last block is known. With no log
/// there is no block to name.
#[test]
fn a_refusal_beside_a_log_that_cannot_give_a_state_names_the_block_to_import_after() {
    let keeper = state().contracts().collateral_limit_keeper;
    let listed = config(keeper, &[(TOKEN, 6), (DAI, 18)]);
    let log = history();
    fs::write(log.path().join("anchors").join("100.snap"), b"damaged").unwrap();
    let own = log.path().join("own.snap");
    snapshot(&own, 115, &state());
    let message = said(&locate(Some(&own), Some(log.path()), &listed).unwrap_err());
    assert!(
        message.contains("the log:") && message.contains(AFTER_120),
        "{message}"
    );
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    fs::write(&own, b"junk").unwrap();
    let message = said(&locate(Some(&own), None, &listed).unwrap_err());
    assert!(!message.contains("after block"), "{message}");
}

/// An error of `add_anchor` that is not a block with a different anchor (here the anchor's path is a directory) keeps
/// its own message and gets no advice to move a file aside.
#[test]
fn an_io_error_of_the_import_s_anchor_gives_no_advice_about_a_file() {
    let log = history();
    fs::create_dir(log.path().join("anchors").join("120.snap")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.snap");
    let save = save_and_start(
        state(),
        ImportReport::default(),
        import_at(120),
        &out,
        Some(log.path()),
    );
    let message = said(&save.unwrap_err());
    assert!(
        message.starts_with("the import at block 120 is not registered as an anchor of the log: "),
        "{message}"
    );
    assert!(!message.contains("move the file"), "{message}");
}

/// An anchor of another reducer at the snapshot's own block refuses a snapshot of the same config: the refusal says it
/// lies in that anchor's range, and says no config changed.
#[test]
fn a_snapshot_at_the_block_of_another_reducers_anchor_is_refused_without_a_word_of_after() {
    let log = history();
    let b = block(120);
    let other = "0.1.0+contracts-v0.1.31+state-5";
    let anchor = log.path().join("anchors").join("120.snap");
    rise_store::write(&anchor, other, 4153, 120, b.hash, b.timestamp, &state()).unwrap();
    let own = log.path().join("own.snap");
    snapshot(&own, 120, &state());
    let Located { found, refused, .. } =
        locate(Some(&own), Some(log.path()), &imported_config()).unwrap();
    assert!(found.is_none());
    let Some(Unusable::Config {
        own: true,
        block: 120,
        why,
    }) = refused
    else {
        panic!("{refused:?}")
    };
    assert!(
        why.contains(other) && why.contains("anchor at block 120"),
        "{why}"
    );
    assert!(!why.contains("after the anchor"), "{why}");
}
