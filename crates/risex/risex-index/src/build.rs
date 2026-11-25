//! The builder: reads the sealed segments of a log and writes what the index lacks.
//!
//! One segment's blocks are decoded once and written in one atomic batch together with their coverage, so the
//! store always answers exactly for what its coverage says. Segments are indexed oldest first, but any order
//! gives the same store: an address whose registration lies in a segment not indexed yet waits among the
//! pending entries, and moves to the account's timeline in the batch that registers it.
//!
//! The registry inside the newest anchor is read into `addr` before the segments: a log that begins after the
//! registrations names accounts only by address, which events alone cannot resolve.
//!
//! The open segment is not indexed: the index trails the head by up to one segment.

use std::{
    collections::HashMap,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use alloy::primitives::{Address, B256};
use rise_log::Reader;
use risex_abi::decode_raw;
use risex_dapp::{
    Risex,
    history::{History, apply_block_observed},
};
use risex_state::reduce::Inexact;
use serde::Serialize;

use crate::{
    Batch, Index, IndexError, InexactMark, Named, Pos, Table, history::Recorder, named, registers,
};

/// What a build did.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct BuildReport {
    /// Blocks indexed.
    pub blocks: u64,
    /// Transactions indexed.
    pub txs: u64,
    /// Logs read.
    pub logs: u64,
    /// Logs that do not decode (an event of a version no longer deployed, or a malformed one): they count
    /// under their topic in `kind` and nowhere else.
    pub undecodable: u64,
    /// Logs that name an address with no user id known yet. Their entries wait under the address.
    pub unattributed: u64,
    /// Addresses learned from an anchor's registry (not counting ones events had already registered).
    pub seeded: u64,
    /// Entries written to `acct`, pending ones that moved included.
    pub acct: u64,
    /// Entries written to `txh`.
    pub txh: u64,
    /// Entries written to `kind`.
    pub kind: u64,
    /// Blocks replayed to find inexact positions (the replay that brings the reducer's state to where it
    /// starts is not counted).
    pub inexact_blocks: u64,
    /// Inexact positions written.
    pub inexact: u64,
    /// Values written to the history tables (an account's head or leg, a market's row).
    pub changes: u64,
    /// The encoded bytes of those values.
    pub change_bytes: u64,
    /// Seconds the build took.
    pub seconds: u64,
    /// Blocks of sealed segments that the index still lacks when the build returns.
    pub remaining_blocks: u64,
}

/// Indexes what the store in `<log>/index` lacks of the log's sealed segments. With `once` it returns when
/// that is done; otherwise it waits `idle` and looks again until `stop` is set.
pub fn build(
    log: &Path,
    once: bool,
    idle: Duration,
    stop: &AtomicBool,
) -> Result<BuildReport, IndexError> {
    let index = Index::open(&log.join(crate::INDEX_DIR))?;
    build_index(&index, log, once, idle, stop)
}

/// [`build`] on a store already open.
pub fn build_index(
    index: &Index,
    log: &Path,
    once: bool,
    idle: Duration,
    stop: &AtomicBool,
) -> Result<BuildReport, IndexError> {
    build_index_with(index, log, once, idle, stop, &mut |_| {})
}

/// [`build_index`] that calls `progress` after each batch the replay pass writes, once the event pass has
/// taken the segments sealed meanwhile and before `stop` is looked at. The replay pass of a long rebuild
/// then shows how far the index has come (`progress` may read the store's coverage), and ends within a batch
/// of a stop.
pub fn build_index_with(
    index: &Index,
    log: &Path,
    once: bool,
    idle: Duration,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(&Index),
) -> Result<BuildReport, IndexError> {
    let started = Instant::now();
    let mut report = BuildReport::default();
    if index.drop_stale()? {
        tracing::warn!(
            "dropped the tables of another builder version; they are rebuilt from the log"
        );
    }
    let mut seeded = None;
    loop {
        seed_from_anchor(index, log, &mut seeded, &mut report)?;
        let sealed = index_sealed(index, log, stop, &mut report)?;
        if stop.load(Ordering::Relaxed) {
            return Ok(finish(index, &sealed, report, started));
        }
        let mut pass = Pass {
            stop,
            seen: sealed,
            progress: &mut *progress,
        };
        // A failure here (an unreadable anchor, a reducer error on the way to a block) must not stop the other
        // tables from following the log: the pass is tried again at the next one.
        match index_inexact(index, log, &mut pass, &mut report) {
            Err(InexactError::Index(e @ IndexError::Engine(_)) | InexactError::EventPass(e)) => {
                return Err(e);
            }
            Err(e) => tracing::warn!(error = %e, "the inexact pass failed; the other tables go on"),
            Ok(()) => {}
        }
        if once || stop.load(Ordering::Relaxed) {
            return Ok(finish(index, &pass.seen, report, started));
        }
        let mut waited = Duration::ZERO;
        while waited < idle && !stop.load(Ordering::Relaxed) {
            let step = (idle - waited).min(Duration::from_millis(100));
            std::thread::sleep(step);
            waited += step;
        }
    }
}

/// What the inexact pass shares with the event pass it makes way for.
struct Pass<'a> {
    stop: &'a AtomicBool,
    /// The sealed segments the event pass last listed.
    seen: Vec<(u64, u64)>,
    progress: &'a mut dyn FnMut(&Index),
}

/// The event pass: indexes every sealed range the store lacks, oldest first, looking at `stop` between ranges.
/// Returns the sealed segments it listed.
fn index_sealed(
    index: &Index,
    log: &Path,
    stop: &AtomicBool,
    report: &mut BuildReport,
) -> Result<Vec<(u64, u64)>, IndexError> {
    let sealed = sealed_segments(log)?;
    for &(first, last) in &sealed {
        for (from, to) in uncovered((first, last), &index.coverage(Table::Acct)?) {
            if stop.load(Ordering::Relaxed) {
                return Ok(sealed);
            }
            index_range(index, log, from, to, report)?;
        }
    }
    Ok(sealed)
}

fn finish(
    index: &Index,
    sealed: &[(u64, u64)],
    mut report: BuildReport,
    started: Instant,
) -> BuildReport {
    // A flush that fails loses nothing: the write-ahead log holds it, and the next open replays it.
    if let Err(e) = index.flush() {
        tracing::warn!(error = %e, "flushing the index");
    }
    report.seconds = started.elapsed().as_secs();
    let covered = index.coverage(Table::Acct).unwrap_or_default();
    // Overlapping segments would count a block twice: merge them first.
    let merged = merge(sealed);
    report.remaining_blocks = merged
        .iter()
        .flat_map(|&r| uncovered(r, &covered))
        .map(|(a, b)| b - a + 1)
        .sum();
    report
}

/// What the inexact pass fails with: the store, or the state engine it replays from. Only this pass uses the
/// engine, so the readers of the store never see the second.
#[derive(Debug, thiserror::Error)]
enum InexactError {
    #[error(transparent)]
    Index(#[from] IndexError),
    /// The event pass a replay ran for segments sealed meanwhile failed: the build's error, as at the top of a
    /// pass, not a failure of the inexact pass alone.
    #[error(transparent)]
    EventPass(IndexError),
    #[error("history: {0}")]
    History(#[from] rise_history::HistoryError),
}

impl From<rise_log::LogError> for InexactError {
    fn from(error: rise_log::LogError) -> Self {
        Self::Index(error.into())
    }
}

/// Ranges that overlap or touch, merged, ascending.
fn merge(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for &(a, b) in ranges {
        match merged.last_mut() {
            Some((_, end)) if a <= end.saturating_add(1) => *end = (*end).max(b),
            _ => merged.push((a, b)),
        }
    }
    merged
}

fn sealed_segments(log: &Path) -> Result<Vec<(u64, u64)>, IndexError> {
    // A log whose first segment is not sealed yet has no `segments` directory.
    if !log.join(rise_log::SEGMENTS_DIR).is_dir() {
        return Ok(Vec::new());
    }
    Ok(Reader::open(log)?.sealed())
}

/// The parts of `range` that `covered` (ascending, disjoint) lacks.
fn uncovered(range: (u64, u64), covered: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let (mut next, last) = range;
    let mut out = Vec::new();
    for &(a, b) in covered {
        if b < next {
            continue;
        }
        if a > last {
            break;
        }
        if a > next {
            out.push((next, a - 1));
        }
        next = b.saturating_add(1);
        if next > last {
            return out;
        }
    }
    if next <= last {
        out.push((next, last));
    }
    out
}

/// What one transaction names, log by log, before any address is resolved.
struct TxNames {
    pos: Pos,
    hash: B256,
    logs: Vec<Vec<Named>>,
}

#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
fn index_range(
    index: &Index,
    log: &Path,
    from: u64,
    to: u64,
    report: &mut BuildReport,
) -> Result<(), IndexError> {
    let started = Instant::now();
    let (txs_before, unattributed_before) = (report.txs, report.unattributed);
    let reader = Reader::open(log)?;
    let mut txs: Vec<TxNames> = Vec::new();
    let mut registrations: Vec<(Address, u32)> = Vec::new();
    // Per block and 4-byte topic prefix (the key's width): the first topic0 seen and how many logs.
    let mut kinds: HashMap<([u8; 4], u32), (B256, u32)> = HashMap::new();
    let mut blocks = 0;
    for block in reader.blocks(from, to) {
        let block = block?;
        blocks += 1;
        let number =
            u32::try_from(block.number).map_err(|_| IndexError::Overflow("block numbers"))?;
        for tx in &block.txs {
            let pos = Pos {
                block: number,
                tx: u16::try_from(tx.tx_index)
                    .map_err(|_| IndexError::Overflow("transactions in a block"))?,
            };
            let mut logs = Vec::with_capacity(tx.logs.len());
            for l in &tx.logs {
                let mut names = Vec::new();
                match decode_raw(&l.topics, &l.data) {
                    Ok(event) => {
                        named(&event, &mut names);
                        registrations.extend(registers(&event));
                    }
                    Err(_) => report.undecodable += 1,
                }
                if let Some(topic0) = l.topics.first() {
                    let prefix = [topic0[0], topic0[1], topic0[2], topic0[3]];
                    kinds.entry((prefix, number)).or_insert((*topic0, 0)).1 += 1;
                }
                logs.push(names);
            }
            report.logs += tx.logs.len() as u64;
            txs.push(TxNames {
                pos,
                hash: tx.tx_hash,
                logs,
            });
        }
    }
    report.blocks += blocks;
    report.txs += txs.len() as u64;

    let mut batch = index.batch();
    // Addresses registered in this range, beside what the store already knows (earlier events, an anchor).
    // The registry never gives an address a second id, so a registration that disagrees with what is known
    // is an error naming both, not a choice between them.
    let mut known: HashMap<Address, Option<u32>> = HashMap::new();
    for &(address, user) in &registrations {
        match resolve(index, &mut known, address)? {
            None => {
                known.insert(address, Some(user));
                adopt(index, &mut batch, address, user, report)?;
            }
            Some(stored) if stored != user => {
                return Err(IndexError::RegistryConflict {
                    address,
                    stored,
                    found: user,
                    origin: format!("a registration event in blocks {from}..={to}"),
                });
            }
            Some(_) => {}
        }
    }
    for tx in &txs {
        batch.txh(&tx.hash, tx.pos);
        report.txh += 1;
        let mut counts: HashMap<u32, u16> = HashMap::new();
        let mut pending: HashMap<Address, Vec<u8>> = HashMap::new();
        for names in &tx.logs {
            let (mut users, mut addresses) = (Vec::new(), Vec::new());
            for name in names {
                match *name {
                    Named::User(user) => users.push(user),
                    Named::Address(a) => match resolve(index, &mut known, a)? {
                        Some(user) => users.push(user),
                        None => addresses.push(a),
                    },
                }
            }
            // A log that names one account twice, by address and inside an order id, counts once.
            users.sort_unstable();
            users.dedup();
            addresses.sort_unstable();
            addresses.dedup();
            for &user in &users {
                *counts.entry(user).or_default() += 1;
            }
            if !addresses.is_empty() {
                report.unattributed += 1;
                let n = u8::try_from(users.len())
                    .map_err(|_| IndexError::Overflow("accounts in one log"))?;
                for a in addresses {
                    let v = pending.entry(a).or_default();
                    v.push(n);
                    v.extend(users.iter().flat_map(|u| u.to_be_bytes()));
                }
            }
        }
        for (user, count) in counts {
            batch.acct(user, tx.pos, u8::try_from(count).unwrap_or(u8::MAX));
            report.acct += 1;
        }
        for (address, value) in pending {
            batch.pend(address, tx.pos, &value);
        }
    }
    for (&(_, block), &(topic0, count)) in &kinds {
        batch.kind(
            &topic0,
            block,
            u16::try_from(count)
                .map_err(|_| IndexError::Overflow("logs of one kind in a block"))?,
        );
        report.kind += 1;
    }
    index.write(
        batch,
        &[
            (Table::Acct, from, to),
            (Table::Txh, from, to),
            (Table::Kind, from, to),
        ],
    )?;
    tracing::info!(
        from,
        to,
        txs = report.txs - txs_before,
        unattributed = report.unattributed - unattributed_before,
        millis = started.elapsed().as_millis() as u64,
        "indexed"
    );
    Ok(())
}

/// Registers `address` as `user` in `batch`, and moves what was pending under it to the user's timeline:
/// everything indexed earlier that named this address now belongs to the user.
fn adopt(
    index: &Index,
    batch: &mut Batch<'_>,
    address: Address,
    user: u32,
    report: &mut BuildReport,
) -> Result<(), IndexError> {
    batch.addr(address, user);
    for (pos, value) in index.pending(address)? {
        let extra = records(&value)?
            .iter()
            .filter(|users| !users.contains(&user))
            .count();
        if extra > 0 {
            let now = usize::from(index.acct_count(user, pos)?) + extra;
            batch.acct(user, pos, u8::try_from(now).unwrap_or(u8::MAX));
            report.acct += 1;
        }
        batch.delete_pend(address, pos);
    }
    Ok(())
}

/// The block of the log's newest anchor, if it has one. The registry only grows, so the newest anchor's holds
/// every address an older one does.
///
/// # Errors
/// The anchors directory or `coverage.json` cannot be read.
pub fn newest_anchor(log: &Path) -> Result<Option<u64>, IndexError> {
    let coverage =
        rise_history::Coverage::load(log).map_err(|e| IndexError::Anchor(e.to_string()))?;
    Ok(coverage.anchors().last().copied())
}

/// Every `(address, user id)` of the registry inside the anchor at `block`. A user id is given once and
/// never reused (`AccountRegistry.getOrRegister`, contracts v0.1.30), so these hold for every later block.
///
/// # Errors
/// The anchor cannot be read or does not match this build's state encoding.
pub fn anchor_registry(log: &Path, block: u64) -> Result<Vec<(Address, u32)>, IndexError> {
    let path = rise_history::anchors_dir(log).join(format!("{block}.snap"));
    let (_, state) = rise_store::read_compatible::<risex_state::state::State>(
        &path,
        &risex_state::reducer_version(),
    )
    .map_err(|e| IndexError::Anchor(format!("{}: {e}", path.display())))?;
    Ok(state.accounts().map(|(user, a)| (a, user)).collect())
}

/// Learns the addresses of the newest anchor's registry, once per anchor: the log may begin after the
/// registrations, which events alone then never show. One batch writes the addresses and moves the entries
/// that were pending under them. An anchor that cannot be read costs the timelines those addresses and
/// nothing else: it is said, and not tried again until another anchor appears.
fn seed_from_anchor(
    index: &Index,
    log: &Path,
    seeded: &mut Option<u64>,
    report: &mut BuildReport,
) -> Result<(), IndexError> {
    let newest = match newest_anchor(log) {
        Ok(Some(block)) => block,
        Ok(None) => return Ok(()),
        Err(e) => {
            tracing::warn!(error = %e, "the anchors cannot be listed; addresses come from events only");
            return Ok(());
        }
    };
    if *seeded == Some(newest) {
        return Ok(());
    }
    *seeded = Some(newest);
    let registry = match anchor_registry(log, newest) {
        Ok(registry) => registry,
        Err(e) => {
            tracing::warn!(error = %e, "the newest anchor cannot be read; addresses come from events only");
            return Ok(());
        }
    };
    let mut batch = index.batch();
    let mut known: HashMap<Address, Option<u32>> = HashMap::new();
    let mut learned = 0u64;
    for &(address, user) in &registry {
        match resolve(index, &mut known, address)? {
            None => {
                known.insert(address, Some(user));
                adopt(index, &mut batch, address, user, report)?;
                learned += 1;
            }
            Some(stored) if stored != user => {
                return Err(IndexError::RegistryConflict {
                    address,
                    stored,
                    found: user,
                    origin: format!("the anchor at block {newest}"),
                });
            }
            Some(_) => {}
        }
    }
    index.write(batch, &[])?;
    report.seeded += learned;
    tracing::info!(
        anchor = newest,
        addresses = learned,
        "learned addresses from the anchor"
    );
    Ok(())
}

/// The user of an address: registered in this range, or earlier.
fn resolve(
    index: &Index,
    known: &mut HashMap<Address, Option<u32>>,
    address: Address,
) -> Result<Option<u32>, IndexError> {
    if let Some(user) = known.get(&address) {
        return Ok(*user);
    }
    let user = index.user_of(address)?;
    known.insert(address, user);
    Ok(user)
}

/// Parses the value of a pending entry: per log, the users it named otherwise.
fn records(mut value: &[u8]) -> Result<Vec<Vec<u32>>, IndexError> {
    let mut out = Vec::new();
    while let Some((&n, rest)) = value.split_first() {
        let end = usize::from(n) * 4;
        let users = rest.get(..end).ok_or(IndexError::Corrupt("pend"))?;
        out.push(
            users
                .chunks_exact(4)
                .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        );
        value = &rest[end..];
    }
    Ok(out)
}

/// The reducer's reason as the code `inex` stores: 1 `TakerFlip`, 2 `IsolatedMakerCredit`, 3 `RestingGap`.
const fn reason_code(why: Inexact) -> u8 {
    match why {
        Inexact::TakerFlip => 1,
        Inexact::IsolatedMakerCredit => 2,
        Inexact::RestingGap => 3,
    }
}

/// Replays the log inside its state ranges, the sealed part of them, and indexes what the reducer could not
/// make exact. It starts from the state at the block before what `inex` lacks (a history snapshot or the
/// anchor, then a replay: the state engine's own), makes no chain call, and covers only blocks a checked
/// run already made state for.
fn index_inexact(
    index: &Index,
    log: &Path,
    pass: &mut Pass<'_>,
    report: &mut BuildReport,
) -> Result<(), InexactError> {
    if pass.seen.is_empty() || !rise_history::anchors_dir(log).is_dir() {
        return Ok(());
    }
    let history = risex_dapp::history::open(log)?;
    // The replays' ranges are what was sealed now; what is sealed later waits for the next pass.
    let sealed = merge(&pass.seen);
    let stop = pass.stop;
    // What `inex` covers was replayed from the anchors of its time. A new anchor inside it (the live indexer
    // registers its own snapshot as one at every start) means the state engine now answers from an imported
    // state there, so the marks are replayed from the anchors that stand now.
    let allowed: Vec<(u64, u64)> = history
        .state_ranges()
        .iter()
        .map(|r| (r.anchor + 1, r.last))
        .collect();
    let inside = |&(a, b): &(u64, u64)| allowed.iter().any(|&(lo, hi)| lo <= a && b <= hi);
    if !index.coverage(Table::Inex)?.iter().all(inside) {
        tracing::warn!("the anchors changed under the inexact index; it is built again");
        index.drop_inex()?;
    }
    for range in history.state_ranges() {
        // The anchor's block holds the imported state: its marks, if any, are not in the log.
        let lo = range.anchor + 1;
        for &(a, b) in &sealed {
            let piece = (a.max(lo), b.min(range.last));
            if piece.0 > piece.1 {
                continue;
            }
            for (from, to) in uncovered(piece, &index.coverage(Table::Inex)?) {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                replay_inexact(index, log, &history, (from, to), pass, report)?;
            }
        }
    }
    Ok(())
}

/// Blocks of `inex` coverage written at once.
const INEX_BATCH: u64 = 1_000;

fn replay_inexact(
    index: &Index,
    log: &Path,
    history: &History,
    (from, to): (u64, u64),
    pass: &mut Pass<'_>,
    report: &mut BuildReport,
) -> Result<(), InexactError> {
    let started = Instant::now();
    let mut risex = Risex::new(history.state_at(from - 1, None)?.state);
    let reader = Reader::open(log)?;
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
        let block = logged.to_block();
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
            // replay disagree on: cover nothing past the last good block and say so. What the recorder kept
            // of this block is dropped with it.
            tracing::warn!(
                block = block.number,
                tx_index,
                error,
                "a reducer error ends the inexact index here"
            );
            recorder.discard();
            if block.number > chunk_from {
                index.write(batch, &[(Table::Inex, chunk_from, block.number - 1)])?;
            }
            return Ok(());
        }
        recorder.commit(&mut batch)?;
        batch.header(number, &block.hash, block.timestamp);
        for at in &reported.inexact {
            let tx = u16::try_from(at.tx_index)
                .map_err(|_| IndexError::Overflow("transactions in a block"))?;
            batch.inex(InexactMark {
                user: at.user,
                pos: Pos { block: number, tx },
                market: at.market,
                reason: reason_code(at.why),
            });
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
            let names =
                rise_log::sealed_names(log).map_err(|e| InexactError::EventPass(e.into()))?;
            if names != pass.seen {
                let before = report.blocks;
                pass.seen =
                    index_sealed(index, log, pass.stop, report).map_err(InexactError::EventPass)?;
                tracing::info!(
                    from,
                    through = block.number,
                    indexed = report.blocks - before,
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
