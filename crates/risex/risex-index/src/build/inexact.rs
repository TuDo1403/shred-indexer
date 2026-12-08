//! The inexact pass of the builder: the positions the reducer could not make exact (`inex`) and each account's and
//! market's history (`hacc`, `hleg`, `hmkt`, `hblk`).
//!
//! Unlike the event pass in `build.rs`, which reads the sealed segments alone, this pass replays the log with the
//! reducer from the state engine's history, inside the state ranges. It is its own module so that the reducer and
//! the history are named here alone, and `build.rs` keeps the loop and the event pass.

use std::{path::Path, sync::atomic::Ordering, time::Instant};

use rise_history::{HistoryError, StateRange};
use risex_dapp::{
    Risex,
    history::{History, InexactAt, apply_block_observed},
};

use super::{BuildReport, InexactError, Pass};
use crate::{
    Index, IndexError, InexactMark, Pos, Table,
    history::Recorder,
    ranges::{merge, subtract},
};

/// Replays the log inside its state ranges, the sealed part of them, and indexes what the reducer could not
/// make exact. It starts from the state at the block before what `inex` lacks (a history snapshot or the
/// anchor, then a replay: the state engine's own), makes no chain call, and covers only blocks a checked
/// run already made state for. A range whose anchor another reducer wrote has no state to start from: it is set
/// aside, and the ranges after it are built. Any other error of a range's state is returned after them, the first
/// of them: each later one is said (`warn`) at every pass, with the range's anchor, as the first is by the caller.
pub(in crate::build) fn index_inexact(
    index: &Index,
    log: &Path,
    pass: &mut Pass<'_>,
    report: &mut BuildReport,
) -> Result<(), InexactError> {
    if pass.seen.is_empty() {
        return Ok(());
    }
    // No anchors directory: no state to replay from. Any other error of looking is the disk's: it fails the pass, so
    // that the build's warning for the pass names the path, and the build goes on with the other tables.
    let anchors = rise_history::anchors_dir(log);
    let found = anchors.try_exists().map_err(|error| {
        IndexError::Io(std::io::Error::new(
            error.kind(),
            format!("{}: {error}", anchors.display()),
        ))
    })?;
    if !found {
        return Ok(());
    }
    // The history takes a copy of the pass's listing: no second look at the directory, and no head read. Its
    // anchors and stops are read from the directory now, as they are at every pass.
    let history = risex_dapp::history::open_with(log, pass.reader.clone())?;
    // The replays' ranges are what was sealed now; what is sealed later waits for the next pass.
    let sealed = merge(pass.seen.clone());
    let stop = pass.stop;
    // What `inex` covers was replayed from the state ranges of its time. A new anchor inside it (a start registers the
    // snapshot it begins from as one when no state range holds its block, and an import always) means the state
    // engine now answers from an imported state there. A stop recorded inside it, a hole in the log (a segment moved
    // out or misnamed) or a segment of another contracts label ends a range before blocks `inex` holds. So the marks
    // are replayed from the ranges that stand now, whichever of them it was: the warning says what was seen, not which.
    let ranges = history.state_ranges();
    let allowed: Vec<(u64, u64)> = ranges.iter().map(|r| (r.anchor + 1, r.last)).collect();
    let inside = |&(a, b): &(u64, u64)| allowed.iter().any(|&(lo, hi)| lo <= a && b <= hi);
    if !index.coverage(Table::Inex)?.iter().all(inside) {
        tracing::warn!(
            "what the inexact index covers is no longer inside the state ranges (an anchor, a stop, a hole in the \
             log or a segment of another contracts label changed them); it is built again"
        );
        index.drop_inex()?;
    }
    // The first error of a range whose state could not be had, for after the ranges that can.
    let mut failed = None;
    'ranges: for range in ranges {
        // The anchor's block holds the imported state: its marks, if any, are not in the log.
        let lo = range.anchor + 1;
        for &(a, b) in &sealed {
            let piece = (a.max(lo), b.min(range.last));
            if piece.0 > piece.1 {
                continue;
            }
            for (from, to) in subtract(&[piece], &index.coverage(Table::Inex)?) {
                if stop.load(Ordering::Relaxed) {
                    break 'ranges;
                }
                match replay_inexact(index, &history, range, (from, to), pass, report) {
                    // What the range's anchor says decides it for every piece of it, so the rest are not tried.
                    Err(InexactError::History(error)) => {
                        set_aside_or_keep(index, range.anchor, error, &mut failed);
                        continue 'ranges;
                    }
                    other => other?,
                }
            }
        }
    }
    failed.map_or(Ok(()), |error| Err(error.into()))
}

/// A range whose state could not be had: another reducer's anchor is no damage and nothing here can change it, so
/// the range is set aside, and said so once through this handle (a service passes every minute); any other error is
/// kept, the first, to be returned after the ranges that can be built. Each later one is said, with the range's
/// anchor: the pass returns one error, and a second damaged range would be named only after the first is repaired.
fn set_aside_or_keep(
    index: &Index,
    anchor: u64,
    error: HistoryError,
    failed: &mut Option<HistoryError>,
) {
    if error.other_reducer().is_none() {
        if failed.is_none() {
            *failed = Some(error);
        } else {
            tracing::warn!(anchor, %error, "another range cannot be built either; the pass returns the first error");
        }
    } else if index.first_aside(anchor) {
        tracing::warn!(anchor, %error, "{}", rise_history::SET_ASIDE);
    }
}

/// The mark that the reducer's report `at` makes in block `number`.
fn mark_of(at: &InexactAt, number: u32) -> Result<InexactMark, IndexError> {
    let tx =
        u16::try_from(at.tx_index).map_err(|_| IndexError::Overflow("transactions in a block"))?;
    Ok(InexactMark {
        user: at.user,
        pos: Pos { block: number, tx },
        market: at.market,
        reason: at.why,
    })
}

/// Blocks of `inex` coverage written at once.
const INEX_BATCH: u64 = 1_000;

/// Replays the blocks `from..=to`, a piece of `range`, from the state at the block before `from`. That block lies
/// within the range (`from` is past its anchor, and `to` is not past its last block), so the caller's range is the one
/// `state_at` would find, and the engine is not asked to list the state ranges again for it.
fn replay_inexact(
    index: &Index,
    history: &History,
    range: StateRange,
    (from, to): (u64, u64),
    pass: &mut Pass<'_>,
    report: &mut BuildReport,
) -> Result<(), InexactError> {
    let started = Instant::now();
    let mut risex = Risex::new(history.state_at_in(range, from - 1, None)?.state);
    let reader = pass.reader;
    // The state at the block before `from` is in the history tables when `inex` covers that block; otherwise
    // it starts a state range (an anchor), and its values are written first.
    let held = index
        .coverage(Table::Inex)?
        .iter()
        .any(|&(a, b)| a < from && from <= b + 1);
    let before = u32::try_from(from - 1).map_err(|_| IndexError::Overflow("block numbers"))?;
    let mut recorder = Recorder::start(
        &mut risex.state,
        Pos {
            block: before,
            tx: u16::MAX,
        },
        !held,
    );
    let (mut batch, mut chunk_from, mut marks) = (index.batch(), from, 0u64);
    recorder.commit(&mut batch)?;
    for logged in reader.blocks(from, to) {
        let logged = logged?;
        let block = logged.into_block();
        let number =
            u32::try_from(block.number).map_err(|_| IndexError::Overflow("block numbers"))?;
        if block
            .txs
            .last()
            .is_some_and(|tx| tx.tx_index > u32::from(u16::MAX))
        {
            return Err(IndexError::Overflow("transactions in a block").into());
        }
        let reported = apply_block_observed(&mut risex, &block, |state, tx| match tx {
            None => recorder.time_moved(
                state,
                Pos {
                    block: number,
                    tx: 0,
                },
            ),
            // The index fits: checked above.
            Some(tx) => recorder.after_tx(
                state,
                Pos {
                    block: number,
                    tx: tx.tx_index as u16,
                },
            ),
        });
        if let Some((tx_index, error)) = reported.errors.first() {
            // A checked run stops state at the first such error, so this is a log the state ranges and the
            // replay disagree on: cover nothing past the last good block and fail the pass, which says where.
            // What the recorder kept of this block is dropped with it.
            recorder.discard();
            if block.number > chunk_from {
                index.write(batch, &[(Table::Inex, chunk_from, block.number - 1)])?;
            }
            return Err(rise_history::HistoryError::Reducer {
                block: block.number,
                tx_index: *tx_index,
                error: error.clone(),
            }
            .into());
        }
        recorder.commit(&mut batch)?;
        batch.header(number, &block.hash, block.timestamp);
        for at in &reported.inexact {
            batch.inex(mark_of(at, number)?);
            marks += 1;
        }
        report.inexact_blocks += 1;
        if block.number + 1 - chunk_from >= INEX_BATCH && block.number < to {
            index.write(batch, &[(Table::Inex, chunk_from, block.number)])?;
            (batch, chunk_from) = (index.batch(), block.number + 1);
            // The replay's state stays in memory, so the event index of segments sealed meanwhile does not
            // wait for a rebuild that can take an hour. A segment sealed while this catch-up runs is caught
            // at the next batch: `seen` is the list the catch-up itself read. The order is fixed, so that
            // a stop is always followed by the return, never by another batch.
            if let Some(indexed) = pass.catch_up(index, report)? {
                // The log keeps the name an operator searches for this pass: "replay".
                tracing::info!(
                    from,
                    through = block.number,
                    indexed,
                    "the replay pass gave way to newly sealed segments"
                );
            }
            (pass.progress)(index);
            if pass.stop.load(Ordering::Relaxed) {
                finish_replay(report, &recorder, marks, (from, block.number), started);
                return Ok(());
            }
        }
    }
    index.write(batch, &[(Table::Inex, chunk_from, to)])?;
    finish_replay(report, &recorder, marks, (from, to), started);
    Ok(())
}

/// Adds what a replay of `from..=to` wrote to the report, and logs it.
fn finish_replay(
    report: &mut BuildReport,
    recorder: &Recorder,
    marks: u64,
    (from, to): (u64, u64),
    started: Instant,
) {
    report.changes += recorder.changes;
    report.change_bytes += recorder.bytes;
    report.inexact += marks;
    tracing::info!(
        from,
        to,
        marks,
        millis = started.elapsed().as_millis() as u64,
        "indexed inexact positions"
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::atomic::AtomicBool;

    use rise_log::Reader;
    use risex_state::reduce::Inexact;

    use super::*;

    /// An anchors directory that cannot be looked at (a link to itself) fails the pass with the disk's error, which the
    /// build says and goes on from; it is not a log with no anchors, whose pass has nothing to replay and returns.
    #[test]
    fn an_anchors_directory_that_cannot_be_looked_at_fails_the_inexact_pass() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path();
        std::fs::create_dir(log.join(rise_log::SEGMENTS_DIR)).unwrap();
        let index = Index::open(&log.join(crate::INDEX_DIR)).unwrap();
        let (reader, stop) = (Reader::open(log).unwrap(), AtomicBool::new(false));
        let mut pass = Pass {
            stop: &stop,
            seen: vec![(1, 1)],
            reader: &reader,
            latest: None,
            progress: &mut |_| {},
        };
        let mut run = || index_inexact(&index, log, &mut pass, &mut BuildReport::default());
        run().expect("no anchors directory: nothing to replay");
        let anchors = rise_history::anchors_dir(log);
        std::os::unix::fs::symlink(&anchors, &anchors).unwrap();
        let error = run().unwrap_err();
        assert!(
            matches!(error, InexactError::Index(IndexError::Io(_))),
            "{error}"
        );
        assert!(error.to_string().contains("anchors"), "{error}");
    }

    /// Whatever reason the replay reports is the one stored for the position and read back: the reducer's tests
    /// produce each reason, and this follows a report of each through the write the replay makes.
    #[test]
    fn every_reason_the_replay_reports_is_stored_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let index = Index::open(dir.path()).unwrap();
        let reasons = [
            Inexact::TakerFlip,
            Inexact::IsolatedMakerCredit,
            Inexact::RestingGap,
        ];
        let mut batch = index.batch();
        for (tx_index, why) in (0..).zip(reasons) {
            let at = InexactAt {
                tx_index,
                market: 1,
                user: 7,
                why,
            };
            batch.inex(mark_of(&at, 5).unwrap());
        }
        index.write(batch, &[(Table::Inex, 5, 5)]).unwrap();
        let read: Vec<_> = index
            .inexact(7, 5, 5)
            .unwrap()
            .iter()
            .map(|m| (m.pos.tx, m.reason))
            .collect();
        assert_eq!(read, [(0, reasons[0]), (1, reasons[1]), (2, reasons[2])]);
    }
}
