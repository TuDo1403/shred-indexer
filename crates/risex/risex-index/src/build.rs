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
use risex_dapp::{
    Risex,
    history::{History, InexactAt, apply_block_observed},
};
use serde::Serialize;

use crate::{
    Batch, Index, IndexError, InexactMark, Named, Pos, Table, decode_log,
    history::Recorder,
    ranges::{merge, subtract},
    tx_accounts,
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
    /// Logs that do not decode (an event of a version no longer deployed, or a malformed one): they name no
    /// account.
    pub undecodable: u64,
    /// Logs that name an address with no user id known yet. Their entries wait under the address.
    pub unattributed: u64,
    /// Addresses learned from an anchor's registry (not counting ones events had already registered).
    pub seeded: u64,
    /// Entries written to `acct`, pending ones that moved included.
    pub acct: u64,
    /// Entries written to `txh`.
    pub txh: u64,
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

/// How long a standing builder waits between passes unless told otherwise: what `index --idle` and `serve`'s builder
/// both wait.
pub const IDLE: Duration = Duration::from_secs(60);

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
    build_index_with(index, log, once, idle, stop, &mut None, &mut |_| {})
}

/// [`build_index`] that calls `progress` after each batch the replay pass writes, once the event pass has
/// taken the segments sealed meanwhile and before `stop` is looked at. The replay pass of a long rebuild
/// then shows how far the index has come (`progress` may read the store's coverage), and ends within a batch
/// of a stop.
///
/// `kept` is the listing of `log` that a service keeps between its calls (`serve` makes one at each of its passes):
/// a pass refreshes it, which reads the head of a segment only when it is new or replaced, and a pass that finds
/// none opens the log whole, which reads every segment's head. It is left holding the listing of the last pass,
/// and must be of `log`.
pub fn build_index_with(
    index: &Index,
    log: &Path,
    once: bool,
    idle: Duration,
    stop: &AtomicBool,
    kept: &mut Option<Reader>,
    progress: &mut dyn FnMut(&Index),
) -> Result<BuildReport, IndexError> {
    let started = Instant::now();
    let mut report = BuildReport::default();
    if index.drop_stale()? {
        tracing::warn!(
            "dropped the tables of another builder version; they are rebuilt from the log"
        );
    }
    // The newest anchor that could not be read, so that its failure is said once however many passes try it.
    let mut unreadable = None;
    loop {
        seed_from_anchor(index, log, &mut report, &mut unreadable)?;
        let reader = listed(log, kept)?;
        let sealed = index_sealed(index, reader, stop, &mut report)?;
        if stop.load(Ordering::Relaxed) {
            return Ok(finish(index, &sealed, report, started));
        }
        let mut pass = Pass {
            stop,
            seen: sealed,
            reader,
            latest: None,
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
    /// The listing the pass began with: the replays read the sealed segments it holds, and the history is
    /// made from a copy of it.
    reader: &'a Reader,
    /// The listing the replay's last catch-up made, which the next one refreshes in the place of `reader`.
    latest: Option<Reader>,
    progress: &'a mut dyn FnMut(&Index),
}

impl Pass<'_> {
    /// The event index of the segments sealed since the pass began, between two batches of a replay: refreshes the
    /// latest listing, and when its sealed segments are not the ones last indexed, indexes them. Returns the blocks
    /// it indexed then. `seen` is the list it read itself.
    fn catch_up(
        &mut self,
        index: &Index,
        report: &mut BuildReport,
    ) -> Result<Option<u64>, InexactError> {
        let last = self.latest.as_ref().unwrap_or(self.reader);
        let now = last
            .refresh()
            .map_err(|e| InexactError::EventPass(e.into()))?;
        let new = now.sealed() != self.seen;
        let before = report.blocks;
        if new {
            self.seen =
                index_sealed(index, &now, self.stop, report).map_err(InexactError::EventPass)?;
        }
        self.latest = Some(now);
        Ok(new.then(|| report.blocks - before))
    }
}

/// The log as it is now, for one pass. The first pass opens it whole, which reads the head of every sealed
/// segment: 280 to 390 ms for 19,000 of them, warm. A later pass refreshes the listing `kept` holds, which reads
/// the head of a segment only when it is new or replaced (9 ms for the same 19,000). Both list the directory
/// again, so a segment sealed since (a new name), one renamed into place and one removed by hand are seen as a fresh
/// open sees them, and the open file is read again. A file overwritten in place under its own name keeps its inode,
/// and so its old head, for as long as the listing is kept: sealed files are never modified, only replaced.
fn listed<'a>(log: &Path, kept: &'a mut Option<Reader>) -> Result<&'a Reader, IndexError> {
    let reader = match kept.as_ref() {
        Some(last) => last.refresh()?,
        None => Reader::open(log)?,
    };
    Ok(kept.insert(reader))
}

/// The event pass: indexes every sealed range of the listing `reader` that the store lacks, oldest first, looking
/// at `stop` between ranges. Returns the sealed segments the listing holds. An idle pass reads nothing.
fn index_sealed(
    index: &Index,
    reader: &Reader,
    stop: &AtomicBool,
    report: &mut BuildReport,
) -> Result<Vec<(u64, u64)>, IndexError> {
    let sealed = reader.sealed();
    for &(first, last) in &sealed {
        for (from, to) in subtract(&[(first, last)], &index.coverage(Table::Acct)?) {
            if stop.load(Ordering::Relaxed) {
                return Ok(sealed);
            }
            index_range(index, reader, from, to, report)?;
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
    let merged = merge(sealed.to_vec());
    report.remaining_blocks = merged
        .iter()
        .flat_map(|r| subtract(&[*r], &covered))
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

/// What one transaction names, log by log, before any address is resolved.
struct TxNames {
    pos: Pos,
    hash: B256,
    logs: Vec<Vec<Named>>,
}

fn index_range(
    index: &Index,
    reader: &Reader,
    from: u64,
    to: u64,
    report: &mut BuildReport,
) -> Result<(), IndexError> {
    let started = Instant::now();
    let (txs_before, unattributed_before) = (report.txs, report.unattributed);
    let mut txs: Vec<TxNames> = Vec::new();
    let mut registrations: Vec<(Address, u32)> = Vec::new();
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
                let Some((names, registration)) = decode_log(l) else {
                    report.undecodable += 1;
                    logs.push(Vec::new());
                    continue;
                };
                registrations.extend(registration);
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
        let accounts = tx_accounts(&tx.logs, |a| resolve(index, &mut known, a))?;
        let mut pending: HashMap<Address, Vec<u8>> = HashMap::new();
        for (users, addresses) in accounts.unresolved {
            report.unattributed += 1;
            let n = u32::try_from(users.len())
                .map_err(|_| IndexError::Overflow("accounts in one log"))?;
            for a in addresses {
                let v = pending.entry(a).or_default();
                v.extend(n.to_be_bytes());
                v.extend(users.iter().flat_map(|u| u.to_be_bytes()));
            }
        }
        for (user, count) in accounts.counts {
            batch.acct(user, tx.pos, count);
            report.acct += 1;
        }
        for (address, value) in pending {
            batch.pend(address, tx.pos, &value);
        }
    }
    index.write(batch, &[(Table::Acct, from, to), (Table::Txh, from, to)])?;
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
    let path = rise_history::anchor_path(log, block);
    let (_, state) = rise_store::read_compatible::<risex_state::state::State>(
        &path,
        &risex_state::reducer_version(),
    )
    .map_err(|e| IndexError::Anchor(format!("{}: {e}", path.display())))?;
    Ok(state.accounts().map(|(user, a)| (a, user)).collect())
}

/// Learns the addresses of the newest anchor's registry, once per anchor and handle: the log may begin after the
/// registrations, which events alone then never show. One batch writes the addresses and moves the entries that were
/// pending under them. An anchor that cannot be read costs the timelines those addresses and nothing else: every pass
/// tries it again, and says so once per call (`unreadable`): once in `index`, at every pass of `serve`'s builder. The
/// handle remembers the anchor it has read, so the passes of a service that keeps it do not read the snapshot again.
fn seed_from_anchor(
    index: &Index,
    log: &Path,
    report: &mut BuildReport,
    unreadable: &mut Option<u64>,
) -> Result<(), IndexError> {
    let newest = match newest_anchor(log) {
        Ok(Some(block)) => block,
        Ok(None) => return Ok(()),
        Err(e) => {
            tracing::warn!(error = %e, "the anchors cannot be listed; addresses come from events only");
            return Ok(());
        }
    };
    if index.seeded() == Some(newest) {
        return Ok(());
    }
    let registry = match anchor_registry(log, newest) {
        Ok(registry) => registry,
        Err(e) => {
            // Tried again at every pass, of this call and of the next, because the failure may be a moment's;
            // the cost is one snapshot read per pass while the anchor stays unreadable. Said once by this
            // call. A conflict or a failed write below is not remembered either.
            if *unreadable != Some(newest) {
                tracing::warn!(error = %e, "the newest anchor cannot be read; addresses come from events only");
                *unreadable = Some(newest);
            }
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
    if learned > 0 {
        index.write(batch, &[])?;
    }
    index.set_seeded(newest);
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
    while !value.is_empty() {
        let (n, rest) = value
            .split_first_chunk::<4>()
            .ok_or(IndexError::Corrupt("pend"))?;
        let end =
            usize::try_from(u32::from_be_bytes(*n)).map_or(usize::MAX, |n| n.saturating_mul(4));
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
    if pass.seen.is_empty() {
        return Ok(());
    }
    // A log with no anchors directory has no state to replay from. Any other error of looking at it is the disk's, and
    // fails the pass (the build says so and goes on with the other tables) instead of skipping it, silently, at every
    // pass.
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
            for (from, to) in subtract(&[piece], &index.coverage(Table::Inex)?) {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                replay_inexact(index, &history, (from, to), pass, report)?;
            }
        }
    }
    Ok(())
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

fn replay_inexact(
    index: &Index,
    history: &History,
    (from, to): (u64, u64),
    pass: &mut Pass<'_>,
    report: &mut BuildReport,
) -> Result<(), InexactError> {
    let started = Instant::now();
    let mut risex = Risex::new(history.state_at(from - 1, None)?.state);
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
    use risex_state::reduce::Inexact;

    use super::*;

    /// An anchors directory that cannot be looked at (a link to itself) is the disk's error, which the build says and
    /// goes on from; it is not a log with no anchors, which skips the pass without a word.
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
        let run =
            |pass: &mut Pass<'_>| index_inexact(&index, log, pass, &mut BuildReport::default());
        run(&mut pass).expect("no anchors directory: nothing to replay");
        let anchors = rise_history::anchors_dir(log);
        std::os::unix::fs::symlink(&anchors, &anchors).unwrap();
        let error = run(&mut pass).unwrap_err();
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
