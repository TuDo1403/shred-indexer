//! Replay mode: the plugins over a past range of the recorded log, with no chain behind it.
//!
//! The state at the block before the range comes from history (`rise-history`), and each block of the range
//! goes through the same host a live run has, in the order the live pending side drives it: the transactions
//! one by one, a flush at the end of the block, the block's time (from its timestamp, as a seal moves it live)
//! and the host told the block is sealed, as every block of the log is. What a replay has no use for is left out:
//! no shreds, no rollback, no sealed side (a reducer error ends the replay, so nothing is ever in doubt to be
//! settled), no feed, no metrics.
//!
//! A replay only reads the log directory. Everything it writes is under `out`: the plugins' intents and alerts
//! (`intents.jsonl`, `alerts.jsonl`) and what each worker writes when the range ends.
//!
//! A range is replayed only when the log wholly covers it: the state at its start is reachable, every block of
//! it is in the log and no stop is recorded in it. Otherwise it is refused before any block runs, with the ranges
//! that are covered.

use std::{path::Path, time::Instant};

use eyre::{WrapErr, bail};
use rise_history::{History, apply_block_with};
use rise_log::Reader;
use rise_plugin::{At, Dapp};
use rise_source::Block;
use tracing::info;

use crate::{
    glue::Plugins,
    host::{Host, HostReport},
};

/// Replays blocks `from..=to` of the log `log` through `plugins`, and ends them with their output under `out`.
/// `labels` are the contracts labels of the log's segments that carry state for `D` (see [`History::open`]).
pub fn replay<D: Dapp>(
    log: &Path,
    labels: &'static [&'static str],
    from: u64,
    to: u64,
    plugins: Plugins<D>,
    out: &Path,
) -> eyre::Result<HostReport> {
    run_range(log, labels, from, to, plugins, out)?.finish_into(out)
}

/// [`replay`] up to its end: the host after block `to`, its workers not yet ended, so that what they hold at
/// `to` can be read (`Host::probe`) before [`Host::finish_into`].
pub fn run_range<D: Dapp>(
    log: &Path,
    labels: &'static [&'static str],
    from: u64,
    to: u64,
    plugins: Plugins<D>,
    out: &Path,
) -> eyre::Result<Host<D>> {
    outside(log, out)?;
    let reader =
        Reader::open(log).wrap_err_with(|| format!("opening the log {}", log.display()))?;
    // The history takes a copy of the listing, not a second listing of the log.
    let history = History::<D>::with_reader(log, reader.clone(), labels)?;
    let start = covered(&reader, &history, labels, from, to)?;
    info!(
        from,
        to,
        state_from = start.from,
        state_replayed = start.replayed,
        "replay covered"
    );
    let blocks = reader
        .blocks(from, to)
        .map(|logged| Ok(logged?.into_block()));
    run_from(start.state, start.block, blocks, plugins, out)
}

/// `out` is not in the log directory: a replay writes under `out` and only reads `log`, which this makes true
/// whatever path it is given. `out` need not exist, so its nearest ancestor that does is resolved (symlinks
/// included) and compared with the log's own resolved path.
fn outside(log: &Path, out: &Path) -> eyre::Result<()> {
    let resolved = |path: &Path| {
        path.canonicalize()
            .wrap_err_with(|| format!("resolving {}", path.display()))
    };
    // An ancestor that cannot be looked at is passed for the next one up, which is safe: the replay's first write is
    // `create_dir_all(out)`, which fails on the same path before anything is written, inside the log or not.
    let near = out
        .ancestors()
        .find(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.exists())
        .unwrap_or_else(|| Path::new("."));
    eyre::ensure!(
        !resolved(near)?.starts_with(resolved(log)?),
        "--out {} is inside the log directory {}: a replay only reads the log",
        out.display(),
        log.display()
    );
    Ok(())
}

/// The loop of a replay over `blocks`, which must follow the block `at` that `state` is as of, in order and
/// without a gap: [`run_range`] after it has found them in the log. Separate so that a state that was changed on
/// purpose can be replayed, and compared with what the same blocks give without the host.
pub fn run_from<D: Dapp>(
    state: D::State,
    at: u64,
    blocks: impl IntoIterator<Item = eyre::Result<Block>>,
    mut plugins: Plugins<D>,
    out: &Path,
) -> eyre::Result<Host<D>> {
    let began = Instant::now();
    let mut d = D::new(state);
    // The intents the start's records raise are judged at the block the state is of.
    plugins.options.effects = Some(out.to_path_buf());
    plugins.options.block = at;
    // A replay has no deadline, and its rows feed what is proved from them: none may be dropped.
    plugins.options.lossless = true;
    std::fs::create_dir_all(out).wrap_err_with(|| format!("creating {}", out.display()))?;
    let mut host = Host::start(plugins.hosted, &plugins.options, &mut d)?;
    let mut count = 0_u64;
    for block in blocks {
        let block = block?;
        count += 1;
        replay_block(&mut d, &mut host, &block)?;
    }
    info!(
        blocks = count,
        millis = began.elapsed().as_millis(),
        "replay reached the end of its range"
    );
    Ok(host)
}

/// One block of a replay, as the live pending side drives the host: the transactions one by one, a flush at the end
/// of the block, the block's time and the block sealed. `block` must directly follow the one `d` and `host` are
/// at, with no gap. Fails, after the block's transactions have run, when the reducer failed on one of them.
pub fn replay_block<D: Dapp>(d: &mut D, host: &mut Host<D>, block: &Block) -> eyre::Result<()> {
    let mut failed = None;
    apply_block_with(d, block, None, |d, tx| {
        host.before_tx(d, block.number);
        let errors = d.apply(block.number, block.timestamp, tx, None).errors;
        if errors > 0 && failed.is_none() {
            let text = d.first_error().unwrap_or("a reducer error");
            failed = Some((tx.tx_index, text.to_owned()));
        }
        let at = At {
            block: block.number,
            tx: tx.tx_index,
        };
        host.note_tx(d, tx, errors > 0, at, None);
    });
    // A state the reducer failed on is not exact, and nothing seals or settles it here: history refuses
    // such a block too.
    if let Some((tx_index, error)) = failed {
        bail!(
            "the reducer failed at block {}, transaction {tx_index}: {error}",
            block.number
        );
    }
    host.flush(d);
    host.time_moved(
        d,
        At {
            block: block.number,
            tx: 0,
        },
        block.timestamp,
    );
    // Every block of the log is sealed. Without this a plugin keeps what it publishes for a rollback's
    // republish, which never comes, for the whole range.
    host.sealed(d, block.number);
    Ok(())
}

/// The state at the block before `from`, once the log and history cover `from..=to` wholly: the log holds
/// every block of it, no stop is recorded in `from - 1..=to` and the state at its start is reachable. Otherwise
/// the error names the ranges that are covered.
fn covered<D: Dapp>(
    reader: &Reader,
    history: &History<D>,
    labels: &[&str],
    from: u64,
    to: u64,
) -> eyre::Result<rise_history::StateAt<D::State>> {
    let held = reader.coverage_of(labels);
    let refuse = |why: String| {
        // A range whose anchor another reducer wrote holds no state for this build: its refusal is `why`, not a hold.
        let state: Vec<_> = history
            .held_and_set_aside()
            .0
            .iter()
            .map(|range| (range.anchor, range.last))
            .collect();
        eyre::eyre!(
            "blocks {from}..={to} are not wholly covered: {why} (the log holds blocks {}; state is held for \
             blocks {})",
            ranges(&held),
            ranges(&state)
        )
    };
    let Some(before) = from.checked_sub(1).filter(|_| from <= to) else {
        bail!("blocks {from}..={to} are not a range: from is at least 1 and at most to");
    };
    if !held.iter().any(|&(a, b)| a <= from && to <= b) {
        return Err(refuse("the log lacks some of them".to_owned()));
    }
    // A stop is a block the state could not be carried through: nothing replays through it, and a replay that
    // met one would answer, or fail, after blocks had run.
    if let Some(stop) = history
        .stops()
        .iter()
        .find(|stop| (before..=to).contains(&stop.block))
    {
        return Err(refuse(format!(
            "a stop is recorded at block {}: {}",
            stop.block, stop.cause
        )));
    }
    history
        .state_at(before, None)
        .map_err(|error| refuse(error.to_string()))
}

/// Inclusive ranges as `first-last, first-last`; `none` for no range.
fn ranges(ranges: &[(u64, u64)]) -> String {
    if ranges.is_empty() {
        return "none".to_owned();
    }
    let text: Vec<_> = ranges
        .iter()
        .map(|(first, last)| format!("{first}-{last}"))
        .collect();
    text.join(", ")
}
