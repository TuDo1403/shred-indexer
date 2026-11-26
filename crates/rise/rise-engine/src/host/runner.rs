//! How a plugin's workers run: each one a thread of its own behind a bounded queue, so that a worker that panics
//! or is slow cannot stop the loop, except a critical plugin's only worker, which is a direct call on the
//! pending thread; and what the host does when a queue is full.
//!
//! A queue that is full drops the frame and marks the worker behind; when it has room again the worker is
//! reset and sent its keys again from the state, so that what it reports afterwards equals a fresh start. A
//! lossless run (a replay) waits for the queue instead, so that nothing is dropped and its results do not depend
//! on timing. The worker's state is [`Health`], moved only by [`Health::on`].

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

use rise_plugin::{
    At, Dapp, Effects, Frame, FullSet, Keys, Partition, Plugin, Route, TxView, Worker,
};

use super::{
    Cx, Dispatch, FullFeed, Hosted, Step, Tap, Totals,
    health::{Event, Health},
    outbox::{Outbox, Rows, consume},
};
use crate::{latency::Histogram, live::Live};

/// What a worker thread is told.
enum ToWorker<W: Worker> {
    Frame(Frame<W::Record>),
    /// The end of one flush's frames, with the number the flush has if it carries a shred. A time move's commit
    /// carries the block's time too, so that telling a thread the time costs no message of its own.
    Commit {
        at: At,
        flush: Option<u64>,
        suspect: Option<At>,
        time: Option<(u64, u64)>,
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
    /// The time of a move in this publish, held for the commit that ends it.
    time: Option<(u64, u64)>,
    /// What the worker was last told that a commit alone would not repeat: whether it was sent a frame since its
    /// last commit, the doubt that commit carried, and the consumer overflows it had seen. A commit that would
    /// change none of these is not sent (see `send_to`).
    sent: bool,
    suspect: Option<At>,
    overflows: u64,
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
                flush,
                suspect,
                time,
            } => {
                if let Some((block, ts)) = time {
                    worker.on(Frame::Time { block, ts }, &mut fx);
                }
                outbox.commit(&mut worker, &mut fx, at, flush, suspect);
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
    /// How many workers the keys are split between. A critical plugin's only worker is called directly, every
    /// other is a thread.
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
    /// The full set written beside the tap's ring, if the plugin has one.
    full_set: Option<Arc<dyn FullSet<D>>>,
    figures: Option<FiguresOf<D, P>>,
    live: Arc<Live>,
    /// The route keys this process follows: a record of another key goes to no worker.
    partition: Partition,
    workers: Vec<Runner<P::Worker>>,
    /// A full worker queue is waited for, not dropped into (see `HostOptions::lossless`).
    lossless: bool,
    queue: Option<SyncSender<Rows<Out<D, P>>>>,
    consumer: Option<JoinHandle<super::ConsumerReport>>,
    /// The last time move published, which a rebuild ends with: a worker made from a state alone has seen no `Time`,
    /// and one that evaluates at the time would raise nothing until the next block.
    last_time: Option<(u64, u64)>,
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
            full_set: None,
            figures: None,
            live: Arc::new(Live::default()),
            partition: Partition::default(),
            workers: Vec::new(),
            lossless: false,
            queue: None,
            consumer: None,
            last_time: None,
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

    /// The same, with the full set the sealed side writes beside the tap's ring for readers that start late.
    #[must_use]
    pub fn with_full_set(mut self, full: Box<dyn FullSet<D>>) -> Self {
        self.full_set = Some(Arc::from(full));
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

    /// One frame for every worker, or for the one that owns its key; none when another partition owns the key,
    /// which a plugin that ignores [`Plugin::partition`] still extracts. The tap sees it once, before it is
    /// routed, and not at all when it is not this partition's.
    fn emit(&mut self, frame: Frame<P::Record>, cx: Cx, checked: &mut Duration) {
        let route = route_of::<D, P>(&frame);
        if let Route::To(key) = route
            && !self.partition.owns(key)
        {
            return;
        }
        if let Some(tap) = &mut self.tap {
            tap.frame(&frame);
        }
        let workers = self.workers.len();
        match route {
            Route::To(key) => {
                let at = Keys::worker_of(key, workers as u64, self.partition.n()) as usize;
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
        let remote = match &mut self.workers[at] {
            Runner::Direct(direct) => {
                let Direct { worker, fx, outbox } = &mut **direct;
                if let Frame::Commit(call) = frame {
                    *checked += outbox.commit(worker, fx, call, cx.flush, cx.suspect);
                } else {
                    // The time is not a change of what the worker holds: a commit after it alone is no check.
                    outbox.touched |= !matches!(frame, Frame::Time { .. });
                    worker.on(frame, fx);
                }
                return;
            }
            Runner::Thread(remote) => remote,
        };
        // Held for the commit that follows. A worker that cannot take frames misses it, as it misses the rest,
        // and is rebuilt from the state.
        if let Frame::Time { block, ts } = frame {
            remote.time = (remote.health == Health::Live).then_some((block, ts));
            return;
        }
        if remote.health == Health::Dead {
            return;
        }
        if remote.health != Health::Live {
            self.drop_one();
            return;
        }
        let message = match frame {
            Frame::Commit(at) => {
                // A commit after no frame, no time and no change of doubt only wakes the thread to find it has
                // nothing to say: no plugin acts on a bare commit. Unless a consumer's queue overflowed since:
                // a worker may be behind, and the commit is what sends its full set.
                let overflows = self.live.queue_overflows.load(Ordering::Relaxed);
                if !remote.sent
                    && remote.time.is_none()
                    && cx.suspect == remote.suspect
                    && overflows == remote.overflows
                {
                    return;
                }
                (remote.sent, remote.suspect, remote.overflows) = (false, cx.suspect, overflows);
                ToWorker::Commit {
                    at,
                    flush: cx.flush,
                    suspect: cx.suspect,
                    time: remote.time.take(),
                }
            }
            frame => {
                remote.sent = true;
                ToWorker::Frame(frame)
            }
        };
        match tell(&remote.to, message, self.lossless) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                remote.health = remote.health.on(Event::Dropped(Instant::now()));
                self.drop_one();
            }
            Err(TrySendError::Disconnected(_)) => self.died(at),
        }
    }

    /// Worker `index`'s thread is gone, found once, when its queue is next used. A critical plugin's death ends the
    /// run (`dead`); one that is not goes unnoticed by the run, so it is told here: a line, and the plugin's
    /// counter that the metrics, the health verdict and the alert rules read.
    fn died(&mut self, index: usize) {
        if let Runner::Thread(remote) = &mut self.workers[index] {
            remote.health = remote.health.on(Event::Gone);
        }
        self.counts.shards_dead += 1;
        if P::CRITICAL {
            return;
        }
        tracing::error!(
            plugin = P::NAME,
            worker = index,
            "a plugin worker died: the run goes on without it until restarted, and its keys are not followed"
        );
        if let Ok(mut dead) = self.live.dead.lock() {
            *dead.entry(P::NAME).or_default() += 1;
        }
    }

    /// Frames that make a worker what a fresh one is, one batch for each: each frame once into the tap, before it is
    /// routed, then applied in order, after which the worker tells the consumer what it holds as a full set.
    fn deliver(
        &mut self,
        frames: impl Iterator<Item = Frame<P::Record>>,
        at: At,
        suspect: Option<At>,
    ) {
        let workers = self.workers.len();
        let mut batches: Vec<Vec<Frame<P::Record>>> = (0..workers).map(|_| Vec::new()).collect();
        for frame in frames {
            let route = route_of::<D, P>(&frame);
            if let Route::To(key) = route
                && !self.partition.owns(key)
            {
                continue;
            }
            if let Some(tap) = &mut self.tap {
                tap.frame(&frame);
            }
            match route {
                Route::To(key) => {
                    let at = Keys::worker_of(key, workers as u64, self.partition.n()) as usize;
                    batches[at].push(frame);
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
                    outbox.touched = false;
                    outbox.full(worker, fx, at, suspect);
                }
                Runner::Thread(remote) => {
                    // A worker that is behind or gone is rebuilt from the state by `recover`.
                    if remote.health != Health::Live {
                        continue;
                    }
                    remote.time = None;
                    // The batch ends in a full set, which carries the doubt and answers any overflow.
                    remote.suspect = suspect;
                    remote.sent = false;
                    let batch = ToWorker::Batch {
                        at,
                        suspect,
                        frames,
                    };
                    if tell(&remote.to, batch, self.lossless).is_err() {
                        remote.health = remote.health.on(Event::Dropped(Instant::now()));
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

/// Sends to a worker's thread: never waits, unless the run is lossless, where a full queue is waited for.
fn tell<W: Worker>(
    to: &SyncSender<ToWorker<W>>,
    message: ToWorker<W>,
    lossless: bool,
) -> Result<(), TrySendError<ToWorker<W>>> {
    if lossless {
        to.send(message)
            .map_err(|error| TrySendError::Disconnected(error.0))
    } else {
        to.try_send(message)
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

    fn full_feed(&self) -> Option<FullFeed<D>> {
        let (path, run) = self.tap.as_ref()?.file()?;
        Some(FullFeed {
            path: path.to_path_buf(),
            run,
            partition: self.partition,
            full: Arc::clone(self.full_set.as_ref()?),
        })
    }

    fn start(
        &mut self,
        state: &D::State,
        live: &Arc<Live>,
        effects: &Arc<Dispatch>,
        lossless: bool,
        partition: Partition,
    ) -> eyre::Result<()> {
        let options = self.options.clone();
        eyre::ensure!(options.workers > 0, "{} needs at least one worker", P::NAME);
        eyre::ensure!(options.queue > 0, "{}'s queue must hold a message", P::NAME);
        eyre::ensure!(
            options.worker_queue > 0,
            "a worker's queue must hold a frame"
        );
        self.live = Arc::clone(live);
        if !P::CRITICAL
            && let Ok(mut dead) = live.dead.lock()
        {
            dead.insert(P::NAME, 0);
        }
        self.partition = partition;
        self.lossless = lossless;
        // Before the first note and the first `full`, which both leave out what is not this partition's.
        self.plugin.partition(partition);
        self.plugin
            .accept(state)
            .map_err(|why| eyre::eyre!("{}: {why}", P::NAME))?;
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
        let effects = Arc::clone(effects);
        self.consumer = Some(
            std::thread::Builder::new()
                .name(format!("{}-consumer", P::NAME))
                .spawn(move || consume(&taken, out, hold.as_deref(), &effects))?,
        );
        for index in 0..options.workers {
            let mut outbox = Outbox::new(P::NAME, index, queue.clone(), Arc::clone(live));
            outbox.lossless = lossless;
            let worker = self.plugin.worker();
            // The hand-off to a thread costs 10 to 25 us a verdict (measured when the monitor was the one plugin),
            // more than the check of the one plugin whose verdict is the product. A critical worker's death ends
            // the run on a thread as it does here, so calling it direct loses no failure semantics.
            if P::CRITICAL && options.workers == 1 {
                self.workers.push(Runner::Direct(Box::new(Direct {
                    worker,
                    fx: Effects::default(),
                    outbox,
                })));
                continue;
            }
            let (to, rx) = sync_channel(options.worker_queue);
            let hold = options
                .worker_hold
                .as_ref()
                .filter(|(_, only)| only.is_none_or(|only| only == index))
                .map(|(lock, _)| Arc::clone(lock));
            let handle = std::thread::Builder::new()
                .name(format!("{}-worker-{index}", P::NAME))
                .spawn(move || work(&rx, worker, outbox, hold.as_deref()))?;
            self.workers.push(Runner::Thread(Remote {
                to,
                handle,
                health: Health::Live,
                time: None,
                sent: false,
                suspect: None,
                overflows: 0,
            }));
        }
        self.queue = Some(queue);
        // The start is one batch per worker: what it finds is the state, not changes.
        let at = At { block: 0, tx: 0 };
        let mut records = Vec::new();
        self.plugin.full(state, &partition.keys(0, 1), &mut records);
        let frames = std::iter::once(Frame::Reset)
            .chain(records.into_iter().map(Frame::Record))
            .chain(std::iter::once(Frame::Commit(at)));
        self.deliver(frames, at, None);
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
            Step::Time { block, ts } => {
                self.plugin.time(block, ts);
                self.last_time = Some((block, ts));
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
        if matches!(step, Step::RolledBack) && P::RESETS_ON_ROLLBACK {
            // The records are the restored state's; what the workers held from the rolled-back blocks is not in them,
            // so each is told to forget it first, and ends as a fresh start from the restored state would.
            let time = self.last_time.map(|(block, ts)| Frame::Time { block, ts });
            let frames = std::iter::once(Frame::Reset)
                .chain(records.drain(..).map(Frame::Record))
                .chain(time)
                .chain(std::iter::once(Frame::Settled))
                .chain(cx.suspect.map(Frame::Suspect))
                .chain(std::iter::once(Frame::Commit(cx.at)));
            self.deliver(frames, cx.at, cx.suspect);
            self.out = records;
            return;
        }
        match step {
            Step::Flush { failed: Some(at) } => self.emit(Frame::Suspect(at), cx, &mut checked),
            Step::Doubt => self.emit(Frame::Suspect(cx.at), cx, &mut checked),
            _ => {}
        }
        for record in records.drain(..) {
            self.emit(Frame::Record(record), cx, &mut checked);
        }
        // After the records, which a time move may have changed: a worker that evaluates at the time sees them.
        if let Step::Time { block, ts } = step {
            self.emit(Frame::Time { block, ts }, cx, &mut checked);
        }
        if matches!(step, Step::RolledBack | Step::Settled) {
            self.emit(Frame::Settled, cx, &mut checked);
        }
        // A rollback in a condemned run: the restored state is as spoiled by the cause, so the doubt begins again
        // there, after the settling. A reader that held the doubt of an earlier failure holds this one, as the
        // consumer does, which a `Suspect` alone does not give it (it keeps the first).
        if let (Step::RolledBack, Some(at)) = (step, cx.suspect) {
            self.emit(Frame::Suspect(at), cx, &mut checked);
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
            // The clock is read only for a worker that is behind.
            if !matches!(remote.health, Health::Behind { .. }) || !remote.health.due(Instant::now())
            {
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
                    self.died(index);
                    continue;
                }
            }
            let mut records = std::mem::take(&mut self.out);
            records.clear();
            self.plugin.full(
                state,
                &self.partition.keys(index as u64, workers as u64),
                &mut records,
            );
            let mut frames: Vec<_> = records.drain(..).map(Frame::Record).collect();
            self.out = records;
            frames.extend(self.last_time.map(|(block, ts)| Frame::Time { block, ts }));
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
                remote.suspect = suspect;
                remote.sent = false;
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
        let mut ended = 0;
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
                        ended += 1;
                    }
                }
            }
        }
        if let Some(out) = into.out.take() {
            for (index, worker) in workers.iter_mut().enumerate() {
                if let Err(error) = worker.finish(&out) {
                    into.failed
                        .push(format!("{} worker {index}: {error}", P::NAME));
                }
            }
            into.out = Some(out);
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
            ended,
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
