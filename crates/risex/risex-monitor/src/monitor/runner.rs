//! How the monitor's shards run: a shard called directly on the loop's thread, or on a thread of its own
//! behind a bounded queue, and what each hands to the consumer.

use std::{
    sync::{
        Arc, Mutex,
        atomic::Ordering,
        mpsc::{Receiver, Sender, SyncSender, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use risex_views::{At, Change, Shard, Update};

use super::{Live, Message, MonitorReport, Unit, feed::Feed};
use rise_engine::latency::Histogram;

/// What a shard hands to the consumer: its queue, and whether it has dropped a message.
#[derive(Debug)]
pub(super) struct Outbox {
    pub(super) shard: usize,
    pub(super) queue: SyncSender<Message>,
    /// What the status line reads: the overflows and the suspect periods count here as they happen.
    live: Arc<Live>,
    /// The queue was full: the next message is the full set.
    pub(super) behind: bool,
    pub(super) suspect: Option<At>,
    pub(super) messages: u64,
    pub(super) overflows: u64,
    pub(super) changes: u64,
    pub(super) suspect_periods: u64,
    /// The consumer's queue is closed: its thread ended.
    pub(super) consumer_gone: bool,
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
    pub(super) fn new(shard: usize, queue: SyncSender<Message>, live: Arc<Live>) -> Self {
        Self {
            shard,
            queue,
            live,
            behind: false,
            suspect: None,
            messages: 0,
            overflows: 0,
            changes: 0,
            suspect_periods: 0,
            consumer_gone: false,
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
        let bookless = shard.take_bookless_change();
        let quiet = changes.is_empty() && bookless.is_none() && suspect == self.suspect;
        self.adopt(suspect);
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

    /// Takes the shard's doubt as the one the consumer is told, counting a period that begins.
    fn adopt(&mut self, suspect: Option<At>) {
        if suspect.is_some() && self.suspect.is_none() {
            self.suspect_periods += 1;
            // One shard's count is the report's, the same for all of them.
            if self.shard == 0 {
                self.live.suspect_periods.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.suspect = suspect;
    }

    pub(super) fn full(&mut self, shard: &Shard, at: At) {
        // A rebuilt shard's doubt is what its batch just gave it, which the outbox has not seen.
        self.adopt(shard.suspect());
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
                self.live.queue_overflows.fetch_add(1, Ordering::Relaxed);
                self.behind = true;
            }
            // The consumer ended: nothing to tell, and the run is told at its end.
            Err(TrySendError::Disconnected(_)) => self.consumer_gone = true,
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
    /// The thread ended (it panicked): its queue is closed, and no rebuild helps.
    pub(super) dead: bool,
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

pub(super) fn work(
    rx: &Receiver<ToShard>,
    mut outbox: Outbox,
    wake: bool,
    hold: Option<&Mutex<()>>,
) -> WorkerEnd {
    let (mut shard, mut changes, mut rechecks) = (Shard::with_wake(wake), Vec::new(), 0);
    while let Ok(message) = rx.recv() {
        // Held by a test while it wants the queue to fill.
        // A lock a test poisoned panics this thread.
        drop(hold.map(|lock| lock.lock().expect("a test poisoned the shard's hold")));
        match message {
            ToShard::Apply(update) => {
                outbox.touched = true;
                if matches!(update, Update::Reset) {
                    rechecks += shard.rechecks();
                }
                shard.apply(update, &mut changes);
            }
            ToShard::Commit { at, received } => {
                outbox.commit(&mut shard, &mut changes, at, received);
            }
            ToShard::Batch { at, updates } => {
                for update in updates {
                    if matches!(update, Update::Reset) {
                        rechecks += shard.rechecks();
                    }
                    shard.apply(update, &mut changes);
                }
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
    /// The feed, when there is one: every emission is written to it once, before it is routed.
    pub(super) feed: Option<&'a mut Feed>,
    pub(super) at: At,
    pub(super) received: Option<Instant>,
    /// What the direct shard spent checking: the loop's time that is not the hand-over.
    pub(super) checked: Duration,
}

impl<'a> Fanout<'a> {
    pub(super) const fn new(
        runners: &'a mut [Runner],
        report: &'a mut MonitorReport,
        feed: Option<&'a mut Feed>,
        at: At,
        received: Option<Instant>,
    ) -> Self {
        Self {
            runners,
            report,
            feed,
            at,
            received,
            checked: Duration::ZERO,
        }
    }

    pub(super) fn send(&mut self, to: Option<usize>, update: Update) {
        // Once, here, before the update is routed: a broadcast is one frame, not one per shard.
        if let Some(feed) = &mut self.feed {
            feed.write(&update, self.at);
        }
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
                if matches!(update, Update::Commit) {
                    self.checked += outbox.commit(shard, changes, call, received);
                } else {
                    outbox.touched = true;
                    shard.apply(update, changes);
                }
            }
            Runner::Thread(worker) => {
                if worker.dead {
                    return;
                }
                if worker.behind {
                    self.report.shard_overflows += 1;
                    return;
                }
                let message = match update {
                    Update::Commit => ToShard::Commit { at: call, received },
                    update => ToShard::Apply(update),
                };
                match worker.to.try_send(message) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        self.report.shard_overflows += 1;
                        worker.behind = true;
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        self.report.shards_dead += 1;
                        worker.dead = true;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, mpsc::sync_channel};

    use risex_views::{At, Shard, Update};

    use super::{Direct, Fanout, Feed, Live, Message, MonitorReport, Outbox, Runner};

    /// A shard that was just rebuilt during a doubt holds it, and its full set says so: the outbox had not
    /// seen the doubt, so the set must not repeat what the outbox last told (none).
    #[test]
    fn a_full_set_carries_the_doubt_the_shard_holds() {
        let (queue, taken) = sync_channel(4);
        let mut outbox = Outbox::new(0, queue, Arc::new(Live::default()));
        let mut shard = Shard::with_wake(true);
        let at = At { block: 7, tx: 1 };
        shard.apply(Update::Suspect(at), &mut Vec::new());
        outbox.full(&shard, At { block: 8, tx: 0 });
        let Message::Full { suspect, .. } = taken.recv().unwrap() else {
            panic!("not a full set");
        };
        assert_eq!(suspect, Some(at));
        assert_eq!(outbox.suspect_periods, 1);
        // And a doubt that ended while the shard was behind is not repeated.
        shard.apply(Update::Settled, &mut Vec::new());
        outbox.full(&shard, At { block: 9, tx: 0 });
        let Message::Full { suspect, .. } = taken.recv().unwrap() else {
            panic!("not a full set");
        };
        assert_eq!(suspect, None);
    }

    /// A record of more legs than a frame takes goes through the fan-out: the run goes on (the shard got it and
    /// the commit), the feed counts it lost, and a mirror stops at the marker instead of missing the account.
    #[test]
    fn a_record_of_300_legs_is_lost_to_the_feed_and_not_to_the_run() {
        use risex_feed::{Mirror, ReadError};
        use risex_state::position::MarginMode;
        use risex_views::{Leg, RiskRecord};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("updates.ring");
        let mut feed = Feed::create(&path, 1 << 20).unwrap();
        let mut mirror = Mirror::open(&path, true).unwrap();
        let (queue, _taken) = sync_channel(4);
        let mut runners = vec![Runner::Direct(Box::new(Direct {
            shard: Shard::new(),
            outbox: Outbox::new(0, queue, Arc::new(Live::default())),
            changes: Vec::new(),
        }))];
        let mut report = MonitorReport::default();
        let at = At { block: 1, tx: 1 };
        let mut fan = Fanout::new(&mut runners, &mut report, Some(&mut feed), at, None);
        let record = RiskRecord {
            user: 9,
            address: Default::default(),
            active: true,
            stored: None,
            legs: vec![
                Leg {
                    market: 1,
                    margin_mode: MarginMode::Cross,
                    input: Err(risex_views::Unknown::NoBook),
                };
                300
            ],
        };
        fan.send(Some(0), Update::Record(record));
        fan.send(None, Update::Commit);
        assert_eq!((feed.frames, feed.lost), (2, 1));
        assert_eq!(report.records, 1, "the run routed it all the same");
        assert!(matches!(mirror.step(), Err(ReadError::Lost)));
        assert!(
            matches!(mirror.step(), Err(ReadError::Lost)),
            "and stays stopped"
        );
    }
}
