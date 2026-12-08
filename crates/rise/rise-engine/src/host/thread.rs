//! What runs a plugin's worker: the messages a worker thread is told, the thread itself, and a direct worker.

use std::{
    sync::{
        Mutex,
        mpsc::{SyncSender, TrySendError},
    },
    thread::JoinHandle,
};

use rise_plugin::{At, Effects, Frame, Worker};

use super::{health::Health, outbox::Outbox};

/// What a worker thread is told.
pub(super) enum ToWorker<W: Worker> {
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
pub(super) struct Direct<W: Worker> {
    pub(super) worker: W,
    pub(super) fx: Effects<W::Output>,
    pub(super) outbox: Outbox<W::Output>,
}

/// A worker on its own thread.
pub(super) struct Remote<W: Worker> {
    pub(super) to: SyncSender<ToWorker<W>>,
    pub(super) handle: JoinHandle<Ended<W>>,
    pub(super) health: Health,
    /// The time of a move in this publish, held for the commit that ends it.
    pub(super) time: Option<(u64, u64)>,
    /// What the worker was last told that a commit alone would not repeat: whether it was sent a frame since its
    /// last commit, the doubt that commit carried, and the consumer overflows it had seen. A commit that would
    /// change none of these is not sent (see `send_to`).
    pub(super) sent: bool,
    pub(super) suspect: Option<At>,
    pub(super) overflows: u64,
}

/// What a worker thread ends with.
pub(super) struct Ended<W: Worker> {
    pub(super) worker: W,
    pub(super) outbox: Outbox<W::Output>,
}

pub(super) enum Runner<W: Worker> {
    Direct(Box<Direct<W>>),
    Thread(Remote<W>),
}

/// The worker thread: takes what it is told until its queue is empty and closed.
pub(super) fn work<W: Worker>(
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

/// Sends to a worker's thread: never waits, unless the run is lossless, where a full queue is waited for.
pub(super) fn tell<W: Worker>(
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
