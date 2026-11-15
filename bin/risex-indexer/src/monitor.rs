//! The liquidatable monitor on the follow loop: a publisher and shards over the pending state, and a bounded
//! queue to a consumer that the loop never waits on.
//!
//! The loop applies each pending transaction and hands the monitor what that transaction touched; the
//! monitor publishes it to the shards and the shards push the verdict changes to the consumer. One shard is a
//! direct call on the loop's thread. Several are threads, each fed by its own bounded queue of updates: a
//! queue that is full drops the update and marks the shard behind, and when it has room again the shard is
//! reset and sent its accounts again from the state, so that what it reports afterwards equals a fresh start.
//! The consumer here logs the changes: it stands where the liquidation keeper will.

use std::{
    io::Write,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender, SyncSender, TrySendError, channel, sync_channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use risex_state::state::State;
use risex_views::{At, Change, Publisher, Shard, Update, Verdict};
use serde::Serialize;

use crate::latency::{Histogram, Summary};

/// How the monitor runs.
#[derive(Debug, Clone)]
pub struct MonitorOptions {
    /// How many shards the accounts are split into. One is called directly, more are threads.
    pub shards: usize,
    /// Whether a shard re-checks only the accounts a mark move can have changed (step C) and not every holder
    /// of the market that moved (step B). The units are the same.
    pub wake: bool,
    /// How many messages the consumer's queue holds before a shard drops one.
    pub queue: usize,
    /// How many updates a shard thread's queue holds before the loop drops one and marks it behind.
    pub shard_queue: usize,
    /// Where the consumer writes the changes, one JSON line each.
    pub out: Option<PathBuf>,
    /// A test holds this lock to keep the consumer from taking messages, so that its queue fills.
    pub hold: Option<Arc<Mutex<()>>>,
    /// A test holds this lock to keep the shard threads from taking updates, so that their queues fill.
    pub shard_hold: Option<Arc<Mutex<()>>>,
}

/// One unit that is not healthy.
pub type Unit = (u32, Option<u16>, Verdict);

/// What the consumer is told.
#[derive(Debug)]
pub enum Message {
    /// What one transaction changed in one shard.
    Changes {
        /// The shard.
        shard: usize,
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
    /// Everything one shard holds now, after messages were dropped or at the start.
    Full {
        /// The shard.
        shard: usize,
        /// The transaction after which this is the state.
        at: At,
        /// Every unit of the shard that is not healthy.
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
    /// Messages dropped because the consumer's queue was full.
    pub queue_overflows: u64,
    /// Updates dropped because a shard's queue was full.
    pub shard_overflows: u64,
    /// Times a shard that had fallen behind was reset and sent its accounts again.
    pub shard_resets: u64,
    /// Rollbacks published again.
    pub rollbacks_republished: u64,
    /// Times the state became suspect (a reducer error on the pending side).
    pub suspect_periods: u64,
    /// Units that are not healthy now.
    pub units_now: u64,
    /// The most users one transaction touched, repeats included.
    pub max_touched_users: u64,
    /// What the consumer took: messages, changes, and full sets.
    pub consumed: ConsumerReport,
    /// Publishing and the shards' checks for one transaction (a direct shard's included).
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

/// What a shard hands to the consumer: its queue, and whether it has dropped a message.
#[derive(Debug)]
struct Outbox {
    shard: usize,
    queue: SyncSender<Message>,
    /// The queue was full: the next message is the full set.
    behind: bool,
    suspect: Option<At>,
    messages: u64,
    overflows: u64,
    changes: u64,
    suspect_periods: u64,
}

impl Outbox {
    const fn new(shard: usize, queue: SyncSender<Message>) -> Self {
        Self {
            shard,
            queue,
            behind: false,
            suspect: None,
            messages: 0,
            overflows: 0,
            changes: 0,
            suspect_periods: 0,
        }
    }

    /// Sends what the shard's last commit changed, or its full set when messages were dropped.
    fn deliver(
        &mut self,
        shard: &mut Shard,
        changes: &mut Vec<Change>,
        at: At,
        received: Option<Instant>,
    ) {
        let suspect = shard.suspect();
        if suspect.is_some() && self.suspect.is_none() {
            self.suspect_periods += 1;
        }
        let bookless = shard.take_bookless_change();
        let quiet = changes.is_empty() && bookless.is_none() && suspect == self.suspect;
        self.suspect = suspect;
        self.changes += changes.len() as u64;
        if self.behind {
            changes.clear();
            self.full(shard, at);
        } else if !quiet {
            let changes = std::mem::take(changes);
            self.push(Message::Changes {
                shard: self.shard,
                at,
                received,
                changes,
                bookless,
                suspect,
            });
        }
    }

    fn full(&mut self, shard: &Shard, at: At) {
        self.behind = false;
        self.push(Message::Full {
            shard: self.shard,
            at,
            units: shard.units(),
            bookless: shard.bookless(),
            suspect: self.suspect,
        });
    }

    /// Never waits: a full queue drops the message and the next one is the full set.
    fn push(&mut self, message: Message) {
        match self.queue.try_send(message) {
            Ok(()) => self.messages += 1,
            Err(TrySendError::Full(_)) => {
                self.overflows += 1;
                self.behind = true;
            }
            // The consumer ended: nothing to tell.
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// The run is over: if messages were dropped the consumer is owed the full set, and may be waited for (a
    /// little: a consumer that is stuck must not hold the end of the run).
    fn finish(&mut self, shard: &Shard) {
        if !self.behind {
            return;
        }
        let mut message = Message::Full {
            shard: self.shard,
            at: At {
                block: u64::MAX,
                tx: 0,
            },
            units: shard.units(),
            bookless: shard.bookless(),
            suspect: self.suspect,
        };
        for _ in 0..200 {
            match self.queue.try_send(message) {
                Err(TrySendError::Full(back)) => {
                    message = back;
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => break,
            }
        }
    }
}

/// A shard called directly on the loop's thread.
#[derive(Debug)]
struct Direct {
    shard: Shard,
    outbox: Outbox,
    changes: Vec<Change>,
}

/// What a shard thread is told.
#[derive(Debug)]
enum ToShard {
    Apply(Update),
    /// The end of one transaction's updates, with what its changes are labelled by.
    Commit {
        at: At,
        received: Option<Instant>,
    },
    /// A whole publish in one message, so that it fits any queue: applied in order, after which the shard
    /// tells the consumer what it holds as a full set (what a start or a rebuild finds is a state, not changes).
    Batch {
        at: At,
        updates: Vec<Update>,
    },
    Units(Sender<Vec<Unit>>),
}

/// The least and the most time between two attempts to rebuild a shard that fell behind.
const RETRY_MIN: Duration = Duration::from_millis(50);
const RETRY_MAX: Duration = Duration::from_secs(2);

/// A shard on its own thread.
#[derive(Debug)]
struct Worker {
    to: SyncSender<ToShard>,
    handle: JoinHandle<WorkerEnd>,
    /// An update was dropped: the shard is stale until it is reset and sent its accounts again.
    behind: bool,
    /// Not before this is the rebuild tried again, and how long the wait grows to if it fails.
    retry_at: Instant,
    delay: Duration,
}

#[derive(Debug)]
struct WorkerEnd {
    outbox: Outbox,
    rechecks: u64,
    units: Vec<Unit>,
}

fn work(
    rx: &Receiver<ToShard>,
    mut outbox: Outbox,
    wake: bool,
    hold: Option<&Mutex<()>>,
) -> WorkerEnd {
    let (mut shard, mut changes, mut rechecks) = (Shard::with_wake(wake), Vec::new(), 0);
    while let Ok(message) = rx.recv() {
        // Held by a test while it wants the queue to fill.
        drop(hold.map(Mutex::lock));
        match message {
            ToShard::Apply(update) => {
                if matches!(update, Update::Reset) {
                    rechecks += shard.rechecks();
                }
                shard.apply(update, &mut changes);
            }
            ToShard::Commit { at, received } => {
                shard.apply(Update::Commit, &mut changes);
                outbox.deliver(&mut shard, &mut changes, at, received);
            }
            ToShard::Batch { at, updates } => {
                for update in updates {
                    if matches!(update, Update::Reset) {
                        rechecks += shard.rechecks();
                    }
                    shard.apply(update, &mut changes);
                }
                changes.clear();
                outbox.full(&shard, at);
            }
            ToShard::Units(reply) => {
                let _ = reply.send(shard.units());
            }
        }
    }
    outbox.finish(&shard);
    WorkerEnd {
        outbox,
        rechecks: rechecks + shard.rechecks(),
        units: shard.units(),
    }
}

#[derive(Debug)]
enum Runner {
    Direct(Box<Direct>),
    Thread(Worker),
}

/// Hands updates to the shards for one transaction.
struct Fanout<'a> {
    runners: &'a mut [Runner],
    report: &'a mut MonitorReport,
    at: At,
    received: Option<Instant>,
}

impl Fanout<'_> {
    fn send(&mut self, to: Option<usize>, update: Update) {
        match (&update, to) {
            (Update::Record(_), _) => self.report.records += 1,
            (Update::Market(_), None) => self.report.market_rows += 1,
            _ => {}
        }
        match to {
            Some(shard) => {
                let at = shard % self.runners.len();
                self.send_to(at, update);
            }
            None => {
                for at in 0..self.runners.len() {
                    self.send_to(at, update.clone());
                }
            }
        }
    }

    fn send_to(&mut self, at: usize, update: Update) {
        let (call, received) = (self.at, self.received);
        match &mut self.runners[at] {
            Runner::Direct(direct) => {
                let commit = matches!(update, Update::Commit);
                direct.shard.apply(update, &mut direct.changes);
                if commit {
                    let Direct {
                        shard,
                        outbox,
                        changes,
                    } = &mut **direct;
                    outbox.deliver(shard, changes, call, received);
                }
            }
            Runner::Thread(worker) => {
                if worker.behind {
                    self.report.shard_overflows += 1;
                    return;
                }
                let message = match update {
                    Update::Commit => ToShard::Commit { at: call, received },
                    update => ToShard::Apply(update),
                };
                if worker.to.try_send(message).is_err() {
                    self.report.shard_overflows += 1;
                    worker.behind = true;
                }
            }
        }
    }
}

/// The monitor: owned by the follow loop.
#[derive(Debug)]
pub struct Monitor {
    publisher: Publisher,
    runners: Vec<Runner>,
    queue: SyncSender<Message>,
    consumer: Option<JoinHandle<ConsumerReport>>,
    /// The first pending transaction with a reducer error not yet confirmed by a seal or put right by a
    /// rollback.
    suspect: Option<At>,
    report: MonitorReport,
    max_touched: usize,
    detect: Histogram,
    shred_to_detected: Histogram,
}

impl Monitor {
    /// Turns reporting on in `state` (the pending one) and publishes everything.
    pub fn start(options: &MonitorOptions, state: &mut State) -> eyre::Result<Self> {
        eyre::ensure!(options.shards > 0, "the monitor needs at least one shard");
        eyre::ensure!(options.queue > 0, "the monitor's queue must hold a message");
        eyre::ensure!(
            options.shard_queue > 0,
            "a shard's queue must hold an update"
        );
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
        let mut runners = Vec::with_capacity(options.shards);
        for shard in 0..options.shards {
            let outbox = Outbox::new(shard, queue.clone());
            runners.push(if options.shards == 1 {
                Runner::Direct(Box::new(Direct {
                    shard: Shard::with_wake(options.wake),
                    outbox,
                    changes: Vec::new(),
                }))
            } else {
                let (to, rx) = sync_channel(options.shard_queue);
                let (hold, wake) = (options.shard_hold.clone(), options.wake);
                let handle = std::thread::Builder::new()
                    .name(format!("monitor-shard-{shard}"))
                    .spawn(move || work(&rx, outbox, wake, hold.as_deref()))?;
                Runner::Thread(Worker {
                    to,
                    handle,
                    behind: false,
                    retry_at: Instant::now(),
                    delay: RETRY_MIN,
                })
            });
        }
        let mut monitor = Self {
            publisher: Publisher::new(options.shards),
            runners,
            queue,
            consumer: Some(consumer),
            suspect: None,
            report: MonitorReport::default(),
            max_touched: 0,
            detect: Histogram::default(),
            shred_to_detected: Histogram::default(),
        };
        state.report_touched(true);
        let at = At { block: 0, tx: 0 };
        // The start is one batch per shard: what it finds is the state of the market, not changes.
        let shards = monitor.runners.len();
        let mut batches: Vec<Vec<Update>> = vec![Vec::new(); shards];
        monitor.publisher.start(state, &mut |to, update| match to {
            Some(shard) => batches[shard % shards].push(update),
            None => batches
                .iter_mut()
                .for_each(|batch| batch.push(update.clone())),
        });
        for (runner, updates) in monitor.runners.iter_mut().zip(batches) {
            match runner {
                Runner::Direct(direct) => {
                    for update in updates {
                        direct.shard.apply(update, &mut direct.changes);
                    }
                    direct.changes.clear();
                    let Direct { shard, outbox, .. } = &mut **direct;
                    outbox.full(shard, at);
                }
                Runner::Thread(worker) => {
                    worker.behind = worker.to.try_send(ToShard::Batch { at, updates }).is_err();
                }
            }
        }
        Ok(monitor)
    }

    /// After one pending transaction. `errors`: the transaction had a reducer error. `received`: when the
    /// shred that carried it arrived.
    pub fn after_tx(&mut self, state: &mut State, errors: bool, at: At, received: Option<Instant>) {
        let began = Instant::now();
        if errors {
            self.suspect.get_or_insert(at);
        }
        let Self {
            publisher,
            runners,
            report,
            ..
        } = self;
        let mut fan = Fanout {
            runners,
            report,
            at,
            received,
        };
        publisher.after_tx(state, errors, at, &mut |to, update| fan.send(to, update));
        self.max_touched = self.max_touched.max(self.publisher.last_touched());
        self.recover(state, at);
        self.detect.record(began.elapsed());
        if let Some(received) = received {
            self.shred_to_detected.record(received.elapsed());
        }
    }

    /// The pending state's time moved at a seal.
    pub fn time_moved(&mut self, state: &State, at: At) {
        let Self {
            publisher,
            runners,
            report,
            ..
        } = self;
        let mut fan = Fanout {
            runners,
            report,
            at,
            received: None,
        };
        publisher.time_moved(state, &mut |to, update| fan.send(to, update));
        self.recover(state, at);
    }

    /// Block `block` sealed, and pending agreed with it: what pending did before it is confirmed.
    pub fn sealed(&mut self, block: u64) {
        self.publisher.sealed(block);
        if self.suspect.is_some_and(|since| since.block <= block) {
            self.suspect = None;
            let at = At { block, tx: 0 };
            let Self {
                publisher,
                runners,
                report,
                ..
            } = self;
            let mut fan = Fanout {
                runners,
                report,
                at,
                received: None,
            };
            publisher.settled(&mut |to, update| fan.send(to, update));
        }
    }

    /// Pending was replaced by the sealed state.
    pub fn rolled_back(&mut self, state: &State, at: At) {
        self.suspect = None;
        let Self {
            publisher,
            runners,
            report,
            ..
        } = self;
        let mut fan = Fanout {
            runners,
            report,
            at,
            received: None,
        };
        publisher.rolled_back(state, &mut |to, update| fan.send(to, update));
        self.report.rollbacks_republished += 1;
        self.recover(state, at);
    }

    /// A shard thread that fell behind and has room again is reset and sent its accounts again, as one batch.
    /// A shard that still has no room is tried again later, after a longer wait each time: the rebuild costs
    /// the loop a record per account of the shard.
    fn recover(&mut self, state: &State, at: At) {
        for shard in 0..self.runners.len() {
            let Runner::Thread(worker) = &mut self.runners[shard] else {
                continue;
            };
            if !worker.behind || Instant::now() < worker.retry_at {
                continue;
            }
            if worker.to.try_send(ToShard::Apply(Update::Reset)).is_err() {
                worker.retry_at = Instant::now() + worker.delay;
                worker.delay = (worker.delay * 2).min(RETRY_MAX);
                continue;
            }
            let mut updates = Vec::new();
            self.publisher
                .republish(state, shard, &mut |_, update| updates.push(update));
            let Runner::Thread(worker) = &mut self.runners[shard] else {
                continue;
            };
            if worker.to.try_send(ToShard::Batch { at, updates }).is_ok() {
                worker.behind = false;
                worker.delay = RETRY_MIN;
                self.report.shard_resets += 1;
            } else {
                worker.retry_at = Instant::now() + worker.delay;
                worker.delay = (worker.delay * 2).min(RETRY_MAX);
            }
        }
    }

    /// How many units the direct shard has checked so far; 0 for shard threads, which are asked at the end.
    pub fn direct_rechecks(&self) -> u64 {
        match self.runners.first() {
            Some(Runner::Direct(direct)) => direct.shard.rechecks(),
            _ => 0,
        }
    }

    /// The units that are not healthy, over all shards. Waits for the shard threads to take what the loop
    /// has sent them.
    pub fn units(&mut self) -> Vec<Unit> {
        let mut units = Vec::new();
        for runner in &self.runners {
            match runner {
                Runner::Direct(direct) => units.extend(direct.shard.units()),
                Runner::Thread(worker) => {
                    let (reply, wait) = channel();
                    if worker.to.send(ToShard::Units(reply)).is_ok()
                        && let Ok(held) = wait.recv()
                    {
                        units.extend(held);
                    }
                }
            }
        }
        units.sort_unstable_by_key(|&(user, market, _)| (user, market));
        units
    }

    /// Ends the monitor: the shards and then the consumer take what is queued, and the counts are returned.
    pub fn finish(mut self) -> MonitorReport {
        let mut report = std::mem::take(&mut self.report);
        report.max_touched_users = self.max_touched as u64;
        report.detect = self.detect.summary();
        report.shred_to_detected = self.shred_to_detected.summary();
        let mut outboxes = Vec::new();
        for runner in std::mem::take(&mut self.runners) {
            match runner {
                Runner::Direct(mut direct) => {
                    direct.outbox.finish(&direct.shard);
                    report.rechecks += direct.shard.rechecks();
                    report.units_now += direct.shard.units().len() as u64;
                    outboxes.push(direct.outbox);
                }
                Runner::Thread(worker) => {
                    // The sender goes first: the thread ends when its queue is empty and closed.
                    drop(worker.to);
                    if let Ok(end) = worker.handle.join() {
                        report.rechecks += end.rechecks;
                        report.units_now += end.units.len() as u64;
                        outboxes.push(end.outbox);
                    }
                }
            }
        }
        for outbox in &outboxes {
            report.messages += outbox.messages;
            report.queue_overflows += outbox.overflows;
            report.changes += outbox.changes;
        }
        report.suspect_periods = outboxes.first().map_or(0, |outbox| outbox.suspect_periods);
        drop(outboxes);
        let consumer = self.consumer.take();
        drop(self.queue);
        if let Some(consumer) = consumer {
            report.consumed = consumer.join().unwrap_or_default();
        }
        report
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
            Message::Changes {
                shard, at, changes, ..
            } => {
                report.changes += changes.len() as u64;
                changes
                    .iter()
                    .map(|change| change_line(*shard, *at, change))
                    .collect::<Vec<_>>()
            }
            Message::Full {
                shard, at, units, ..
            } => {
                report.fulls += 1;
                units
                    .iter()
                    .map(|(user, market, verdict)| {
                        serde_json::json!({
                            "full": true, "shard": shard, "block": at.block, "tx": at.tx, "user": user,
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

fn change_line(shard: usize, at: At, change: &Change) -> serde_json::Value {
    serde_json::json!({
        "shard": shard, "block": at.block, "tx": at.tx, "user": change.user,
        "address": change.address.to_string(), "market": change.market,
        "verdict": format!("{:?}", change.verdict),
        "balance": change.balance.map(|v| v.to_string()), "margin": change.margin.map(|v| v.to_string()),
    })
}
