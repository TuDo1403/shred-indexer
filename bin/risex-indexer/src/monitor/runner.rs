//! How the monitor's shards run: a shard called directly on the loop's thread, or on a thread of its own
//! behind a bounded queue, and what each hands to the consumer.

use std::{
    sync::{
        Mutex,
        mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use risex_views::{At, Change, Shard, Update};

use super::{Message, MonitorReport, Unit};
use crate::latency::Histogram;

/// What a shard hands to the consumer: its queue, and whether it has dropped a message.
#[derive(Debug)]
pub(super) struct Outbox {
    pub(super) shard: usize,
    pub(super) queue: SyncSender<Message>,
    /// The queue was full: the next message is the full set.
    pub(super) behind: bool,
    pub(super) suspect: Option<At>,
    pub(super) messages: u64,
    pub(super) overflows: u64,
    pub(super) changes: u64,
    pub(super) suspect_periods: u64,
    /// The shard was sent an update since its last commit: only such a commit is a check, and a verdict.
    pub(super) touched: bool,
    /// One commit of the shard with its delivery, for a commit that had updates.
    pub(super) check: Histogram,
    /// For each commit that had updates and came by a shred: the shred's arrival, the flush it ended at, and when
    /// the delivery ended. A flush's verdict is the latest end over the shards, which `verdicts` takes at the end
    /// of the run so that the loop and the shards pay for one push each.
    // shortcut: 48 bytes per flush with updates kept for the whole run, reduced at the end; a run of days wants a
    // per-flush slot the shards finish into instead.
    pub(super) stamps: Vec<(Instant, At, Instant)>,
}

impl Outbox {
    pub(super) fn new(shard: usize, queue: SyncSender<Message>) -> Self {
        Self {
            shard,
            queue,
            behind: false,
            suspect: None,
            messages: 0,
            overflows: 0,
            changes: 0,
            suspect_periods: 0,
            touched: false,
            check: Histogram::default(),
            stamps: Vec::new(),
        }
    }

    /// Commits what the shard was sent and delivers what it changed: the shard's check. A shard that was sent
    /// nothing since its last commit has nothing to check and no part in the flush's verdict. The end of the
    /// delivery of one that did is stamped here. Returns how long the commit took.
    pub(super) fn commit(
        &mut self,
        shard: &mut Shard,
        changes: &mut Vec<Change>,
        at: At,
        received: Option<Instant>,
    ) -> Duration {
        let began = Instant::now();
        shard.apply(Update::Commit, changes);
        self.deliver(shard, changes, at, received);
        let done = Instant::now();
        if std::mem::take(&mut self.touched) {
            self.check.record(done - began);
            if let Some(received) = received {
                self.stamps.push((received, at, done));
            }
        }
        done - began
    }

    /// Sends what the shard's last commit changed, or its full set when messages were dropped.
    pub(super) fn deliver(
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

    pub(super) fn full(&mut self, shard: &Shard, at: At) {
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
    pub(super) fn push(&mut self, message: Message) {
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
    pub(super) fn finish(&mut self, shard: &Shard) {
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

/// The verdict of each flush that carried a shred, from the stamps of every shard: the shred's arrival to the
/// latest end of a delivery of the flush. A shard the flush gave nothing has no stamp, so it neither adds a
/// sample nor delays one.
pub(super) fn verdicts<'a>(outboxes: impl IntoIterator<Item = &'a Outbox>) -> Histogram {
    let mut stamps: Vec<_> = outboxes
        .into_iter()
        .flat_map(|outbox| outbox.stamps.iter().copied())
        .collect();
    stamps.sort_unstable_by_key(|&(received, at, _)| (received, at.block, at.tx));
    let mut verdict = Histogram::default();
    for flush in stamps.chunk_by(|a, b| (a.0, a.1.block, a.1.tx) == (b.0, b.1.block, b.1.tx)) {
        let latest = flush.iter().map(|stamp| stamp.2).max();
        if let Some(latest) = latest {
            verdict.record(latest - flush[0].0);
        }
    }
    verdict
}

/// A shard called directly on the loop's thread.
#[derive(Debug)]
pub(super) struct Direct {
    pub(super) shard: Shard,
    pub(super) outbox: Outbox,
    pub(super) changes: Vec<Change>,
}

/// What a shard thread is told.
#[derive(Debug)]
pub(super) enum ToShard {
    /// The updates of one flush in the order they were published, with what its changes are labelled by: the
    /// shard applies them and commits.
    Updates {
        at: At,
        received: Option<Instant>,
        updates: Vec<Update>,
    },
    /// Forget everything: the batch of a rebuild follows.
    Reset,
    /// A whole publish in one message, so that it fits any queue: applied in order, after which the shard
    /// tells the consumer what it holds as a full set (what a start or a rebuild finds is a state, not changes).
    Batch {
        at: At,
        updates: Vec<Update>,
    },
    Units(Sender<Vec<Unit>>),
}

/// A shard on its own thread.
#[derive(Debug)]
pub(super) struct Worker {
    pub(super) to: SyncSender<ToShard>,
    pub(super) handle: JoinHandle<WorkerEnd>,
    /// The updates of the flush in progress, sent as one message at its commit.
    pub(super) pending: Vec<Update>,
    /// An update was dropped: the shard is stale until it is reset and sent its accounts again.
    pub(super) behind: bool,
    /// Not before this is the rebuild tried again, and how long the wait grows to if it fails.
    pub(super) retry_at: Instant,
    pub(super) delay: Duration,
}

#[derive(Debug)]
pub(super) struct WorkerEnd {
    pub(super) outbox: Outbox,
    pub(super) rechecks: u64,
    pub(super) leg_computes: u64,
    pub(super) units: Vec<Unit>,
}

/// Applies `updates` in order. Returns what the shard had checked before each reset among them, which the
/// reset forgets.
fn apply_all(shard: &mut Shard, updates: Vec<Update>, changes: &mut Vec<Change>) -> u64 {
    let mut rechecks = 0;
    for update in updates {
        if matches!(update, Update::Reset) {
            rechecks += shard.rechecks();
        }
        shard.apply(update, changes);
    }
    rechecks
}

/// How long a shard thread that owes the consumer a full set waits for a message before it tries again.
const OWED_RETRY: Duration = Duration::from_millis(100);

pub(super) fn work(
    rx: &Receiver<ToShard>,
    mut outbox: Outbox,
    wake: bool,
    hold: Option<&Mutex<()>>,
) -> WorkerEnd {
    let (mut shard, mut changes, mut rechecks) = (Shard::with_wake(wake), Vec::new(), 0);
    let mut last = At { block: 0, tx: 0 };
    loop {
        // A flush that has nothing for this shard does not come here, so a full set the consumer is owed
        // cannot wait for the next message.
        let message = if outbox.behind {
            match rx.recv_timeout(OWED_RETRY) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => {
                    outbox.full(&shard, last);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            let Ok(message) = rx.recv() else { break };
            message
        };
        if let ToShard::Updates { at, .. } | ToShard::Batch { at, .. } = &message {
            last = *at;
        }
        // Held by a test while it wants the queue to fill.
        drop(hold.map(Mutex::lock));
        match message {
            ToShard::Updates {
                at,
                received,
                updates,
            } => {
                rechecks += apply_all(&mut shard, updates, &mut changes);
                outbox.touched = true;
                outbox.commit(&mut shard, &mut changes, at, received);
            }
            ToShard::Reset => {
                rechecks += apply_all(&mut shard, vec![Update::Reset], &mut changes);
            }
            ToShard::Batch { at, updates } => {
                rechecks += apply_all(&mut shard, updates, &mut changes);
                changes.clear();
                outbox.touched = false;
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
        leg_computes: shard.leg_computes(),
        units: shard.units(),
    }
}

#[derive(Debug)]
pub(super) enum Runner {
    Direct(Box<Direct>),
    Thread(Worker),
}

/// Hands updates to the shards for one transaction.
pub(super) struct Fanout<'a> {
    pub(super) runners: &'a mut [Runner],
    pub(super) report: &'a mut MonitorReport,
    pub(super) at: At,
    pub(super) received: Option<Instant>,
    /// What the direct shard spent checking: the loop's time that is not the hand-over.
    pub(super) checked: Duration,
}

impl<'a> Fanout<'a> {
    pub(super) const fn new(
        runners: &'a mut [Runner],
        report: &'a mut MonitorReport,
        at: At,
        received: Option<Instant>,
    ) -> Self {
        Self {
            runners,
            report,
            at,
            received,
            checked: Duration::ZERO,
        }
    }

    pub(super) fn send(&mut self, to: Option<usize>, update: Update) {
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

    pub(super) fn send_to(&mut self, at: usize, update: Update) {
        let (call, received) = (self.at, self.received);
        match &mut self.runners[at] {
            Runner::Direct(direct) => {
                let Direct {
                    shard,
                    outbox,
                    changes,
                } = &mut **direct;
                if !matches!(update, Update::Commit) {
                    outbox.touched = true;
                    shard.apply(update, changes);
                } else if outbox.touched || outbox.behind {
                    // A commit of nothing finds nothing: skipped unless the consumer is owed a full set.
                    self.checked += outbox.commit(shard, changes, call, received);
                }
            }
            Runner::Thread(worker) => {
                if worker.behind {
                    self.report.shard_overflows += 1;
                    return;
                }
                if !matches!(update, Update::Commit) {
                    worker.pending.push(update);
                    return;
                }
                // shortcut: a Vec is allocated per flush and shard; recycle it through a return channel if a
                // profile shows it.
                if worker.pending.is_empty() {
                    return;
                }
                let updates = std::mem::take(&mut worker.pending);
                let dropped = updates.len() as u64 + 1;
                let message = ToShard::Updates {
                    at: call,
                    received,
                    updates,
                };
                if worker.to.try_send(message).is_ok() {
                    self.report.shard_messages += 1;
                } else {
                    self.report.shard_overflows += dropped;
                    worker.behind = true;
                }
            }
        }
    }
}

impl Drop for Fanout<'_> {
    /// Every publish ends with a commit: updates left here would go out with the next flush, under its label.
    fn drop(&mut self) {
        debug_assert!(
            std::thread::panicking()
                || self.runners.iter().all(
                    |runner| !matches!(runner, Runner::Thread(worker) if !worker.pending.is_empty())
                ),
            "a publish ended without a commit"
        );
    }
}
