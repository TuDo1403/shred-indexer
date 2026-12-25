#![allow(clippy::unwrap_used)]
use std::{path::Path, sync::atomic::AtomicBool};

use alloy::primitives::{Address, B256, I256};
use alloy::sol_types::SolEvent;
use rise_log::{LoggedBlock, LoggedLog, LoggedTx, Meta, write_segment};
use risex_abi::RisexEvents as E;
use risex_index::{
    AccountHead, INDEX_DIR, Index, IndexError, Pos,
    build::{BuildReport, index_pass},
};
use risex_state::state::{Contracts, State};

use super::*;

/// One pass of the builder over the log in `dir`, in the store `dir/index`, which it opens and closes again.
fn build(dir: &Path, stop: &AtomicBool) -> Result<BuildReport, IndexError> {
    let index = Index::open(&dir.join(INDEX_DIR))?;
    index_pass(&index, dir, stop, &mut None, &mut |_| {})
}

fn copy_of_the_fixture() -> tempfile::TempDir {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/replay");
    let dir = tempfile::tempdir().unwrap();
    for file in ["anchors/26946852.snap", "segments/26946853-26946952.rxl"] {
        let to = dir.path().join(file);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(fixture.join(file), to).unwrap();
    }
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    dir
}

fn args(dir: &Path, samples: u64) -> HistoryArgs {
    HistoryArgs {
        log: dir.to_path_buf(),
        samples,
        users_per_point: 25,
        seed: 1,
    }
}

#[test]
fn the_stored_changes_of_the_fixture_are_the_engines() {
    let dir = copy_of_the_fixture();
    let report = history(&args(dir.path(), 250)).unwrap();
    assert_eq!(report.different, 0, "{:?}", report.differences);
    assert_eq!(report.samples, 250);
    assert!(report.compared * 2 > report.samples, "{report:?}");
}

#[test]
fn a_run_that_compared_nothing_does_not_pass() {
    let report = |compared, different| HistoryReport {
        compared,
        different,
        ..HistoryReport::default()
    };
    assert!(print_history(&report(1, 0)).unwrap());
    assert!(
        !print_history(&report(0, 0)).unwrap(),
        "every sample fell back"
    );
    assert!(!print_history(&report(5, 1)).unwrap());
}

#[test]
fn a_log_whose_covered_blocks_lie_in_no_state_range_ends_with_an_error() {
    let dir = copy_of_the_fixture();
    // Without its anchor the log has no state range: the run is refused before any draw.
    std::fs::remove_file(dir.path().join("anchors/26946852.snap")).unwrap();
    let error = history(&args(dir.path(), 5)).unwrap_err().to_string();
    assert!(error.contains("in a state range"), "{error}");
}

/// The contract the account registry's events come from.
const REGISTRY: Address = Address::repeat_byte(7);

/// A transaction that registers an account.
fn registration() -> LoggedTx {
    let registered = E::AccountRegistered {
        account: Address::repeat_byte(5),
        userId: 5,
    }
    .encode_log_data();
    let log = LoggedLog {
        log_index: 0,
        address: REGISTRY,
        topics: registered.topics().to_vec(),
        data: registered.data.clone(),
    };
    LoggedTx {
        tx_index: 0,
        tx_hash: B256::repeat_byte(1),
        from: Address::repeat_byte(1),
        logs: vec![log],
    }
}

/// A state with no account, of the contracts these logs are about.
fn empty_state() -> State {
    let contract = Address::repeat_byte;
    State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: contract(3),
        collateral_limit_keeper: contract(4),
        fee_manager: contract(5),
        funding: contract(6),
        account_registry: REGISTRY,
        oracle: contract(8),
        stork: contract(9),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    })
}

/// Writes `state` as the anchor at `block`.
fn anchor(dir: &Path, block: u64, state: &State) {
    let anchor = rise_history::anchor_path(dir, block);
    let reducer = risex_state::reducer_version();
    let hash = B256::repeat_byte(block as u8);
    rise_store::write(&anchor, &reducer, 4153, block, hash, 1_000, state).unwrap();
}

/// A log directory whose anchor, at block 100 (the exchange's first block), holds no account; the meta its
/// segments are written with.
fn empty_anchor(dir: &Path) -> Meta {
    anchor(dir, 100, &empty_state());
    Meta {
        chain_id: 4153,
        contracts: risex_dapp::history::LABELS[0].into(),
        tracked: vec![REGISTRY],
    }
}

fn block(number: u64, txs: Vec<LoggedTx>) -> LoggedBlock {
    LoggedBlock {
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs,
    }
}

/// A state with no account at all (an anchor at the exchange's first block, then an empty block) has no user to
/// draw, which panicked on the draw's modulus. The run is refused before any draw: no range has an account.
#[test]
fn a_state_with_no_account_has_no_user_to_draw() {
    let dir = tempfile::tempdir().unwrap();
    let meta = empty_anchor(dir.path());
    write_segment(dir.path(), &meta, &[block(101, Vec::new())], 3).unwrap();
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    let error = history(&args(dir.path(), 5)).unwrap_err().to_string();
    // Refused at once, not after the draws: an account is never removed, so the last state says it for the range.
    assert!(error.contains("none of the ranges has one"), "{error}");
}

/// A range whose anchor has no account and whose first account registers at a later block: a draw before the
/// registration has no user to take, and the run goes on with the draws that land after it.
#[test]
fn a_draw_before_the_first_account_takes_no_sample() {
    let dir = tempfile::tempdir().unwrap();
    let meta = empty_anchor(dir.path());
    // Nine blocks with no account, then the registration: most draws land before it.
    let mut blocks: Vec<_> = (101..110).map(|n| block(n, Vec::new())).collect();
    blocks.push(block(110, vec![registration()]));
    write_segment(dir.path(), &meta, &blocks, 3).unwrap();
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    let report = history(&args(dir.path(), 5)).unwrap();
    assert_eq!(report.samples, 5, "{report:?}");
    assert_eq!(report.different, 0, "{:?}", report.differences);
    assert!(
        report.points >= 2,
        "no draw landed before the registration: {report:?}"
    );
}

/// Empty blocks `from..=to`.
fn empty_blocks(from: u64, to: u64) -> Vec<LoggedBlock> {
    (from..=to).map(|n| block(n, Vec::new())).collect()
}

/// A covered block that lies in no state range takes no sample, and the draws go on. The index is built over two
/// stretches, 101 to 110 from the anchor at 100 and 201 to 210 from one at 200; then the second anchor is gone,
/// and the engine's one range (anchor 100, to block 110) holds half of what is covered. A run that ended at the
/// first draw outside it would fall short of its samples.
#[test]
fn a_draw_in_no_state_range_takes_no_sample() {
    let dir = tempfile::tempdir().unwrap();
    let meta = empty_anchor(dir.path());
    let mut blocks = empty_blocks(101, 110);
    blocks[0].txs.push(registration());
    write_segment(dir.path(), &meta, &blocks, 3).unwrap();
    anchor(dir.path(), 200, &empty_state());
    write_segment(dir.path(), &meta, &empty_blocks(201, 210), 3).unwrap();
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    std::fs::remove_file(rise_history::anchor_path(dir.path(), 200)).unwrap();
    let args = HistoryArgs {
        users_per_point: 1,
        ..args(dir.path(), 40)
    };
    let report = history(&args).unwrap();
    assert_eq!(report.samples, 40, "{report:?}");
    assert_eq!(report.points, 40, "{report:?}");
    assert_eq!(report.different, 0, "{:?}", report.differences);
}

/// Writes an anchor at `block` that another state revision wrote.
fn anchor_of_another_revision(dir: &Path, block: u64) {
    let path = rise_history::anchor_path(dir, block);
    let hash = B256::repeat_byte(block as u8);
    let old = "0.0.1+contracts-v0.1.30+state-3";
    rise_store::write(&path, old, 4153, block, hash, 1_000, &empty_state()).unwrap();
}

/// A log that outlived a state-revision release: `inex` was built from two anchors, and the first has since been
/// replaced by one another revision wrote. A draw there would end the run with the anchor's reducer error, so none
/// is taken: the run samples the held range, and says what it set aside.
#[test]
fn a_range_whose_anchor_another_reducer_wrote_is_set_aside_and_said() {
    let dir = tempfile::tempdir().unwrap();
    let meta = empty_anchor(dir.path());
    let mut blocks = empty_blocks(101, 110);
    blocks[0].txs.push(registration());
    write_segment(dir.path(), &meta, &blocks, 3).unwrap();
    let mut state = empty_state();
    state.register(Address::repeat_byte(5), 5);
    anchor(dir.path(), 200, &state);
    write_segment(dir.path(), &meta, &empty_blocks(201, 210), 3).unwrap();
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    std::fs::remove_file(rise_history::anchor_path(dir.path(), 100)).unwrap();
    anchor_of_another_revision(dir.path(), 100);
    let args = HistoryArgs {
        users_per_point: 1,
        ..args(dir.path(), 40)
    };
    let report = history(&args).unwrap();
    assert_eq!((report.samples, report.different), (40, 0), "{report:?}");
    let said = serde_json::to_value(&report).unwrap();
    assert_eq!(said["set_aside_range_count"], 1, "{said}");
    // The ten blocks `inex` covers after the anchor at 100.
    assert_eq!(said["set_aside_blocks"], 10, "{said}");

    // With every range set aside there is nothing to compare: the run says so, not that no range has an account.
    std::fs::remove_file(rise_history::anchor_path(dir.path(), 200)).unwrap();
    anchor_of_another_revision(dir.path(), 200);
    let error = history(&args).unwrap_err().to_string();
    assert!(error.contains(rise_history::SET_ASIDE), "{error}");
    assert!(error.contains("anchors at blocks 100, 200: "), "{error}");
}

/// The draws are over what `inex` covers less the set-aside ranges: one that holds nearly all of it does not spend
/// the bound, which a draw there took no sample against. The one block the held range covers is
/// found, where drawing over all of `inex` ended the run at its bound.
#[test]
fn a_set_aside_range_holding_most_of_the_covered_blocks_does_not_spend_the_draw_bound() {
    let dir = tempfile::tempdir().unwrap();
    let meta = empty_anchor(dir.path());
    write_segment(dir.path(), &meta, &empty_blocks(101, 20_100), 3).unwrap();
    let mut state = empty_state();
    state.register(Address::repeat_byte(5), 5);
    anchor(dir.path(), 30_000, &state);
    write_segment(dir.path(), &meta, &empty_blocks(30_001, 30_001), 3).unwrap();
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    std::fs::remove_file(rise_history::anchor_path(dir.path(), 100)).unwrap();
    anchor_of_another_revision(dir.path(), 100);
    let args = HistoryArgs {
        users_per_point: 1,
        ..args(dir.path(), 1)
    };
    let report = history(&args).unwrap();
    assert_eq!(
        (report.samples, report.set_aside_blocks),
        (1, 20_000),
        "{report:?}"
    );
}

/// When the draws do trip their bound with ranges set aside, the message says so: the covered blocks that remain
/// lie in no range (here, blocks 101 to 105 of an anchor that is gone) and the held range's blocks are not covered.
#[test]
fn a_run_that_trips_its_bound_names_the_ranges_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    let meta = empty_anchor(dir.path());
    write_segment(dir.path(), &meta, &empty_blocks(101, 105), 3).unwrap();
    anchor(dir.path(), 300, &empty_state());
    write_segment(dir.path(), &meta, &empty_blocks(301, 305), 3).unwrap();
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    std::fs::remove_file(rise_history::anchor_path(dir.path(), 100)).unwrap();
    std::fs::remove_file(rise_history::anchor_path(dir.path(), 300)).unwrap();
    anchor_of_another_revision(dir.path(), 300);
    let mut state = empty_state();
    state.register(Address::repeat_byte(5), 5);
    anchor(dir.path(), 200, &state);
    write_segment(dir.path(), &meta, &empty_blocks(201, 205), 3).unwrap();
    let error = history(&args(dir.path(), 1)).unwrap_err().to_string();
    assert!(
        error.ends_with(
            "0 of 1 samples taken in 2000 draws; state ranges set aside, their anchors written by another \
             reducer: 1"
        ),
        "{error}"
    );
}

/// The bound: every covered block lies outside the one range that has an account (the index was built over blocks
/// 101 to 105 of an anchor that is gone; the log now holds an anchor at 200 with an account), so no draw takes a
/// sample. The run ends at the limit, `samples * 1,000 + 1,000` draws, naming how many it made.
#[test]
fn the_draws_stop_at_their_bound() {
    let dir = tempfile::tempdir().unwrap();
    let meta = empty_anchor(dir.path());
    write_segment(dir.path(), &meta, &empty_blocks(101, 105), 3).unwrap();
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    std::fs::remove_file(rise_history::anchor_path(dir.path(), 100)).unwrap();
    let mut state = empty_state();
    state.register(Address::repeat_byte(5), 5);
    anchor(dir.path(), 200, &state);
    write_segment(dir.path(), &meta, &empty_blocks(201, 205), 3).unwrap();
    let error = history(&args(dir.path(), 1)).unwrap_err().to_string();
    assert!(
        error.ends_with("0 of 1 samples taken in 2000 draws"),
        "{error}"
    );
}

#[test]
fn a_changed_stored_value_is_found() {
    let dir = copy_of_the_fixture();
    // Every account's record says it holds 7 and lists no market.
    {
        let index = Index::open(&dir.path().join("index")).unwrap();
        let mut keys = Vec::new();
        index
            .visit("hacc", |k, _| {
                keys.push((
                    u32::from_be_bytes(k[..4].try_into().unwrap()),
                    Pos {
                        block: u32::from_be_bytes(k[4..8].try_into().unwrap()),
                        tx: u16::from_be_bytes(k[8..10].try_into().unwrap()),
                    },
                ))
            })
            .unwrap();
        let mut batch = index.batch();
        for (user, pos) in keys {
            let head = AccountHead {
                address: Some(Address::ZERO),
                stored: Some(I256::try_from(7).unwrap()),
                margin_scale: 0,
                markets: Vec::new(),
                spot: None,
            };
            batch.head(user, pos, &head).unwrap();
        }
        index.write(batch, &[]).unwrap();
    }
    let report = history(&args(dir.path(), 100)).unwrap();
    assert!(report.different > 0, "{report:?}");
}
