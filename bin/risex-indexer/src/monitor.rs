//! The liquidatable monitor on the follow loop: a publisher and shards over the pending state, and a bounded
//! queue to a consumer that the loop never waits on.
//!
//! The loop applies each pending transaction and hands the monitor what that transaction touched; the
//! monitor publishes it to the shards and pushes the verdict changes to the consumer. The consumer here
//! logs them: it stands where the liquidation keeper will.

use std::{
    io::Write,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread::JoinHandle,
    time::Instant,
};

use risex_state::state::State;
use risex_views::{At, Change, Publisher, Shard, Update, Verdict};
use serde::Serialize;

use crate::latency::{Histogram, Summary};

/// How the monitor runs.
#[derive(Debug, Clone)]
pub struct MonitorOptions {
    /// How many shards the accounts are split into.
    pub shards: usize,
    /// How many messages the consumer's queue holds before the loop drops one.
    pub queue: usize,
    /// Where the consumer writes the changes, one JSON line each.
    pub out: Option<PathBuf>,
    /// A test holds this lock to keep the consumer from taking messages, so that the queue fills.
    pub hold: Option<Arc<Mutex<()>>>,
}

/// One unit that is not healthy.
pub type Unit = (u32, Option<u16>, Verdict);

/// What the consumer is told.
#[derive(Debug)]
pub enum Message {
    /// What one transaction changed.
    Changes {
        /// The transaction.
        at: At,
        /// When the shred that carried it arrived, if it came by a shred.
        received: Option<Instant>,
        /// The units whose verdict changed.
        changes: Vec<Change>,
        /// The markets without a book, when they changed: while there are any every Cross unit is unknown.
        bookless: Option<Vec<u16>>,
        /// Since when the state is suspect, if it is.
        suspect: Option<At>,
    },
    /// Everything now, after the queue was full and messages were dropped.
    Full {
        /// The transaction after which this is the state.
        at: At,
        /// Every unit that is not healthy.
        units: Vec<Unit>,
        /// The markets without a book.
        bookless: Vec<u16>,
        /// Since when the state is suspect, if it is.
        suspect: Option<At>,
    },
}

/// What the monitor did.
#[derive(Debug, Default, Serialize)]
pub struct MonitorReport {
    /// Risk records published to shards.
    pub records: u64,
    /// Market rows published (to every shard each).
    pub market_rows: u64,
    /// Units checked by the shards.
    pub rechecks: u64,
    /// Verdict changes found.
    pub changes: u64,
    /// Messages the consumer was sent.
    pub messages: u64,
    /// Messages dropped because the queue was full.
    pub queue_overflows: u64,
    /// Rollbacks published again.
    pub rollbacks_republished: u64,
    /// Times the state became suspect (a reducer error on the pending side).
    pub suspect_periods: u64,
    /// Units that are not healthy now.
    pub units_now: u64,
    /// What the consumer took: messages, changes, and full sets.
    pub consumed: ConsumerReport,
    /// Publishing and the shards' checks for one transaction.
    pub detect: Summary,
    /// From the arrival of a shred to the end of detecting its transaction.
    pub shred_to_detected: Summary,
}

/// What the consumer counted.
#[derive(Debug, Default, Serialize)]
pub struct ConsumerReport {
    /// Messages taken.
    pub messages: u64,
    /// Changes in them.
    pub changes: u64,
    /// Of the messages, the full sets.
    pub fulls: u64,
}

/// The monitor: owned by the follow loop.
#[derive(Debug)]
pub struct Monitor {
    publisher: Publisher,
    shards: Vec<Shard>,
    queue: SyncSender<Message>,
    consumer: Option<JoinHandle<ConsumerReport>>,
    /// The queue was full: the next message is the full set.
    behind: bool,
    suspect: Option<At>,
    changes: Vec<Change>,
    report: MonitorReport,
    detect: Histogram,
    shred_to_detected: Histogram,
}

impl Monitor {
    /// Turns reporting on in `state` (the pending one) and publishes everything.
    pub fn start(options: &MonitorOptions, state: &mut State) -> eyre::Result<Self> {
        eyre::ensure!(options.shards > 0, "the monitor needs at least one shard");
        eyre::ensure!(options.queue > 0, "the monitor's queue must hold a message");
        let (queue, taken) = sync_channel(options.queue);
        let out = options
            .out
            .as_ref()
            .map(|path| {
                std::fs::File::create(path)
                    .map(std::io::BufWriter::new)
                    .map_err(|error| eyre::eyre!("creating {}: {error}", path.display()))
            })
            .transpose()?;
        let hold = options.hold.clone();
        let consumer = std::thread::Builder::new()
            .name("monitor-consumer".into())
            .spawn(move || consume(&taken, out, hold.as_deref()))?;
        let mut monitor = Self {
            publisher: Publisher::new(options.shards),
            shards: (0..options.shards).map(|_| Shard::new()).collect(),
            queue,
            consumer: Some(consumer),
            behind: false,
            suspect: None,
            changes: Vec::new(),
            report: MonitorReport::default(),
            detect: Histogram::default(),
            shred_to_detected: Histogram::default(),
        };
        state.report_touched(true);
        let Self {
            publisher,
            shards,
            changes,
            report,
            ..
        } = &mut monitor;
        publisher.start(state, &mut |to, update| {
            route(shards, changes, report, to, update);
        });
        // What the start finds is the state of the market, not a change: the consumer is told the units
        // that are not healthy as a full set.
        monitor.changes.clear();
        let at = At { block: 0, tx: 0 };
        monitor.push_full(at);
        Ok(monitor)
    }

    /// After one pending transaction. `errors`: the transaction had a reducer error. `received`: when the
    /// shred that carried it arrived.
    pub fn after_tx(&mut self, state: &mut State, errors: bool, at: At, received: Option<Instant>) {
        let began = Instant::now();
        let Self {
            publisher,
            shards,
            changes,
            report,
            ..
        } = self;
        publisher.after_tx(state, errors, at, &mut |to, update| {
            route(shards, changes, report, to, update);
        });
        self.deliver(at, received);
        self.detect.record(began.elapsed());
        if let Some(received) = received {
            self.shred_to_detected.record(received.elapsed());
        }
    }

    /// The pending state's time moved at a seal.
    pub fn time_moved(&mut self, state: &State, at: At) {
        let Self {
            publisher,
            shards,
            changes,
            report,
            ..
        } = self;
        publisher.time_moved(state, &mut |to, update| {
            route(shards, changes, report, to, update);
        });
        self.deliver(at, None);
    }

    /// Block `block` sealed, and pending agreed with it: what pending did before it is confirmed.
    pub fn sealed(&mut self, block: u64) {
        self.publisher.sealed();
        if self.suspect.is_some_and(|since| since.block <= block) {
            let Self {
                publisher,
                shards,
                changes,
                report,
                ..
            } = self;
            publisher.settled(&mut |to, update| route(shards, changes, report, to, update));
            self.deliver(At { block, tx: 0 }, None);
        }
    }

    /// Pending was replaced by the sealed state.
    pub fn rolled_back(&mut self, state: &State, at: At) {
        let Self {
            publisher,
            shards,
            changes,
            report,
            ..
        } = self;
        publisher.rolled_back(state, &mut |to, update| {
            route(shards, changes, report, to, update);
        });
        self.report.rollbacks_republished += 1;
        self.deliver(at, None);
    }

    /// Sends what the last updates changed, or the full set when messages were dropped.
    fn deliver(&mut self, at: At, received: Option<Instant>) {
        let suspect = self.shards.first().and_then(Shard::suspect);
        if suspect.is_some() && self.suspect.is_none() {
            self.report.suspect_periods += 1;
        }
        let bookless = self
            .shards
            .iter_mut()
            .filter_map(Shard::take_bookless_change)
            .next();
        let quiet = self.changes.is_empty() && bookless.is_none() && suspect == self.suspect;
        self.suspect = suspect;
        self.report.changes += self.changes.len() as u64;
        if self.behind {
            self.changes.clear();
            self.push_full(at);
        } else if !quiet {
            let changes = std::mem::take(&mut self.changes);
            self.push(Message::Changes {
                at,
                received,
                changes,
                bookless,
                suspect,
            });
        }
    }

    fn units(&self) -> Vec<Unit> {
        let mut units: Vec<Unit> = self.shards.iter().flat_map(Shard::units).collect();
        units.sort_unstable_by_key(|&(user, market, _)| (user, market));
        units
    }

    fn push_full(&mut self, at: At) {
        let message = Message::Full {
            at,
            units: self.units(),
            bookless: self.shards.first().map(Shard::bookless).unwrap_or_default(),
            suspect: self.suspect,
        };
        self.behind = false;
        self.push(message);
    }

    /// Never waits: a full queue drops the message and the next one is the full set.
    fn push(&mut self, message: Message) {
        match self.queue.try_send(message) {
            Ok(()) => self.report.messages += 1,
            Err(TrySendError::Full(_)) => {
                self.report.queue_overflows += 1;
                self.behind = true;
            }
            // The consumer ended: nothing to tell.
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// The units that are not healthy now, for the report and for tests.
    pub fn current_units(&self) -> Vec<Unit> {
        self.units()
    }

    /// Ends the monitor: the consumer takes what is queued, and the counts are returned.
    pub fn finish(mut self) -> MonitorReport {
        let mut report = std::mem::take(&mut self.report);
        report.rechecks = self.shards.iter().map(Shard::rechecks).sum();
        report.units_now = self.units().len() as u64;
        report.detect = self.detect.summary();
        report.shred_to_detected = self.shred_to_detected.summary();
        // The run is over: if messages were dropped, the consumer is owed the full set, and may be waited for
        // (a little: a consumer that is stuck must not hold the end of the run).
        if self.behind {
            let at = At {
                block: u64::MAX,
                tx: 0,
            };
            let mut message = Message::Full {
                at,
                units: self.units(),
                bookless: self.shards.first().map(Shard::bookless).unwrap_or_default(),
                suspect: self.suspect,
            };
            for _ in 0..200 {
                match self.queue.try_send(message) {
                    Err(TrySendError::Full(back)) => {
                        message = back;
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    _ => break,
                }
            }
        }
        let consumer = self.consumer.take();
        // The sender goes first: the consumer ends when the queue is empty and closed.
        drop(self.queue);
        if let Some(consumer) = consumer {
            report.consumed = consumer.join().unwrap_or_default();
        }
        report
    }
}

/// Gives an update to the shard it is for, or to every shard.
fn route(
    shards: &mut [Shard],
    changes: &mut Vec<Change>,
    report: &mut MonitorReport,
    to: Option<usize>,
    update: Update,
) {
    match &update {
        Update::Record(_) => report.records += 1,
        Update::Market(_) => report.market_rows += 1,
        _ => {}
    }
    match to {
        Some(shard) => shards[shard.min(shards.len() - 1)].apply(update, changes),
        None => {
            for shard in shards {
                shard.apply(update.clone(), changes);
            }
        }
    }
}

/// The consumer: one JSON line per change, and counts.
fn consume(
    taken: &Receiver<Message>,
    mut out: Option<std::io::BufWriter<std::fs::File>>,
    hold: Option<&Mutex<()>>,
) -> ConsumerReport {
    let mut report = ConsumerReport::default();
    let mut suspect = None;
    while let Ok(message) = taken.recv() {
        // Held by a test while it wants the queue to fill.
        drop(hold.map(Mutex::lock));
        report.messages += 1;
        let now = match &message {
            Message::Changes { suspect, .. } | Message::Full { suspect, .. } => *suspect,
        };
        let doubt = (now != suspect).then(|| {
            serde_json::json!({ "suspect": now.map(|at| serde_json::json!({ "block": at.block, "tx": at.tx })) })
        });
        suspect = now;
        let lines = match &message {
            Message::Changes { at, changes, .. } => {
                report.changes += changes.len() as u64;
                changes
                    .iter()
                    .map(|change| change_line(*at, change))
                    .collect::<Vec<_>>()
            }
            Message::Full { at, units, .. } => {
                report.fulls += 1;
                units
                    .iter()
                    .map(|(user, market, verdict)| {
                        serde_json::json!({
                            "full": true, "block": at.block, "tx": at.tx, "user": user,
                            "market": market, "verdict": format!("{verdict:?}"),
                        })
                    })
                    .collect()
            }
        };
        if let Some(out) = out.as_mut() {
            for line in doubt.into_iter().chain(lines) {
                let _ = writeln!(out, "{line}");
            }
        }
    }
    if let Some(mut out) = out {
        let _ = out.flush();
    }
    report
}

fn change_line(at: At, change: &Change) -> serde_json::Value {
    serde_json::json!({
        "block": at.block, "tx": at.tx, "user": change.user, "address": change.address.to_string(),
        "market": change.market, "verdict": format!("{:?}", change.verdict),
        "balance": change.balance.map(|v| v.to_string()), "margin": change.margin.map(|v| v.to_string()),
    })
}
