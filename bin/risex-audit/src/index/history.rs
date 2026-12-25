//! `index history`: the stored changes against the state engine. At points drawn across what `inex` covers,
//! every sampled account's view joined from the history tables (`view_of` of the record and the market rows)
//! must equal `account_view` of the state the engine replays, and each block's hash and time must be the
//! engine's. A sample the tables cannot answer (an account with no record, a market without a book) is the
//! replay's in the API, and is counted as fallen back.

use risex_dapp::history::History;
use risex_index::{Index, Pos, Table, point_keys, ranges::subtract};
use risex_state::{spot::Spot, state::State};
use risex_views::{MarketRow, account_record, account_view, market_row, spot_amounts, view_of};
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
    /// How many state ranges were set aside because another reducer wrote their anchors: this build has no state there
    /// to compare with ([`rise_history::SET_ASIDE`]), so no point is drawn in them. (`history status` lists them, as
    /// `set_aside_ranges`.)
    pub set_aside_range_count: u64,
    /// The blocks `inex` covers after the anchors of those ranges, which no sample could be drawn from.
    pub set_aside_blocks: u64,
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
        .chain(state.spot().into_iter().flat_map(Spot::users))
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
            let spot = empty.spot.as_ref().is_some_and(|tokens| !tokens.is_empty());
            if spot || !empty.legs.is_empty() || empty.stored.is_some_and(|s| !s.is_zero()) {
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
        } else if record.spot != spot_amounts(state, user) {
            let detail = format!("{:?} against {:?}", record.spot, spot_amounts(state, user));
            self.differ(at, Some(user), "spot", detail);
        } else if record.address != state.account(user) {
            let detail = format!("{:?} against {:?}", record.address, state.account(user));
            self.differ(at, Some(user), "address", detail);
        }
        Ok(())
    }
}

/// What a run says when it trips a bound and ranges were set aside, out of its draws.
fn set_aside_clause(ranges: u64) -> String {
    if ranges == 0 {
        return String::new();
    }
    format!("; state ranges set aside, their anchors written by another reducer: {ranges}")
}

/// `index history`.
pub fn history(args: &HistoryArgs) -> eyre::Result<HistoryReport> {
    let index = open(&args.log)?;
    let engine = risex_dapp::history::open(&args.log)?;
    // The engine answers a point in a set-aside range with its anchor's reducer error, and `inex` keeps what the old
    // build indexed there: the draws are made in the held ranges.
    let (ranges, set_aside) = engine.held_and_set_aside();
    let size = |covered: &[(u64, u64)]| covered.iter().map(|&(a, b)| b - a + 1).sum::<u64>();
    let covered = index.coverage(Table::Inex)?;
    let covered_all = size(&covered);
    eyre::ensure!(
        covered_all > 0,
        "the index has no history to compare: `inex` covers nothing"
    );
    // The draws are over what `inex` covers less the set-aside ranges, so the bound below is not spent on them. A
    // point is drawn after a range's anchor, up to its last block.
    let excluded: Vec<_> = set_aside
        .iter()
        .filter(|r| r.anchor < r.last)
        .map(|r| (r.anchor + 1, r.last))
        .collect();
    let covered = subtract(&covered, &excluded);
    let total = size(&covered);
    eyre::ensure!(
        set_aside.is_empty() || (total > 0 && !ranges.is_empty()),
        "no covered block lies in a held state range; anchors at blocks {}: {}",
        set_aside
            .iter()
            .map(|r| r.anchor.to_string())
            .collect::<Vec<_>>()
            .join(", "),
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
        set_aside_clause(set_aside.len() as u64)
    );
    let mut draw = Draw(args.seed);
    let mut run = Run {
        index: &index,
        engine: &engine,
        report: HistoryReport {
            set_aside_range_count: set_aside.len() as u64,
            set_aside_blocks: covered_all - total,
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
            set_aside_clause(run.report.set_aside_range_count)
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
            "set_aside_range_count": report.set_aside_range_count,
            "set_aside_blocks": report.set_aside_blocks,
        })
    );
    // A run that compared nothing (every sample fell back) proved nothing.
    Ok(report.different == 0 && report.compared > 0)
}

#[cfg(test)]
mod tests;
