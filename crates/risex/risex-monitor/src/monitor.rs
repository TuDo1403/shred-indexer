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
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, TrySendError, channel, sync_channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use risex_state::state::State;
use risex_views::{At, Change, Publisher, Shard, Update, Verdict};

use rise_engine::trust::{Told, Trust};
use serde::Serialize;

use rise_engine::latency::{Histogram, Summary};

mod consumer;
mod feed;
mod runner;

pub use consumer::ConsumerReport;
use consumer::consume;
use feed::Feed;
use runner::{Direct, Fanout, Outbox, Runner, ToShard, Worker, work};

/// How the monitor runs.
#[derive(Debug, Clone)]
pub struct MonitorOptions {
    /// How many shards the accounts are split into. One is called directly, more are threads.
    pub shards: usize,
    /// Whether a shard re-checks only the accounts a mark move can have changed (the wake filter) and not every holder
    /// of the market that moved (the exact recheck). The units are the same.
    pub wake: bool,
    /// How many messages the consumer's queue holds before a shard drops one.
    pub queue: usize,
    /// How many updates a shard thread's queue holds before the loop drops one and marks it behind.
    pub shard_queue: usize,
    /// Where the consumer writes the changes, one JSON line each.
    pub out: Option<PathBuf>,
    /// How many transactions are noted before the publisher folds the accounts they touched, once each. One
    /// folds after every transaction. The loop also flushes when no more transactions are ready, before a seal,
    /// before a rollback and before the block's time moves, so that a batch is never longer than that.
    pub batch: usize,
    /// A test holds this lock to keep the consumer from taking messages, so that its queue fills.
    pub hold: Option<Arc<Mutex<()>>>,
    /// A test holds this lock to keep shard threads from taking updates, so that their queues fill: the one
    /// shard it is for, or every shard when that is `None`.
    pub shard_hold: Option<(Arc<Mutex<()>>, Option<usize>)>,
    /// The feed: the path of the ring file and its size in bytes. Every update the publisher emits is also
    /// written there, once, for readers in other processes (`risex-feed`). `None`: no ring, and nothing is paid
    /// for one but a branch per update.
    pub feed: Option<(PathBuf, u64)>,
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
    /// Shard threads that ended while the run went on: their verdicts stopped.
    pub shards_dead: u64,
    /// The consumer's thread ended while the run went on: nobody took the verdicts.
    pub consumer_gone: bool,
    /// Shard and consumer threads that panicked.
    pub panicked: u64,
    /// Times the state became suspect (a reducer error on the pending side).
    pub suspect_periods: u64,
    /// Units that are not healthy now.
    pub units_now: u64,
    /// The most users one transaction touched, repeats included.
    pub max_touched_users: u64,
    /// What the consumer took: messages, changes, and full sets.
    pub consumed: ConsumerReport,
    /// The batch size the run was given.
    pub batch: u64,
    /// Times the noted transactions were published.
    pub flushes: u64,
    /// The most transactions one flush published.
    pub max_batch: u64,
    /// From a transaction being noted to its flush: what a batch delays a verdict by.
    pub batch_delay: Summary,
    /// What one call of the loop into the monitor cost: noting a transaction, with the flush it caused when it
    /// did, or a flush of its own (a direct shard's check included).
    pub detect: Summary,
    /// From the arrival of a shred to the end of detecting its transaction: with shards on threads it ends at
    /// the publisher, when the updates are queued and not yet checked.
    pub shred_to_detected: Summary,
    /// The loop's time in one flush of the publisher with the hand-over to the shards, a direct shard's check
    /// not included.
    pub publish: Summary,
    /// One shard's time to commit and deliver, for each commit that had updates: a shard a flush gave nothing
    /// is not counted.
    pub check: Summary,
    /// From the arrival of a shred to the end of the last check of its flush, one per flush that carried a
    /// shred: the end to end time. Only the shards the flush gave updates are waited for. Not taken for a
    /// shard that is rebuilt.
    pub shred_to_verdict: Summary,
    /// Legs whose contribution the shards computed, over all shards.
    pub leg_computes: u64,
    /// Market rows the publisher compared with the last published, at flushes.
    pub market_rows_compared: u64,
    /// Frames written to the feed, and their words: absent from the report when there is no feed.
    #[serde(skip_serializing_if = "is_zero")]
    pub feed_frames: u64,
    /// See [`MonitorReport::feed_frames`].
    #[serde(skip_serializing_if = "is_zero")]
    pub feed_words: u64,
    /// Updates the feed could not carry (a record of more legs than a frame takes): readers stop at the marker
    /// that took their place. See [`MonitorReport::feed_frames`] for when it is absent.
    #[serde(skip_serializing_if = "is_zero")]
    pub feed_lost: u64,
}

const fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl MonitorReport {
    /// Whether every verdict reached the consumer's output: no shard or consumer thread ended early and no
    /// write failed. Dropped messages are not here: they are made up by a full set.
    pub const fn healthy(&self) -> bool {
        self.shards_dead == 0
            && !self.consumer_gone
            && self.panicked == 0
            && self.consumed.write_errors == 0
    }
}

/// The monitor's counters that the status line reads while the run goes on: the shards and the consumer
/// count into these as well as into their own reports.
#[derive(Debug, Default)]
pub struct Live {
    /// Messages dropped because the consumer's queue was full.
    pub queue_overflows: AtomicU64,
    /// Updates dropped because a shard's queue was full.
    pub shard_overflows: AtomicU64,
    /// Times a shard that had fallen behind was rebuilt.
    pub shard_resets: AtomicU64,
    /// Times the state became suspect.
    pub suspect_periods: AtomicU64,
    /// Whether the monitor has a feed, which the status line then reports.
    pub feed: bool,
    /// Frames and words written to the feed, and updates it lost.
    pub feed_frames: AtomicU64,
    /// See [`Live::feed_frames`].
    pub feed_words: AtomicU64,
    /// See [`Live::feed_frames`].
    pub feed_lost: AtomicU64,
}

impl std::fmt::Display for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        write!(
            f,
            "queue_overflows={} shard_overflows={} shard_resets={} suspect_periods={}",
            load(&self.queue_overflows),
            load(&self.shard_overflows),
            load(&self.shard_resets),
            load(&self.suspect_periods),
        )?;
        if self.feed {
            write!(
                f,
                " feed_frames={} feed_words={} feed_lost={}",
                load(&self.feed_frames),
                load(&self.feed_words),
                load(&self.feed_lost),
            )?;
        }
        Ok(())
    }
}

/// The least and the most time between two attempts to rebuild a shard that fell behind.
const RETRY_MIN: Duration = Duration::from_millis(50);
const RETRY_MAX: Duration = Duration::from_secs(2);

/// The monitor: owned by the follow loop.
#[derive(Debug)]
pub struct Monitor {
    publisher: Publisher,
    runners: Vec<Runner>,
    /// The ring every emission of the publisher is also written to, when one was asked for.
    feed: Option<Feed>,
    queue: SyncSender<Message>,
    consumer: Option<JoinHandle<ConsumerReport>>,
    /// What the consumer may believe of the pending state: the doubt a reducer error not yet confirmed by a
    /// seal or put right by a rollback leaves, and what a cause the run went on past condemns it to.
    trust: Trust,
    report: MonitorReport,
    live: Arc<Live>,
    max_touched: usize,
    detect: Histogram,
    shred_to_detected: Histogram,
    publish: Histogram,
    batch: usize,
    /// The transactions noted since the last flush: when each was noted and when its shred arrived.
    noted: Vec<(Instant, Option<Instant>)>,
    /// The last transaction noted: where the changes of its batch are said to come from.
    last_at: At,
    batch_delay: Histogram,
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
        // Before any thread starts: a ring that cannot be made is an error at start, and after it nothing the
        // ring does can fail the run.
        let feed = options
            .feed
            .as_ref()
            .map(|(path, size)| Feed::create(path, *size))
            .transpose()?;
        let live = Arc::new(Live {
            feed: feed.is_some(),
            ..Live::default()
        });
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
            let outbox = Outbox::new(shard, queue.clone(), Arc::clone(&live));
            runners.push(if options.shards == 1 {
                Runner::Direct(Box::new(Direct {
                    shard: Shard::with_wake(options.wake),
                    outbox,
                    changes: Vec::new(),
                }))
            } else {
                let (to, rx) = sync_channel(options.shard_queue);
                let hold = options
                    .shard_hold
                    .as_ref()
                    .filter(|(_, only)| only.is_none_or(|only| only == shard))
                    .map(|(lock, _)| Arc::clone(lock));
                let wake = options.wake;
                let handle = std::thread::Builder::new()
                    .name(format!("monitor-shard-{shard}"))
                    .spawn(move || work(&rx, outbox, wake, hold.as_deref()))?;
                Runner::Thread(Worker {
                    to,
                    handle,
                    behind: false,
                    dead: false,
                    retry_at: Instant::now(),
                    delay: RETRY_MIN,
                })
            });
        }
        let mut monitor = Self {
            publisher: Publisher::new(options.shards),
            runners,
            feed,
            queue,
            consumer: Some(consumer),
            trust: Trust::default(),
            report: MonitorReport::default(),
            live,
            max_touched: 0,
            detect: Histogram::default(),
            shred_to_detected: Histogram::default(),
            publish: Histogram::default(),
            batch: options.batch.max(1),
            noted: Vec::new(),
            last_at: At { block: 0, tx: 0 },
            batch_delay: Histogram::default(),
        };
        monitor.report.batch = monitor.batch as u64;
        monitor.publish_start(state);
        Ok(monitor)
    }

    /// Turns reporting on in `state` and publishes everything: into the ring, once each, and to the shards as one
    /// batch each.
    fn publish_start(&mut self, state: &mut State) {
        state.report_touched(true);
        let at = At { block: 0, tx: 0 };
        // The start is one batch per shard: what it finds is the state of the market, not changes.
        let shards = self.runners.len();
        let mut batches: Vec<Vec<Update>> = vec![Vec::new(); shards];
        self.publisher.start(state, &mut |to, update| {
            // Each emission once into the ring, before it is routed.
            if let Some(feed) = &mut self.feed {
                feed.write(&update, at);
            }
            match to {
                Some(shard) => batches[shard % shards].push(update),
                None => batches
                    .iter_mut()
                    .for_each(|batch| batch.push(update.clone())),
            }
        });
        self.sync_feed();
        for (runner, updates) in self.runners.iter_mut().zip(batches) {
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
    }

    /// After one pending transaction, published at once: [`Monitor::note_tx`] and [`Monitor::flush`].
    pub fn after_tx(&mut self, state: &mut State, errors: bool, at: At, received: Option<Instant>) {
        self.note_tx(state, errors, at, received);
        self.flush(state);
    }

    /// Before a pending transaction of `block` is applied: the transactions noted so far that are of another
    /// block are published now, from the state as it is, which the new block's time has not reached. A batch
    /// is never of two blocks. A block above the last the feed's index holds is recorded there.
    pub fn before_tx(&mut self, state: &State, block: u64) {
        if !self.noted.is_empty() && self.last_at.block != block {
            self.flush(state);
        }
        // After that flush, so that the entry's place is after every frame of the blocks before it, and the
        // doubt is the one those frames left. Seal, time-moved, settled and rollback frames never come here.
        if let Some(feed) = &mut self.feed {
            feed.block_starts(block, self.trust.suspect());
        }
    }

    /// After one pending transaction: notes what it touched. When this makes `batch` transactions, they are
    /// published. `errors`: the transaction had a reducer error. `received`: when the shred that carried it
    /// arrived.
    pub fn note_tx(&mut self, state: &mut State, errors: bool, at: At, received: Option<Instant>) {
        let began = Instant::now();
        if errors {
            self.trust.failed(at);
        }
        self.publisher.note_tx(state, errors, at);
        self.max_touched = self.max_touched.max(self.publisher.last_touched());
        self.last_at = at;
        self.noted.push((began, received));
        if self.noted.len() >= self.batch {
            self.publish_noted(state);
        }
        self.detect.record(began.elapsed());
    }

    /// Publishes what was noted since the last flush, once for each account touched. The loop calls it when
    /// no more transactions are ready, before a seal, before a rollback and before the block's time moves.
    pub fn flush(&mut self, state: &State) {
        if self.noted.is_empty() {
            return;
        }
        let began = Instant::now();
        self.publish_noted(state);
        self.detect.record(began.elapsed());
    }

    /// How many transactions are noted and not published.
    pub const fn pending_notes(&self) -> usize {
        self.noted.len()
    }

    fn publish_noted(&mut self, state: &State) {
        let at = self.last_at;
        // The oldest shred of the batch: the latency a message reports is the longest of its batch.
        let received = self.noted.iter().find_map(|&(_, received)| received);
        self.report.max_batch = self.report.max_batch.max(self.noted.len() as u64);
        self.report.flushes += 1;
        let Self {
            publisher,
            runners,
            report,
            feed,
            ..
        } = self;
        let mut fan = Fanout::new(runners, report, feed.as_mut(), at, received);
        let began = Instant::now();
        publisher.flush(state, &mut |to, update| fan.send(to, update));
        let took = began.elapsed().saturating_sub(fan.checked);
        self.publish.record(took);
        for (noted, received) in self.noted.drain(..) {
            self.batch_delay.record(noted.elapsed());
            if let Some(received) = received {
                self.shred_to_detected.record(received.elapsed());
            }
        }
        self.recover(state, at, self.trust.suspect());
    }

    /// The pending state's time moved at a seal.
    pub fn time_moved(&mut self, state: &State, at: At) {
        // A seal of a block above every one the index holds is a block pending saw no transaction of: its time
        // move below is newer than the sealed state of the block before, so the cut goes before it. A seal
        // behind a newer entry (pending is ahead) makes none.
        if let Some(feed) = &mut self.feed {
            feed.block_starts(at.block, self.trust.suspect());
        }
        let Self {
            publisher,
            runners,
            report,
            feed,
            ..
        } = self;
        let mut fan = Fanout::new(runners, report, feed.as_mut(), at, None);
        publisher.time_moved(state, &mut |to, update| fan.send(to, update));
        self.recover(state, at, self.trust.suspect());
    }

    /// Block `block` sealed, and pending agreed with it: what pending did before it is confirmed.
    pub fn sealed(&mut self, block: u64) {
        self.sealed_through(block, block);
    }

    /// Block `block` sealed and pending agreed with it, when the sealed side's own checks have come as far as
    /// `cleared`: a doubt is over only once they passed the block it began at.
    pub fn sealed_through(&mut self, block: u64, cleared: u64) {
        self.publisher.sealed(block);
        if self.trust.sealed_through(cleared) == Told::Settled {
            let at = At { block, tx: 0 };
            let Self {
                publisher,
                runners,
                report,
                feed,
                ..
            } = self;
            let mut fan = Fanout::new(runners, report, feed.as_mut(), at, None);
            publisher.settled(&mut |to, update| fan.send(to, update));
        }
    }

    /// The run ended on a cause at `at` that the state's own errors did not announce: the state is suspect from
    /// there for good. Nothing is done when it already is.
    pub fn stopped(&mut self, at: At) {
        let told = self.trust.stopped(at);
        self.tell(told);
    }

    /// The run goes on past a cause at `at`: the state is suspect from there for good, whatever the sealed
    /// side's checks come to, and again after every rollback. Only the first cause counts.
    pub fn condemned(&mut self, at: At) {
        let told = self.trust.condemned(at);
        self.tell(told);
    }

    /// The sealed side ended before it answered a rollback: pending's state is a stand-in, and nothing is
    /// published from it ([`Monitor::may_publish`]).
    pub fn rollback_lost(&mut self) {
        self.trust.rolled_back(false);
    }

    /// Whether anything may be published from pending's state: false after [`Monitor::rollback_lost`].
    pub const fn may_publish(&self) -> bool {
        self.trust.may_publish()
    }

    /// Tells the shards of a doubt that began.
    fn tell(&mut self, told: Told) {
        let Told::Suspect(at) = told else {
            return;
        };
        let Self {
            publisher,
            runners,
            report,
            feed,
            ..
        } = self;
        let mut fan = Fanout::new(runners, report, feed.as_mut(), at, None);
        publisher.suspect(at, &mut |to, update| fan.send(to, update));
    }

    /// Pending was replaced by the sealed state.
    pub fn rolled_back(&mut self, state: &State, at: At) {
        let told = self.trust.rolled_back(true);
        let Self {
            publisher,
            runners,
            report,
            feed,
            ..
        } = self;
        let mut fan = Fanout::new(runners, report, feed.as_mut(), at, None);
        publisher.rolled_back(state, &mut |to, update| fan.send(to, update));
        // The publisher took what was noted and not published into the republish.
        self.noted.clear();
        self.report.rollbacks_republished += 1;
        // A shard rebuilt here is sent the state without the doubt a condemned run has again, which is told
        // after it to every shard, as it was before `Trust`.
        self.recover(state, at, None);
        self.tell(told);
    }

    /// A shard thread that fell behind and has room again is reset and sent its accounts again, as one batch.
    /// A shard that still has no room is tried again later, after a longer wait each time: the rebuild costs
    /// the loop a record per account of the shard.
    fn recover(&mut self, state: &State, at: At, suspect: Option<At>) {
        self.live
            .shard_overflows
            .store(self.report.shard_overflows, Ordering::Relaxed);
        self.sync_feed();
        for shard in 0..self.runners.len() {
            let Runner::Thread(worker) = &mut self.runners[shard] else {
                continue;
            };
            if worker.dead || !worker.behind || Instant::now() < worker.retry_at {
                continue;
            }
            match worker.to.try_send(ToShard::Apply(Update::Reset)) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    worker.retry_at = Instant::now() + worker.delay;
                    worker.delay = (worker.delay * 2).min(RETRY_MAX);
                    continue;
                }
                // The thread is gone: no rebuild helps.
                Err(TrySendError::Disconnected(_)) => {
                    worker.dead = true;
                    self.report.shards_dead += 1;
                    continue;
                }
            }
            let mut updates = Vec::new();
            self.publisher
                .republish(state, shard, suspect, &mut |_, update| updates.push(update));
            let Runner::Thread(worker) = &mut self.runners[shard] else {
                continue;
            };
            if worker.to.try_send(ToShard::Batch { at, updates }).is_ok() {
                worker.behind = false;
                worker.delay = RETRY_MIN;
                self.report.shard_resets += 1;
                self.live.shard_resets.fetch_add(1, Ordering::Relaxed);
            } else {
                worker.retry_at = Instant::now() + worker.delay;
                worker.delay = (worker.delay * 2).min(RETRY_MAX);
            }
        }
    }

    /// Copies the feed's counts to what the status line reads: three stores at the end of a publish, not an atomic
    /// per frame. The first update the feed could not carry is logged, once.
    fn sync_feed(&self) {
        let Some(feed) = &self.feed else {
            return;
        };
        let live = &self.live;
        if feed.lost > 0 && live.feed_lost.load(Ordering::Relaxed) == 0 {
            tracing::error!(
                "the feed could not carry an update (a record of more legs than a frame takes): \
                 readers stop at the marker; the run goes on"
            );
        }
        live.feed_frames.store(feed.frames, Ordering::Relaxed);
        live.feed_words.store(feed.words(), Ordering::Relaxed);
        live.feed_lost.store(feed.lost, Ordering::Relaxed);
    }

    /// The run id of the feed's ring, when there is one: what a full set written for it must carry.
    pub fn feed_run(&self) -> Option<u64> {
        self.feed.as_ref().map(Feed::run)
    }

    /// The counters the status line reads while the run goes on.
    pub fn live(&self) -> Arc<Live> {
        Arc::clone(&self.live)
    }

    /// The first shard whose thread ended, if one did: its verdicts stopped, and nothing brings them back.
    pub fn dead(&self) -> Option<usize> {
        if self.report.shards_dead == 0 {
            return None;
        }
        self.runners
            .iter()
            .position(|runner| matches!(runner, Runner::Thread(worker) if worker.dead))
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
        report.batch_delay = self.batch_delay.summary();
        report.shred_to_detected = self.shred_to_detected.summary();
        report.publish = self.publish.summary();
        report.market_rows_compared = self.publisher.rows_compared();
        if let Some(feed) = &self.feed {
            (report.feed_frames, report.feed_words, report.feed_lost) =
                (feed.frames, feed.words(), feed.lost);
        }
        let mut check = Histogram::default();
        let mut outboxes = Vec::new();
        for runner in std::mem::take(&mut self.runners) {
            match runner {
                Runner::Direct(mut direct) => {
                    direct.outbox.finish(&direct.shard);
                    report.rechecks += direct.shard.rechecks();
                    report.leg_computes += direct.shard.leg_computes();
                    report.units_now += direct.shard.units().len() as u64;
                    outboxes.push(direct.outbox);
                }
                Runner::Thread(worker) => {
                    // The sender goes first: the thread ends when its queue is empty and closed.
                    drop(worker.to);
                    if let Ok(end) = worker.handle.join() {
                        report.rechecks += end.rechecks;
                        report.leg_computes += end.leg_computes;
                        report.units_now += end.units.len() as u64;
                        outboxes.push(end.outbox);
                    } else {
                        report.panicked += 1;
                    }
                }
            }
        }
        for outbox in &outboxes {
            check.merge(&outbox.check);
            report.messages += outbox.messages;
            report.queue_overflows += outbox.overflows;
            report.changes += outbox.changes;
            report.consumer_gone |= outbox.consumer_gone;
        }
        report.check = check.summary();
        report.shred_to_verdict = runner::verdicts(&outboxes).summary();
        report.suspect_periods = outboxes.first().map_or(0, |outbox| outbox.suspect_periods);
        drop(outboxes);
        let consumer = self.consumer.take();
        drop(self.queue);
        if let Some(consumer) = consumer {
            report.consumed = consumer.join().unwrap_or_else(|_| {
                report.panicked += 1;
                ConsumerReport::default()
            });
        }
        report
    }
}
