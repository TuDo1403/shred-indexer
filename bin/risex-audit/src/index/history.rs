//! `index history`: the stored changes against the state engine. At points drawn across what `inex` covers,
//! every sampled account's view joined from the history tables (`view_of` of the record and the market rows)
//! must equal `account_view` of the state the engine replays, and each block's hash and time must be the
//! engine's. A sample the tables cannot answer (an account with no record, a market without a book) is the
//! replay's in the API, and is counted as fallen back.

use rise_history::StateRange;
use risex_dapp::history::History;
use risex_index::{Index, Pos, Table, point_keys};
use risex_state::state::State;
use risex_views::{MarketRow, account_record, account_view, market_row, view_of};
use serde::Serialize;

use super::{HistoryArgs, open};

/// A tiny generator: the draws need spread, not randomness.
struct Draw(u64);

impl Draw {
    const fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[usize::try_from(self.below(of.len() as u64)).unwrap_or(0)]
    }
}

/// One thing that is not the engine's.
#[derive(Debug, Serialize)]
pub struct Difference {
    /// The block of the point.
    pub block: u64,
    /// The transaction of the point; `None` for the end of the block.
    pub tx: Option<u32>,
    /// The user, when the difference is an account's.
    pub user: Option<u32>,
    /// What differs: `view`, `address`, `missing_record`, `rows`, `header`.
    pub kind: &'static str,
    /// The stored value and the engine's, as text.
    pub detail: String,
}

/// Result of `index history`.
#[derive(Debug, Default, Serialize)]
pub struct HistoryReport {
    /// Points drawn (a replay each).
    pub points: u64,
    /// Account samples: a point and a user.
    pub samples: u64,
    /// Samples whose stored view was compared with the replay's.
    pub compared: u64,
    /// Samples the tables could not answer, which the API replays.
    pub fell_back: u64,
    /// Differences found.
    pub different: u64,
    /// The first differences.
    pub differences: Vec<Difference>,
    /// State ranges left out because another reducer wrote their anchors: this build has no state there to compare
    /// with ([`rise_history::SET_ASIDE`]), so no point is drawn in them.
    pub left_out_ranges: u64,
    /// The blocks `inex` covers after the anchors of those ranges, which no sample could be drawn from.
    pub left_out_blocks: u64,
}

/// Users that hold something in `state`, and all of them.
fn users(state: &State) -> (Vec<u32>, Vec<u32>) {
    let mut held: Vec<u32> = state
        .balances()
        .filter(|(_, balance)| !balance.is_zero())
        .map(|((_, user), _)| user)
        .chain(
            state
                .positions()
                .filter(|(_, position)| position.size != 0)
                .map(|((_, user), _)| user),
        )
        .collect();
    held.sort_unstable();
    held.dedup();
    // Sorted too: `accounts` iterates a randomly seeded map, and `--seed` must give the same samples.
    let mut all: Vec<u32> = state.accounts().map(|(user, _)| user).collect();
    all.sort_unstable();
    (held, all)
}

/// The most differences listed; the count goes on.
const LISTED: usize = 50;

/// What one run compares against: the tables, the engine, and the report so far.
struct Run<'a> {
    index: &'a Index,
    engine: &'a History,
    report: HistoryReport,
}

/// A point: a block and the transaction after which the state is asked, `None` for the end of the block.
#[derive(Clone, Copy)]
struct Point {
    block: u64,
    tx: Option<u32>,
}

impl Run<'_> {
    fn differ(&mut self, at: Point, user: Option<u32>, kind: &'static str, detail: String) {
        self.report.different += 1;
        if self.report.differences.len() < LISTED {
            self.report.differences.push(Difference {
                block: at.block,
                tx: at.tx,
                user,
                kind,
                detail,
            });
        }
    }

    /// Compares the block's header, the market rows and `per_point` sampled accounts at `at`, in the range
    /// that starts at `anchor`.
    fn point(
        &mut self,
        at: Point,
        anchor: u64,
        draw: &mut Draw,
        per_point: usize,
        left: u64,
    ) -> eyre::Result<()> {
        let reached = self.engine.state_at(at.block, at.tx)?;
        let state = &reached.state;
        let (pos, since) = point_keys(at.block, at.tx, anchor).ok_or_else(|| {
            eyre::eyre!(
                "block {} or anchor {anchor} does not fit a position",
                at.block
            )
        })?;
        self.report.points += 1;
        let header = self.index.header(at.block)?;
        if header != Some((reached.hash, reached.timestamp)) {
            self.differ(
                at,
                None,
                "header",
                format!("{header:?} against {:#x}", reached.hash),
            );
        }
        let rows = self.index.rows_at(pos, since)?;
        let mut markets: Vec<_> = state
            .markets()
            .filter_map(|(market, _)| market_row(state, market))
            .collect();
        markets.sort_by_key(|row| row.market);
        if rows != markets {
            let detail = format!("{} rows stored, {} markets", rows.len(), markets.len());
            self.differ(at, None, "rows", detail);
        }
        let bookless = rows.iter().any(|row| !row.has_book);
        let (held, all) = users(state);
        // A state with no account has no user to draw: its header and rows were compared above.
        if all.is_empty() {
            return Ok(());
        }
        for i in 0..per_point.min(usize::try_from(left).unwrap_or(usize::MAX)) {
            // Two thirds of the samples hold something: the empty accounts are all one thing.
            let user = if i % 3 == 2 || held.is_empty() {
                draw.pick(&all)
            } else {
                draw.pick(&held)
            };
            self.report.samples += 1;
            if bookless {
                self.report.fell_back += 1;
                continue;
            }
            self.account(at, user, (pos, since), &rows, state)?;
        }
        Ok(())
    }

    fn account(
        &mut self,
        at: Point,
        user: u32,
        (pos, since): (Pos, Pos),
        rows: &[MarketRow],
        state: &State,
    ) -> eyre::Result<()> {
        let Some(record) = self.index.record_at(user, pos, since)? else {
            self.report.fell_back += 1;
            // No record is right only for an account that holds nothing.
            let empty = account_record(state, user);
            if !empty.legs.is_empty() || empty.stored.is_some_and(|s| !s.is_zero()) {
                self.differ(at, Some(user), "missing_record", format!("{empty:?}"));
            }
            return Ok(());
        };
        self.report.compared += 1;
        let stored = view_of(&record, |m| rows.iter().find(|r| r.market == m).copied());
        let replayed = account_view(state, user);
        if stored != replayed {
            self.differ(
                at,
                Some(user),
                "view",
                format!("{stored:?} against {replayed:?}"),
            );
        } else if record.address != state.account(user) {
            let detail = format!("{:?} against {:?}", record.address, state.account(user));
            self.differ(at, Some(user), "address", detail);
        }
        Ok(())
    }
}

/// `covered` less the blocks a point can be drawn at in `range`: after its anchor, up to its last block.
fn without(covered: Vec<(u64, u64)>, range: &StateRange) -> Vec<(u64, u64)> {
    let (first, last) = (range.anchor + 1, range.last);
    covered
        .into_iter()
        .flat_map(|(a, b)| [(a, b.min(first - 1)), (a.max(last + 1), b)])
        .filter(|(a, b)| a <= b)
        .collect()
}

/// What a run says when it trips a bound and ranges were left out of its draws.
fn left_out(ranges: u64) -> String {
    if ranges == 0 {
        return String::new();
    }
    format!("; state ranges left out, their anchors written by another reducer: {ranges}")
}

/// `index history`.
pub fn history(args: &HistoryArgs) -> eyre::Result<HistoryReport> {
    let index = open(&args.log)?;
    let engine = risex_dapp::history::open(&args.log)?;
    // The engine answers a point in a set-aside range with its anchor's reducer error, and `inex` keeps what the old
    // build indexed there: the draws are made in the ranges this build has state in.
    let (ranges, set_aside) = engine.held_and_set_aside();
    let size = |covered: &[(u64, u64)]| covered.iter().map(|&(a, b)| b - a + 1).sum::<u64>();
    let covered = index.coverage(Table::Inex)?;
    let covered_all = size(&covered);
    eyre::ensure!(
        covered_all > 0,
        "the index has no history to compare: `inex` covers nothing"
    );
    // The draws are over what `inex` covers less the set-aside ranges, so the bound below is not spent on them.
    let covered = set_aside.iter().fold(covered, without);
    let total = size(&covered);
    eyre::ensure!(
        set_aside.is_empty() || (total > 0 && !ranges.is_empty()),
        "no covered block lies in a state range this build has state in: {}",
        rise_history::SET_ASIDE
    );
    // Only a shortcut for the draws below, and sound because an account is never removed from a state: a range whose
    // last state has none has none anywhere in it. A range that cannot be replayed may have one, and the draws meet it
    // as they always did.
    let any_account =
        ranges
            .iter()
            .filter(|r| r.anchor < r.last)
            .any(|r| match engine.state_at(r.last, None) {
                Ok(reached) => reached.state.accounts().next().is_some(),
                Err(_) => true,
            });
    eyre::ensure!(
        any_account,
        "too few covered blocks lie in a state range with an account: 0 of {} samples taken, none of the ranges \
         has one{}",
        args.samples,
        left_out(set_aside.len() as u64)
    );
    let mut draw = Draw(args.seed);
    let mut run = Run {
        index: &index,
        engine: &engine,
        report: HistoryReport {
            left_out_ranges: set_aside.len() as u64,
            left_out_blocks: covered_all - total,
            ..HistoryReport::default()
        },
    };
    // A draw that lands in no state range takes no sample: bound them, or a log whose covered blocks
    // all lie outside the ranges would never end.
    let mut draws = 0u64;
    while run.report.samples < args.samples {
        eyre::ensure!(
            draws < args.samples.saturating_mul(1_000).saturating_add(1_000),
            "too few covered blocks lie in a state range with an account: {} of {} samples taken in {draws} draws{}",
            run.report.samples,
            args.samples,
            left_out(run.report.left_out_ranges)
        );
        draws += 1;
        let mut offset = draw.below(total);
        let block = covered
            .iter()
            .find_map(|&(a, b)| {
                let size = b - a + 1;
                if offset < size {
                    return Some(a + offset);
                }
                offset -= size;
                None
            })
            .unwrap_or(covered[0].0);
        let tx = (draw.below(2) == 0).then(|| u32::try_from(draw.below(600)).unwrap_or(0));
        let Some(range) = ranges.iter().find(|r| r.anchor < block && block <= r.last) else {
            continue;
        };
        let left = args.samples - run.report.samples;
        run.point(
            Point { block, tx },
            range.anchor,
            &mut draw,
            args.users_per_point.max(1),
            left,
        )?;
    }
    Ok(run.report)
}

/// Prints one JSON line per difference listed and then the summary; whether there was none and something was compared.
pub fn print_history(report: &HistoryReport) -> eyre::Result<bool> {
    for difference in &report.differences {
        println!("{}", serde_json::to_string(difference)?);
    }
    println!(
        "{}",
        serde_json::json!({
            "points": report.points,
            "samples": report.samples,
            "compared": report.compared,
            "fell_back": report.fell_back,
            "different": report.different,
            "left_out_ranges": report.left_out_ranges,
            "left_out_blocks": report.left_out_blocks,
        })
    );
    // A run that compared nothing (every sample fell back) proved nothing.
    Ok(report.different == 0 && report.compared > 0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

    use alloy::primitives::{Address, B256, I256};
    use alloy::sol_types::SolEvent;
    use rise_log::{LoggedBlock, LoggedLog, LoggedTx, Meta, write_segment};
    use risex_abi::RisexEvents as E;
    use risex_index::{AccountHead, Index, Pos, build::build};
    use risex_state::state::{Contracts, State};

    use super::*;

    fn copy_of_the_fixture() -> tempfile::TempDir {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/replay");
        let dir = tempfile::tempdir().unwrap();
        for file in ["anchors/26946852.snap", "segments/26946853-26946952.rxl"] {
            let to = dir.path().join(file);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(fixture.join(file), to).unwrap();
        }
        build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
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
        build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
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
        build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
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
        build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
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
    /// is taken: the run samples the range this build has state in, and says what it left out.
    #[test]
    fn a_range_whose_anchor_another_reducer_wrote_is_left_out_and_said() {
        let dir = tempfile::tempdir().unwrap();
        let meta = empty_anchor(dir.path());
        let mut blocks = empty_blocks(101, 110);
        blocks[0].txs.push(registration());
        write_segment(dir.path(), &meta, &blocks, 3).unwrap();
        let mut state = empty_state();
        state.register(Address::repeat_byte(5), 5);
        anchor(dir.path(), 200, &state);
        write_segment(dir.path(), &meta, &empty_blocks(201, 210), 3).unwrap();
        build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
        std::fs::remove_file(rise_history::anchor_path(dir.path(), 100)).unwrap();
        anchor_of_another_revision(dir.path(), 100);
        let args = HistoryArgs {
            users_per_point: 1,
            ..args(dir.path(), 40)
        };
        let report = history(&args).unwrap();
        assert_eq!((report.samples, report.different), (40, 0), "{report:?}");
        let said = serde_json::to_value(&report).unwrap();
        assert_eq!(said["left_out_ranges"], 1, "{said}");
        // The ten blocks `inex` covers after the anchor at 100.
        assert_eq!(said["left_out_blocks"], 10, "{said}");

        // With every range set aside there is nothing to compare: the run says so, not that no range has an account.
        std::fs::remove_file(rise_history::anchor_path(dir.path(), 200)).unwrap();
        anchor_of_another_revision(dir.path(), 200);
        let error = history(&args).unwrap_err().to_string();
        assert!(error.contains(rise_history::SET_ASIDE), "{error}");
    }

    /// The draws are over what `inex` covers less the set-aside ranges: one that holds nearly all of it does not spend
    /// the bound, which a draw there took no sample against. The one block the range this build has state in covers is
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
        build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
        std::fs::remove_file(rise_history::anchor_path(dir.path(), 100)).unwrap();
        anchor_of_another_revision(dir.path(), 100);
        let args = HistoryArgs {
            users_per_point: 1,
            ..args(dir.path(), 1)
        };
        let report = history(&args).unwrap();
        assert_eq!(
            (report.samples, report.left_out_blocks),
            (1, 20_000),
            "{report:?}"
        );
    }

    /// When the draws do trip their bound with ranges left out, the message says so: the covered blocks that remain lie
    /// in no range (here, blocks 101 to 105 of an anchor that is gone) and the held range's blocks are not covered.
    #[test]
    fn a_run_that_trips_its_bound_names_the_ranges_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let meta = empty_anchor(dir.path());
        write_segment(dir.path(), &meta, &empty_blocks(101, 105), 3).unwrap();
        anchor(dir.path(), 300, &empty_state());
        write_segment(dir.path(), &meta, &empty_blocks(301, 305), 3).unwrap();
        build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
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
                "0 of 1 samples taken in 2000 draws; state ranges left out, their anchors written by another reducer: 1"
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
        build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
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
                    markets: Vec::new(),
                };
                batch.head(user, pos, &head).unwrap();
            }
            index.write(batch, &[]).unwrap();
        }
        let report = history(&args(dir.path(), 100)).unwrap();
        assert!(report.different > 0, "{report:?}");
    }
}
