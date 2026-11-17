//! How the monitor's shards run: a shard called directly on the loop's thread, or on a thread of its own
//! behind a bounded queue, and what each hands to the consumer.

use std::{
    sync::{
        Mutex,
        mpsc::{Receiver, Sender, SyncSender, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use risex_views::{At, Change, Shard, Update};

use super::{Message, MonitorReport, Unit};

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
}

impl Outbox {
    pub(super) const fn new(shard: usize, queue: SyncSender<Message>) -> Self {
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

/// A shard on its own thread.
#[derive(Debug)]
pub(super) struct Worker {
    pub(super) to: SyncSender<ToShard>,
    pub(super) handle: JoinHandle<WorkerEnd>,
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
    pub(super) units: Vec<Unit>,
}

pub(super) fn work(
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
}

impl Fanout<'_> {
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
