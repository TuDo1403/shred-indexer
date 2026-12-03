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
use rise_history::HistoryError;
use rise_log::Reader;
use serde::Serialize;

use crate::{
    Batch, Index, IndexError, Named, Pos, Table, decode_log,
    ranges::{merge, subtract},
    tx_accounts,
};

mod inexact;
use inexact::index_inexact;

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
    /// Why the last pass's inexact pass failed, if it did: the event index is built all the same, and `inex` and the
    /// history tables are not, where the failure was. A range set aside (its anchor is another reducer's) is not one.
    /// Left out of the JSON of a pass that did not fail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inexact_failed: Option<String>,
    /// Why the last pass could not read the newest anchor's registry, if it could not: the anchor is damaged (or its
    /// directory cannot be listed), and addresses come from events alone. An anchor another reducer wrote is a range
    /// set aside, not a failure. Left out of the JSON of a pass that did not fail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor_failed: Option<String>,
}

impl BuildReport {
    /// Whether a part of the last pass failed that the others went on without: what a service counts and `index --once`
    /// exits with.
    #[must_use]
    pub const fn failed(&self) -> bool {
        self.inexact_failed.is_some() || self.anchor_failed.is_some()
    }

    /// Adds `pass`, a later pass's report, to this one: what a builder that runs one pass at a time reports for all of
    /// them. What describes the end of the last pass (the blocks still lacking and why a part failed, if it did) is the
    /// later pass's. `seconds` is not added: a pass's whole seconds leave out its idle wait and a short pass reads 0,
    /// so the builder that adds the reports up sets the wall time of them all. Every field is named below, so a new
    /// one does not compile until it is added up or left out here.
    pub fn absorb(&mut self, pass: Self) {
        let Self {
            blocks,
            txs,
            logs,
            undecodable,
            unattributed,
            seeded,
            acct,
            txh,
            inexact_blocks,
            inexact,
            changes,
            change_bytes,
            seconds: _,
            remaining_blocks,
            inexact_failed,
            anchor_failed,
        } = pass;
        self.blocks += blocks;
        self.txs += txs;
        self.logs += logs;
        self.undecodable += undecodable;
        self.unattributed += unattributed;
        self.seeded += seeded;
        self.acct += acct;
        self.txh += txh;
        self.inexact_blocks += inexact_blocks;
        self.inexact += inexact;
        self.changes += changes;
        self.change_bytes += change_bytes;
        self.remaining_blocks = remaining_blocks;
        self.inexact_failed = inexact_failed;
        self.anchor_failed = anchor_failed;
    }
}

/// How long a standing builder waits between passes unless told otherwise: what `index --idle` and `serve`'s builder
/// both wait.
pub const IDLE: Duration = Duration::from_secs(60);

/// Indexes what the store in `<log>/index` lacks of the log's sealed segments, in one pass: a builder that stands
/// makes one pass at a time, as `serve`'s and `index` do.
pub fn build(log: &Path, stop: &AtomicBool) -> Result<BuildReport, IndexError> {
    let index = Index::open(&log.join(crate::INDEX_DIR))?;
    build_index(&index, log, stop)
}

/// [`build`] on a store already open.
pub fn build_index(
    index: &Index,
    log: &Path,
    stop: &AtomicBool,
) -> Result<BuildReport, IndexError> {
    build_index_with(index, log, stop, &mut None, &mut |_| {})
}

/// [`build_index`] that calls `progress` after each range the event pass indexes and after each batch the inexact pass
/// writes, once that pass has taken the segments sealed meanwhile and before `stop` is looked at. A long rebuild, in
/// either pass, then shows how far the index has come (`progress` may read the store's coverage), and ends within a
/// range or a batch of a stop.
///
/// `kept` is the listing of `log` that a service keeps between its calls (`serve` makes one at each of its passes):
/// a pass refreshes it, which reads the head of a segment only when it is new or replaced, and a pass that finds
/// none opens the log whole, which reads every segment's head. It is left holding the listing of the last pass,
/// and must be of `log`.
pub fn build_index_with(
    index: &Index,
    log: &Path,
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
    seed_from_anchor(index, log, &mut report)?;
    let reader = listed(log, kept)?;
    let sealed = index_sealed(index, reader, stop, &mut report, &mut *progress)?;
    if stop.load(Ordering::Relaxed) {
        return Ok(finish(index, &sealed, report, started));
    }
    let mut pass = Pass {
        stop,
        seen: sealed,
        reader,
        latest: None,
        progress,
    };
    // A failure here (a damaged anchor, a reducer error on the way to a block) must not stop the other
    // tables from following the log: the pass is tried again at the next one. It is in the report, which is
    // what a caller counts, or exits with.
    match index_inexact(index, log, &mut pass, &mut report) {
        Err(InexactError::Index(e @ IndexError::Engine(_)) | InexactError::EventPass(e)) => {
            return Err(e);
        }
        Err(e) => {
            tracing::warn!(error = %e, "the inexact pass failed; the other tables go on");
            report.inexact_failed = Some(e.to_string());
        }
        Ok(()) => report.inexact_failed = None,
    }
    Ok(finish(index, &pass.seen, report, started))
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
                // The batch this catch-up serves reports after it, so the catch-up's own ranges do not.
                index_sealed(index, &now, self.stop, report, &mut |_| {})
                    .map_err(InexactError::EventPass)?;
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

/// The event pass: indexes every sealed range of the listing `reader` that the store lacks, oldest first, calling
/// `progress` after each and looking at `stop` before the next. Returns the sealed segments the listing holds. An idle
/// pass reads nothing.
fn index_sealed(
    index: &Index,
    reader: &Reader,
    stop: &AtomicBool,
    report: &mut BuildReport,
    progress: &mut dyn FnMut(&Index),
) -> Result<Vec<(u64, u64)>, IndexError> {
    let sealed = reader.sealed();
    for &(first, last) in &sealed {
        for (from, to) in subtract(&[(first, last)], &index.coverage(Table::Acct)?) {
            if stop.load(Ordering::Relaxed) {
                return Ok(sealed);
            }
            index_range(index, reader, from, to, report)?;
            progress(index);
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
/// every address an older one does. The anchors are listed alone: the stops of `coverage.json` are no concern of the
/// addresses.
///
/// # Errors
/// The anchors directory cannot be read.
pub fn newest_anchor(log: &Path) -> Result<Option<u64>, IndexError> {
    let anchors =
        rise_history::anchor_blocks(log).map_err(|e| IndexError::Anchor(e.to_string()))?;
    Ok(anchors.last().copied())
}

/// What the anchor at `block` gives of its registry.
#[derive(Debug)]
pub enum AnchorRegistry {
    /// Every `(address, user id)` of the registry inside it. A user id is given once and never reused
    /// (`AccountRegistry.getOrRegister`, contracts v0.1.30), so these hold for every later block.
    Read(Vec<(Address, u32)>),
    /// Nothing: its header says another reducer wrote it, which no read changes. It is set aside, as the walkers of the
    /// state ranges set its range aside, and is no failure. The refusal is the engine's, with the other reducer's name.
    SetAside(HistoryError),
}

/// The registry of the anchor at `block`, or its set-aside refusal. The one decision of the seed and of the audit of
/// the address table, which must agree: the header says whether another reducer wrote the anchor before anything of it
/// is read.
///
/// # Errors
/// The anchor cannot be read: it is damaged, or missing.
pub fn anchor_registry(log: &Path, block: u64) -> Result<AnchorRegistry, IndexError> {
    if let Some(refusal) = rise_history::other_reducers_refusal::<risex_dapp::Risex>(log, block) {
        return Ok(AnchorRegistry::SetAside(refusal));
    }
    let path = rise_history::anchor_path(log, block);
    let (_, state) = rise_store::read_compatible::<risex_state::state::State>(
        &path,
        &risex_state::reducer_version(),
    )
    .map_err(|e| IndexError::Anchor(format!("{}: {e}", path.display())))?;
    Ok(AnchorRegistry::Read(
        state.accounts().map(|(user, a)| (a, user)).collect(),
    ))
}

/// Learns the addresses of the newest anchor's registry, once per anchor and handle: the log may begin after the
/// registrations, which events alone then never show. One batch writes the addresses and moves the entries that were
/// pending under them. An anchor that cannot be read costs the timelines those addresses and nothing else: every pass
/// tries it again, and says so each time, at every pass of a builder (`serve`'s and `index`'s alike). The handle
/// remembers the anchor it has read, so the passes of a service that keeps it do not read the snapshot again.
/// An anchor another reducer wrote is set aside by its header, said once per handle, and no failure.
pub(in crate::build) fn seed_from_anchor(
    index: &Index,
    log: &Path,
    report: &mut BuildReport,
) -> Result<(), IndexError> {
    report.anchor_failed = None;
    let newest = match newest_anchor(log) {
        Ok(Some(block)) => block,
        Ok(None) => return Ok(()),
        Err(e) => {
            tracing::warn!(error = %e, "the anchors cannot be listed; addresses come from events only");
            report.anchor_failed = Some(e.to_string());
            return Ok(());
        }
    };
    if index.seeded() == Some(newest) {
        return Ok(());
    }
    // A pass seeds before its inexact pass looks at the ranges, so this is the one that says an anchor another
    // reducer wrote is set aside, with what it costs here: said once through this handle, whichever of the passes
    // meets it first. For an anchor written between the two it is the inexact pass, without the clause.
    let registry = match anchor_registry(log, newest) {
        Ok(AnchorRegistry::Read(registry)) => registry,
        Ok(AnchorRegistry::SetAside(error)) => {
            if index.first_aside(newest) {
                tracing::warn!(
                    anchor = newest,
                    %error,
                    "{}; the addresses of its registry come from events only",
                    rise_history::SET_ASIDE
                );
            }
            return Ok(());
        }
        Err(e) => {
            // Tried again at every pass, because the failure may be a moment's; the cost is one snapshot read per
            // pass while the anchor stays unreadable, and one line. A conflict or a failed write below is not
            // remembered either. A damaged anchor is counted, as the inexact pass's failure is.
            report.anchor_failed = Some(e.to_string());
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
