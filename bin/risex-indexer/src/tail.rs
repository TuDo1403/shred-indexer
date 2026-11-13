//! Follows the live shred stream and records, per shred, which tracked contracts emitted events and which
//! had storage written.
//!
//! The audit rows are raw material for the event-completeness audit: a contract whose storage changed in a
//! shred where it emitted nothing is the first place to look for state that no event announces.

use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use eyre::WrapErr;
use risex_abi::{decode_raw, event_name};
use risex_source::shred::{
    GapReason, Shred, StreamConfig, StreamItem, StreamStats, run_stream_with_stats,
};
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use url::Url;

use crate::config::Emitters;

/// Assigns each transaction its index within the block.
///
/// A shred carries its own index but not the index of its transactions, so the position of a transaction is
/// the count of transactions in the block's earlier shreds. That count is only right when every shred of the
/// block was seen, starting from shred 0.
#[derive(Debug, Default)]
pub struct TxCounter {
    block: Option<u64>,
    next: u32,
    exact: bool,
}

impl TxCounter {
    /// Index of the first transaction of `shred`. Starts over when the block number changes.
    pub fn first_index(&mut self, shred: &Shred) -> u32 {
        if self.block != Some(shred.block_number) {
            self.block = Some(shred.block_number);
            self.next = 0;
            // A block joined part-way has an unknown number of earlier transactions.
            self.exact = shred.shred_idx == 0;
        }
        let first = self.next;
        self.next += shred.transactions.len() as u32;
        first
    }

    /// Call when the stream reports a gap: shreds were missed, so indexes in the current block are unknown
    /// until the next block starts at shred 0.
    pub const fn poison(&mut self) {
        self.exact = false;
    }

    /// Whether the indexes handed out for the current block are the true transaction indexes.
    pub const fn is_exact(&self) -> bool {
        self.exact
    }
}

/// What one shred did to the tracked contracts.
#[derive(Debug, Serialize)]
pub struct AuditRow {
    /// Block number.
    pub block: u64,
    /// Index of the shred within the block.
    pub shred_idx: u32,
    /// Index of the shred's first transaction, when it is known exactly.
    pub first_tx_index: Option<u32>,
    /// Decoded events from tracked contracts as (emitter name, event name), in log order.
    pub events: Vec<(String, &'static str)>,
    /// Logs from tracked contracts that did not decode.
    pub undecodable: u32,
    /// Storage slots written per tracked contract.
    pub writes: BTreeMap<String, usize>,
    /// Tracked contracts with storage written and no log of their own in this shred.
    pub silent: Vec<String>,
}

impl AuditRow {
    /// True when the shred neither wrote to nor drew a log from any tracked contract.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.undecodable == 0 && self.writes.is_empty()
    }
}

/// Summarises `shred` against the tracked contracts. `first_tx_index` is recorded as given.
pub fn audit_row(shred: &Shred, emitters: &Emitters, first_tx_index: Option<u32>) -> AuditRow {
    let mut events = Vec::new();
    let mut undecodable = 0;
    // Names of tracked contracts that logged anything, decodable or not. A contract that logged is not
    // "silent" even if we could not read the log; that failure is counted separately.
    let mut logged: Vec<&str> = Vec::new();
    for log in shred.transactions.iter().flat_map(|tx| &tx.receipt.logs) {
        let Some(name) = emitters.name(&log.address) else {
            continue;
        };
        if !logged.contains(&name) {
            logged.push(name);
        }
        match decode_raw(&log.topics, &log.data) {
            // `decode_raw` succeeded, so there is a topic0 and it has a name.
            Ok(_) => events.push((
                name.to_owned(),
                log.topics.first().and_then(event_name).unwrap_or("?"),
            )),
            Err(_) => undecodable += 1,
        }
    }

    let writes: BTreeMap<String, usize> = shred
        .state_changes
        .iter()
        // An account can appear with no storage words (a balance or nonce change only).
        .filter(|(_, change)| !change.storage.is_empty())
        .filter_map(|(address, change)| {
            Some((emitters.name(address)?.to_owned(), change.storage.len()))
        })
        .collect();
    let silent = writes
        .keys()
        .filter(|name| !logged.contains(&name.as_str()))
        .cloned()
        .collect();

    AuditRow {
        block: shred.block_number,
        shred_idx: shred.shred_idx,
        first_tx_index,
        events,
        undecodable,
        writes,
        silent,
    }
}

/// Running totals of a tail.
#[derive(Debug, Default)]
pub struct Totals {
    /// Shreds received.
    pub shreds: u64,
    /// Transactions in those shreds.
    pub txs: u64,
    /// Decoded events from tracked contracts.
    pub events: u64,
    /// Logs from tracked contracts that did not decode.
    pub undecodable: u64,
    /// Shreds that carried at least one storage change for any account.
    pub shreds_with_state: u64,
    /// Shreds in which a tracked contract was written silently.
    pub shreds_with_silent: u64,
    /// Stream discontinuities by reason: shred index, skipped block, reconnect.
    pub gaps: [u64; 3],
    /// Frames the stream could not parse as a shred.
    pub malformed: u64,
    /// JSON-RPC errors the node sent, a rejected subscription for example.
    pub rpc_errors: u64,
}

impl Totals {
    /// Whether the run can be trusted as evidence: shreds arrived, every frame parsed, the node reported no
    /// error, and every log from a tracked contract decoded.
    ///
    /// The stream client reconnects forever and never fails by itself, so a wrong endpoint or a rejected
    /// subscription would otherwise end as a quiet run of zeros.
    pub const fn healthy(&self) -> bool {
        self.shreds > 0 && self.malformed == 0 && self.rpc_errors == 0 && self.undecodable == 0
    }

    /// Copies the stream client's own counters in.
    fn absorb(&mut self, stats: &StreamStats) {
        self.malformed = stats.malformed.load(Ordering::Relaxed);
        self.rpc_errors = stats.rpc_errors.load(Ordering::Relaxed);
    }

    fn status(&self) -> String {
        format!(
            "shreds {} txs {} events {} undecodable {} malformed {} rpc_errors {} with_state {} with_silent {} gaps[idx {} block {} reconnect {}]",
            self.shreds,
            self.txs,
            self.events,
            self.undecodable,
            self.malformed,
            self.rpc_errors,
            self.shreds_with_state,
            self.shreds_with_silent,
            self.gaps[0],
            self.gaps[1],
            self.gaps[2]
        )
    }
}

/// The stream as `tail` reads it. Nothing corrects `tail` at the seal, so it keeps the hold that lets a
/// later copy of a block's first shred replace the first; `run` and `follow` take the first at once.
pub fn stream_config(ws: Url) -> StreamConfig {
    StreamConfig {
        dup_hold: Duration::from_millis(100),
        ..StreamConfig::new(ws)
    }
}

/// Follows the shred stream at `ws` until Ctrl-C or `seconds` elapse, printing a status line every five
/// seconds and appending one JSON line per relevant shred to `audit`.
pub async fn run(
    emitters: &Emitters,
    ws: Url,
    audit: Option<PathBuf>,
    seconds: Option<u64>,
) -> eyre::Result<Totals> {
    let mut audit = match audit {
        Some(path) => Some(BufWriter::new(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .wrap_err_with(|| format!("opening {}", path.display()))?,
        )),
        None => None,
    };

    let (items_tx, mut items) = mpsc::channel(1024);
    let (stop_tx, stop_rx) = watch::channel(false);
    let stats = Arc::new(StreamStats::default());
    let stream = tokio::spawn(run_stream_with_stats(
        stream_config(ws),
        items_tx,
        stop_rx,
        Arc::clone(&stats),
    ));

    let mut totals = Totals::default();
    let mut counter = TxCounter::default();
    let mut status = tokio::time::interval(Duration::from_secs(5));
    // With no limit the deadline is far enough away to never fire; one code path either way.
    let deadline = tokio::time::sleep(Duration::from_secs(seconds.unwrap_or(u64::MAX / 4)));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            item = items.recv() => match item {
                Some(StreamItem::Connected) => eprintln!("connected"),
                // The stream reconnects by itself and reports what was missed as a `Gap` afterwards.
                Some(StreamItem::Disconnected { bytes, seconds }) => eprintln!("disconnected after {bytes} bytes in {seconds} s"),
                Some(StreamItem::Gap { after, next, reason }) => {
                    counter.poison();
                    totals.gaps[match reason {
                        GapReason::ShredIdx => 0,
                        GapReason::SkippedBlock => 1,
                        GapReason::Reconnect => 2,
                    }] += 1;
                    eprintln!("gap {reason:?}: after {after:?}, next {next:?}");
                }
                Some(StreamItem::Shred { shred, .. }) => {
                    let first = counter.first_index(&shred);
                    let row = audit_row(&shred, emitters, counter.is_exact().then_some(first));
                    totals.shreds += 1;
                    totals.txs += shred.transactions.len() as u64;
                    totals.events += row.events.len() as u64;
                    totals.undecodable += u64::from(row.undecodable);
                    totals.shreds_with_state += u64::from(!shred.state_changes.is_empty());
                    totals.shreds_with_silent += u64::from(!row.silent.is_empty());
                    if let Some(out) = audit.as_mut().filter(|_| !row.is_empty()) {
                        serde_json::to_writer(&mut *out, &row)?;
                        out.write_all(b"\n")?;
                    }
                }
                // The stream task ended on its own; nothing more will arrive.
                None => break,
            },
            _ = status.tick() => {
                totals.absorb(&stats);
                eprintln!("{}", totals.status());
            }
            _ = &mut deadline => break,
            _ = tokio::signal::ctrl_c() => break,
        }
    }

    // Stopping is best effort: if the stream task already exited, the send has no receiver and that is fine.
    let _ = stop_tx.send(true);
    let _ = stream.await;
    if let Some(mut out) = audit {
        out.flush()?;
    }
    totals.absorb(&stats);
    println!("{}", totals.status());
    Ok(totals)
}
