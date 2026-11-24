//! How a plugin's workers run: each one a direct call on the pending thread, or a thread of its own behind a
//! bounded queue, and what the host does when a queue is full.
//!
//! A queue that is full drops the frame and marks the worker behind; when it has room again the worker is
//! reset and sent its keys again from the state, so that what it reports afterwards equals a fresh start. The
//! worker's state is [`Health`], moved only by [`Health::on`].

use std::{
    any::Any,
    marker::PhantomData,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::Ordering,
        mpsc::{SyncSender, TrySendError, channel, sync_channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use rise_plugin::{At, Dapp, Effects, Frame, Keys, Plugin, Route, TxView, Worker};

use super::{
    Cx, Hosted, Step, Tap, Totals,
    outbox::{Outbox, Rows, consume},
};
use crate::{latency::Histogram, live::Live};

/// The least and the most time between two attempts to rebuild a worker that fell behind.
const RETRY_MIN: Duration = Duration::from_millis(50);
const RETRY_MAX: Duration = Duration::from_secs(2);

/// What the pending thread knows of one worker thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Health {
    /// Takes frames.
    Live,
    /// A frame was dropped: stale until reset and sent its keys again, which is not tried before `retry_at`;
    /// `delay` is how long the next failure waits, growing to a limit.
    Behind { retry_at: Instant, delay: Duration },
    /// The reset went in and the batch of its keys is next.
    Resetting { delay: Duration },
    /// The thread ended (it panicked): its queue is closed, and no rebuild helps.
    Dead,
}

/// What happens to a worker's queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Event {
    /// A frame did not fit the queue, at this time.
    Dropped(Instant),
    /// The queue is closed.
    Gone,
    /// The reset went in.
    ResetSent,
    /// The reset, or the batch after it, did not fit, at this time.
    Refused(Instant),
    /// The batch went in.
    Rebuilt,
}

impl Health {
    /// The one transition function. An event that does not apply to the state changes nothing.
    pub(super) fn on(self, event: Event) -> Self {
        let wait = |delay: Duration, now: Instant| Self::Behind {
            retry_at: now + delay,
            delay: (delay * 2).min(RETRY_MAX),
        };
        match (self, event) {
            (Self::Dead, _) | (_, Event::Gone) => Self::Dead,
            (Self::Live, Event::Dropped(now)) => Self::Behind {
                retry_at: now,
                delay: RETRY_MIN,
            },
            (Self::Behind { delay, .. }, Event::ResetSent) => Self::Resetting { delay },
            (Self::Behind { delay, .. } | Self::Resetting { delay }, Event::Refused(now)) => {
                wait(delay, now)
            }
            (Self::Resetting { .. }, Event::Rebuilt) => Self::Live,
            (state, _) => state,
        }
    }

    /// Whether a rebuild is to be tried now.
    fn due(self, now: Instant) -> bool {
        matches!(self, Self::Behind { retry_at, .. } if now >= retry_at)
    }
}

/// What a worker thread is told.
enum ToWorker<W: Worker> {
    Frame(Frame<W::Record>),
    /// The end of one flush's frames, with when the shred it carries arrived.
    Commit {
        at: At,
        received: Option<Instant>,
        suspect: Option<At>,
    },
    /// A whole publish in one message, so that it fits any queue: applied in order, after which the worker
    /// tells the consumer what it holds as a full set (what a start or a rebuild finds is a state, not
    /// changes).
    Batch {
        at: At,
        suspect: Option<At>,
        frames: Vec<Frame<W::Record>>,
    },
    /// Something to read off the worker, on its thread.
    Probe(Box<dyn FnOnce(&W) + Send>),
}

/// A worker called directly on the pending thread.
struct Direct<W: Worker> {
    worker: W,
    fx: Effects<W::Output>,
    outbox: Outbox<W::Output>,
}

/// A worker on its own thread.
struct Remote<W: Worker> {
    to: SyncSender<ToWorker<W>>,
    handle: JoinHandle<Ended<W>>,
    health: Health,
}

/// What a worker thread ends with.
struct Ended<W: Worker> {
    worker: W,
    outbox: Outbox<W::Output>,
}

enum Runner<W: Worker> {
    Direct(Box<Direct<W>>),
    Thread(Remote<W>),
}

/// The worker thread: takes what it is told until its queue is empty and closed.
fn work<W: Worker>(
    rx: &std::sync::mpsc::Receiver<ToWorker<W>>,
    mut worker: W,
    mut outbox: Outbox<W::Output>,
    hold: Option<&Mutex<()>>,
) -> Ended<W> {
    let mut fx = Effects::default();
    while let Ok(message) = rx.recv() {
        // Held by a test while it wants the queue to fill.
        // A lock a test poisoned panics this thread.
        drop(hold.map(|lock| lock.lock().expect("a test poisoned the worker's hold")));
        match message {
            ToWorker::Frame(frame) => {
                outbox.touched = true;
                worker.on(frame, &mut fx);
            }
            ToWorker::Commit {
                at,
                received,
                suspect,
            } => {
                outbox.commit(&mut worker, &mut fx, at, received, suspect);
            }
            ToWorker::Batch {
                at,
                suspect,
                frames,
            } => {
                for frame in frames {
                    worker.on(frame, &mut fx);
                }
                outbox.touched = false;
                outbox.full(&worker, &mut fx, at, suspect);
            }
            ToWorker::Probe(read) => read(&worker),
        }
    }
    outbox.finish(&worker, &mut fx);
    Ended { worker, outbox }
}

/// How one plugin's workers and consumer are set up.
#[derive(Debug, Clone)]
pub struct SlotOptions {
    /// How many workers the keys are split between. One is called directly, more are threads.
    pub workers: usize,
    /// How many messages the consumer's queue holds before a worker drops one.
    pub queue: usize,
    /// How many frames a worker thread's queue holds before the loop drops one and marks it behind.
    pub worker_queue: usize,
    /// Where the consumer writes the rows, one JSON line each.
    pub out: Option<PathBuf>,
    /// A test holds this lock to keep the consumer from taking messages, so that its queue fills.
    pub hold: Option<Arc<Mutex<()>>>,
    /// A test holds this lock to keep worker threads from taking frames, so that their queues fill: the one
    /// worker it is for, or every worker when that is `None`.
    pub worker_hold: Option<(Arc<Mutex<()>>, Option<usize>)>,
}

/// Counts that are the host's, not the plugin's.
#[derive(Debug, Default)]
struct Counts {
    shard_overflows: u64,
    shard_resets: u64,
    shards_dead: u64,
}

/// What a plugin's figures are made of, after its workers ended: the plugin and its workers.
pub type FiguresOf<D, P> = fn(&P, &[<P as Plugin<D>>::Worker]) -> serde_json::Value;

type Out<D, P> = <<P as Plugin<D>>::Worker as Worker>::Output;

/// A plugin as the host runs it: [`Hosted`] over any `P: Plugin<D>`.
#[allow(
    missing_debug_implementations,
    reason = "it holds the plugin and its workers, which need not be Debug"
)]
pub struct Slot<D: Dapp, P: Plugin<D>>
where
    P::Record: Clone,
{
    plugin: P,
    options: SlotOptions,
    tap: Option<Box<dyn Tap<P::Record>>>,
    figures: Option<FiguresOf<D, P>>,
    live: Arc<Live>,
    workers: Vec<Runner<P::Worker>>,
    queue: Option<SyncSender<Rows<Out<D, P>>>>,
    consumer: Option<JoinHandle<super::ConsumerReport>>,
    /// What `extract` left, reused.
    out: Vec<P::Record>,
    extract: Histogram,
    publish: Histogram,
    counts: Counts,
    dapp: PhantomData<fn(&D)>,
}

impl<D: Dapp, P: Plugin<D>> Slot<D, P>
where
    P::Record: Clone,
{
    /// A plugin that is run as `options` say. Nothing starts until the host starts.
    pub fn new(plugin: P, options: SlotOptions) -> Self {
        Self {
            plugin,
            options,
            tap: None,
            figures: None,
            live: Arc::new(Live::default()),
            workers: Vec::new(),
            queue: None,
            consumer: None,
            out: Vec::new(),
            extract: Histogram::default(),
            publish: Histogram::default(),
            counts: Counts::default(),
            dapp: PhantomData,
        }
    }

    /// The same, with a sink that sees every frame once, on the pending thread.
    #[must_use]
    pub fn with_tap(mut self, tap: Box<dyn Tap<P::Record>>) -> Self {
        self.tap = Some(tap);
        self
    }

    /// The same, with what the run's report says of the plugin, read at the end of the run.
    #[must_use]
    pub fn with_figures(mut self, figures: FiguresOf<D, P>) -> Self {
        self.figures = Some(figures);
        self
    }

    /// Reads something off each worker, on its thread, in order of worker; waits for the threads to take what
    /// the loop has sent them.
    pub fn probe<T: Send + 'static>(
        &mut self,
        read: impl Fn(&P::Worker) -> T + Send + Sync + 'static,
    ) -> Vec<T> {
        let read = Arc::new(read);
        let mut found = Vec::new();
        for runner in &self.workers {
            match runner {
                Runner::Direct(direct) => found.push(read(&direct.worker)),
                Runner::Thread(remote) => {
                    let (reply, wait) = channel();
                    let read = Arc::clone(&read);
                    let asked = remote
                        .to
                        .send(ToWorker::Probe(Box::new(move |worker| {
                            let _ = reply.send(read(worker));
                        })))
                        .is_ok();
                    if asked && let Ok(value) = wait.recv() {
                        found.push(value);
                    }
                }
            }
        }
        found
    }

    /// One frame for every worker, or for the one that owns its key. The tap sees it once, before it is routed.
    fn emit(&mut self, frame: Frame<P::Record>, cx: Cx, checked: &mut Duration) {
        if let Some(tap) = &mut self.tap {
            tap.frame(&frame);
        }
        let workers = self.workers.len();
        match route_of::<D, P>(&frame) {
            Route::To(key) => {
                let at = Keys::worker_of(key, workers as u64, 1) as usize;
                self.send_to(at, frame, cx, checked);
            }
            Route::All => {
                for at in 1..workers {
                    self.send_to(at, frame.clone(), cx, checked);
                }
                self.send_to(0, frame, cx, checked);
            }
        }
    }

    fn send_to(&mut self, at: usize, frame: Frame<P::Record>, cx: Cx, checked: &mut Duration) {
        match &mut self.workers[at] {
            Runner::Direct(direct) => {
                let Direct { worker, fx, outbox } = &mut **direct;
                if let Frame::Commit(call) = frame {
                    *checked += outbox.commit(worker, fx, call, cx.received, cx.suspect);
                } else {
                    outbox.touched = true;
                    worker.on(frame, fx);
                }
            }
            Runner::Thread(remote) => {
                if remote.health == Health::Dead {
                    return;
                }
                if remote.health != Health::Live {
                    self.drop_one();
                    return;
                }
                let message = match frame {
                    Frame::Commit(at) => ToWorker::Commit {
                        at,
                        received: cx.received,
                        suspect: cx.suspect,
                    },
                    frame => ToWorker::Frame(frame),
                };
                match remote.to.try_send(message) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        remote.health = remote.health.on(Event::Dropped(Instant::now()));
                        self.drop_one();
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        remote.health = remote.health.on(Event::Gone);
                        self.counts.shards_dead += 1;
                    }
                }
            }
        }
    }

    fn drop_one(&mut self) {
        self.counts.shard_overflows += 1;
        self.live.shard_overflows.fetch_add(1, Ordering::Relaxed);
    }
}

fn route_of<D: Dapp, P: Plugin<D>>(frame: &Frame<P::Record>) -> Route {
    match frame {
        Frame::Record(record) => P::route(record),
        _ => Route::All,
    }
}

impl<D: Dapp, P: Plugin<D>> Hosted<D> for Slot<D, P>
where
    P::Record: Clone,
{
    fn critical(&self) -> bool {
        P::CRITICAL
    }

    fn feed(&self) -> Option<(PathBuf, u64)> {
        let (path, run) = self.tap.as_ref()?.file()?;
        Some((path.to_path_buf(), run))
    }

    fn start(&mut self, state: &D::State, live: &Arc<Live>) -> eyre::Result<()> {
        let options = self.options.clone();
        eyre::ensure!(options.workers > 0, "{} needs at least one worker", P::NAME);
        eyre::ensure!(options.queue > 0, "{}'s queue must hold a message", P::NAME);
        eyre::ensure!(
            options.worker_queue > 0,
            "a worker's queue must hold a frame"
        );
        self.live = Arc::clone(live);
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
        self.consumer = Some(
            std::thread::Builder::new()
                .name(format!("{}-consumer", P::NAME))
                .spawn(move || consume(&taken, out, hold.as_deref()))?,
        );
        for index in 0..options.workers {
            let outbox = Outbox::new(index, queue.clone(), Arc::clone(live));
            let worker = self.plugin.worker();
            self.workers.push(if options.workers == 1 {
                Runner::Direct(Box::new(Direct {
                    worker,
                    fx: Effects::default(),
                    outbox,
                }))
            } else {
                let (to, rx) = sync_channel(options.worker_queue);
                let hold = options
                    .worker_hold
                    .as_ref()
                    .filter(|(_, only)| only.is_none_or(|only| only == index))
                    .map(|(lock, _)| Arc::clone(lock));
                let handle = std::thread::Builder::new()
                    .name(format!("{}-worker-{index}", P::NAME))
                    .spawn(move || work(&rx, worker, outbox, hold.as_deref()))?;
                Runner::Thread(Remote {
                    to,
                    handle,
                    health: Health::Live,
                })
            });
        }
        self.queue = Some(queue);
        // The start is one batch per worker: what it finds is the state, not changes. Each frame once into the
        // tap, before it is routed.
        let at = At { block: 0, tx: 0 };
        let workers = self.workers.len();
        let mut batches: Vec<Vec<Frame<P::Record>>> = (0..workers).map(|_| Vec::new()).collect();
        let mut records = Vec::new();
        self.plugin.full(state, &Keys::all(), &mut records);
        let frames = std::iter::once(Frame::Reset)
            .chain(records.into_iter().map(Frame::Record))
            .chain(std::iter::once(Frame::Commit(at)));
        for frame in frames {
            if let Some(tap) = &mut self.tap {
                tap.frame(&frame);
            }
            match route_of::<D, P>(&frame) {
                Route::To(key) => {
                    batches[Keys::worker_of(key, workers as u64, 1) as usize].push(frame);
                }
                Route::All => {
                    for batch in &mut batches[1..] {
                        batch.push(frame.clone());
                    }
                    batches[0].push(frame);
                }
            }
        }
        for (runner, frames) in self.workers.iter_mut().zip(batches) {
            match runner {
                Runner::Direct(direct) => {
                    let Direct { worker, fx, outbox } = &mut **direct;
                    for frame in frames {
                        worker.on(frame, fx);
                    }
                    outbox.full(worker, fx, at, None);
                }
                Runner::Thread(remote) => {
                    let batch = ToWorker::Batch {
                        at,
                        suspect: None,
                        frames,
                    };
                    if remote.to.try_send(batch).is_err() {
                        remote.health = remote.health.on(Event::Dropped(Instant::now()));
                    }
                }
            }
        }
        Ok(())
    }

    fn note(&mut self, tx: &TxView<'_, D>) {
        self.plugin.note(tx);
    }

    fn publish(&mut self, state: &D::State, step: Step, cx: Cx) {
        if matches!(step, Step::Time { .. }) && !P::WANTS_TIME {
            return;
        }
        let began = Instant::now();
        let mut checked = Duration::ZERO;
        let mut records = std::mem::take(&mut self.out);
        records.clear();
        match step {
            Step::Flush { .. } => self.plugin.extract(state, &mut records),
            // No `Frame::Time` goes to the workers yet: none takes one.
            Step::Time { block, ts } => {
                self.plugin.time(block, ts);
                self.plugin.extract(state, &mut records);
            }
            Step::RolledBack => self.plugin.rolled_back(state, &mut records),
            Step::Doubt | Step::Settled => {}
        }
        if matches!(
            step,
            Step::Flush { .. } | Step::Time { .. } | Step::RolledBack
        ) {
            self.extract.record(began.elapsed());
        }
        match step {
            Step::Flush { failed: Some(at) } => self.emit(Frame::Suspect(at), cx, &mut checked),
            Step::Doubt => self.emit(Frame::Suspect(cx.at), cx, &mut checked),
            _ => {}
        }
        for record in records.drain(..) {
            self.emit(Frame::Record(record), cx, &mut checked);
        }
        if matches!(step, Step::RolledBack | Step::Settled) {
            self.emit(Frame::Settled, cx, &mut checked);
        }
        self.emit(Frame::Commit(cx.at), cx, &mut checked);
        self.out = records;
        if matches!(step, Step::Flush { .. }) {
            self.publish.record(began.elapsed().saturating_sub(checked));
        }
    }

    /// A worker thread that fell behind and has room again is reset and sent its keys again, as one batch. One
    /// that still has no room is tried again later, after a longer wait each time: the rebuild costs the loop a
    /// record per key of the worker.
    fn recover(&mut self, state: &D::State, at: At, suspect: Option<At>) {
        let workers = self.workers.len();
        for index in 0..workers {
            let Runner::Thread(remote) = &mut self.workers[index] else {
                continue;
            };
            if !remote.health.due(Instant::now()) {
                continue;
            }
            match remote.to.try_send(ToWorker::Frame(Frame::Reset)) {
                Ok(()) => remote.health = remote.health.on(Event::ResetSent),
                Err(TrySendError::Full(_)) => {
                    remote.health = remote.health.on(Event::Refused(Instant::now()));
                    continue;
                }
                // The thread is gone: no rebuild helps.
                Err(TrySendError::Disconnected(_)) => {
                    remote.health = remote.health.on(Event::Gone);
                    self.counts.shards_dead += 1;
                    continue;
                }
            }
            let mut records = std::mem::take(&mut self.out);
            records.clear();
            self.plugin.full(
                state,
                &Keys::new(index as u64, workers as u64, 0, 1),
                &mut records,
            );
            let mut frames: Vec<_> = records.drain(..).map(Frame::Record).collect();
            self.out = records;
            frames.extend(suspect.map(Frame::Suspect));
            frames.push(Frame::Commit(at));
            let Runner::Thread(remote) = &mut self.workers[index] else {
                continue;
            };
            let batch = ToWorker::Batch {
                at,
                suspect,
                frames,
            };
            if remote.to.try_send(batch).is_ok() {
                remote.health = remote.health.on(Event::Rebuilt);
                self.counts.shard_resets += 1;
                self.live.shard_resets.fetch_add(1, Ordering::Relaxed);
            } else {
                remote.health = remote.health.on(Event::Refused(Instant::now()));
            }
        }
    }

    fn block_starts(&mut self, block: u64, doubt: Option<At>) {
        if let Some(tap) = &mut self.tap {
            tap.block_starts(block, doubt);
        }
    }

    fn sealed(&mut self, block: u64) {
        self.plugin.sealed(block);
    }

    fn dead(&self) -> Option<usize> {
        self.workers.iter().position(
            |runner| matches!(runner, Runner::Thread(remote) if remote.health == Health::Dead),
        )
    }

    fn sync(&self) {
        let Some(tap) = &self.tap else {
            return;
        };
        let written = tap.written();
        let live = &self.live;
        if written.lost > 0 && live.feed_lost.load(Ordering::Relaxed) == 0 {
            tracing::error!(
                "the feed could not carry a record: readers stop at the marker that took its place; \
                 the run goes on"
            );
        }
        live.feed_frames.store(written.frames, Ordering::Relaxed);
        live.feed_words.store(written.words, Ordering::Relaxed);
        live.feed_lost.store(written.lost, Ordering::Relaxed);
    }

    fn finish(mut self: Box<Self>, into: &mut Totals) {
        let mut workers = Vec::new();
        let mut outboxes = Vec::new();
        for runner in std::mem::take(&mut self.workers) {
            match runner {
                Runner::Direct(direct) => {
                    let Direct {
                        worker,
                        mut fx,
                        mut outbox,
                    } = *direct;
                    outbox.finish(&worker, &mut fx);
                    workers.push(worker);
                    outboxes.push(outbox);
                }
                Runner::Thread(remote) => {
                    // The sender goes first: the thread ends when its queue is empty and closed.
                    drop(remote.to);
                    if let Ok(Ended { worker, outbox }) = remote.handle.join() {
                        workers.push(worker);
                        outboxes.push(outbox);
                    } else {
                        into.report.panicked += 1;
                    }
                }
            }
        }
        if let Some(figures) = self.figures {
            into.figures(figures(&self.plugin, &workers));
        }
        if let Some(tap) = &self.tap {
            let written = tap.written();
            into.report.feed_frames += written.frames;
            into.report.feed_words += written.words;
            into.report.feed_lost += written.lost;
        }
        into.add_slot(
            P::NAME,
            &self.extract,
            &self.publish,
            (
                self.counts.shard_overflows,
                self.counts.shard_resets,
                self.counts.shards_dead,
            ),
        );
        for outbox in outboxes {
            into.add_outbox(outbox);
        }
        let consumer = self.consumer.take();
        drop(self.queue.take());
        if let Some(consumer) = consumer {
            match consumer.join() {
                Ok(consumed) => into.report.consumed.add(&consumed),
                Err(_) => into.report.panicked += 1,
            }
        }
    }

    fn as_any(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Event, Health, RETRY_MAX, RETRY_MIN};

    /// Every row of the transition function: a state, an event, and the state it makes.
    #[test]
    fn every_transition_is_the_documented_one() {
        let now = Instant::now();
        let behind = |retry_at, delay| Health::Behind { retry_at, delay };
        let rows = [
            (Health::Live, Event::Dropped(now), behind(now, RETRY_MIN)),
            (Health::Live, Event::Gone, Health::Dead),
            (Health::Live, Event::ResetSent, Health::Live),
            (Health::Live, Event::Rebuilt, Health::Live),
            (
                behind(now, RETRY_MIN),
                Event::ResetSent,
                Health::Resetting { delay: RETRY_MIN },
            ),
            (
                behind(now, RETRY_MIN),
                Event::Refused(now),
                behind(now + RETRY_MIN, RETRY_MIN * 2),
            ),
            (
                behind(now, RETRY_MAX),
                Event::Refused(now),
                behind(now + RETRY_MAX, RETRY_MAX),
            ),
            (
                behind(now, RETRY_MIN),
                Event::Dropped(now),
                behind(now, RETRY_MIN),
            ),
            (behind(now, RETRY_MIN), Event::Gone, Health::Dead),
            (
                Health::Resetting { delay: RETRY_MIN },
                Event::Rebuilt,
                Health::Live,
            ),
            (
                Health::Resetting { delay: RETRY_MIN },
                Event::Refused(now),
                behind(now + RETRY_MIN, RETRY_MIN * 2),
            ),
            (
                Health::Resetting { delay: RETRY_MIN },
                Event::Gone,
                Health::Dead,
            ),
            (Health::Dead, Event::Rebuilt, Health::Dead),
            (Health::Dead, Event::Dropped(now), Health::Dead),
        ];
        for (from, event, to) in rows {
            assert_eq!(from.on(event), to, "{from:?} on {event:?}");
        }
    }

    #[test]
    fn only_a_worker_behind_is_due_and_only_after_its_wait() {
        let now = Instant::now();
        let later = now + Duration::from_millis(10);
        let behind = Health::Behind {
            retry_at: later,
            delay: RETRY_MIN,
        };
        assert!(!behind.due(now) && behind.due(later));
        assert!(!Health::Live.due(later) && !Health::Dead.due(later));
        assert!(!Health::Resetting { delay: RETRY_MIN }.due(later));
    }
}
