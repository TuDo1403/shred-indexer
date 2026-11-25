//! What one worker hands to its plugin's consumer: a bounded queue it never waits on, and the consumer thread
//! that writes what comes through it as one JSON line per row.

use std::{
    io::Write,
    sync::{
        Arc, Mutex,
        atomic::Ordering,
        mpsc::{Receiver, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

use rise_plugin::{Alert, At, Effects, Frame, Intent, Worker};
use serde::{Deserialize, Serialize};
use tracing::error;

use super::{alerts::Owner, effects::Dispatch};
use crate::{latency::Histogram, live::Live};

/// What the queue carries: the rows one call of a worker raised, or all it holds, with the doubt in force.
#[derive(Debug)]
pub(super) struct Rows<O> {
    pub(super) rows: Vec<O>,
    /// All the worker holds, which makes up for what was dropped.
    pub(super) full: bool,
    /// Since when the state is suspect, if it is.
    pub(super) suspect: Option<At>,
    /// Which worker raised the effects below, and where in the stream: what the dispatch keys alerts by and
    /// reads the block of for intents.
    pub(super) worker: Owner,
    pub(super) at: At,
    /// What the worker raised besides rows. In a full set, all it holds.
    pub(super) intents: Vec<Intent>,
    pub(super) alerts: Vec<Alert>,
}

/// For each commit that had updates and came by a shred: the shred's arrival, the flush it ended at, and when
/// the delivery ended.
pub(super) type Stamp = (Instant, At, Instant);

/// What a worker hands to the consumer: its queue, and whether it has dropped a message.
#[derive(Debug)]
pub(super) struct Outbox<O> {
    /// The plugin this worker is of, and which of its workers this is.
    plugin: &'static str,
    pub(super) index: usize,
    queue: SyncSender<Rows<O>>,
    /// The counters the status line reads.
    live: Arc<Live>,
    /// The queue was full: the next message is the full set.
    behind: bool,
    /// The doubt the consumer was last told by this worker.
    suspect: Option<At>,
    pub(super) suspect_periods: u64,
    pub(super) messages: u64,
    pub(super) overflows: u64,
    /// A full queue is waited for, not dropped into (see `HostOptions::lossless`).
    pub(super) lossless: bool,
    /// The consumer's queue is closed: its thread ended.
    pub(super) consumer_gone: bool,
    /// The worker was sent a frame since its last commit: only such a commit is a check, and a verdict.
    pub(super) touched: bool,
    /// One commit of the worker with its delivery, for a commit that had updates.
    pub(super) check: Histogram,
    /// A flush's verdict is the latest end over the workers, which [`verdicts`] takes at the end of the run so
    /// that the loop and the workers pay for one push each.
    // shortcut: 48 bytes per flush with updates kept for the whole run, reduced at the end; a run of days wants a
    // per-flush slot the workers finish into instead.
    pub(super) stamps: Vec<Stamp>,
}

impl<O> Outbox<O> {
    pub(super) fn new(
        plugin: &'static str,
        index: usize,
        queue: SyncSender<Rows<O>>,
        live: Arc<Live>,
    ) -> Self {
        Self {
            plugin,
            index,
            queue,
            live,
            behind: false,
            suspect: None,
            suspect_periods: 0,
            messages: 0,
            overflows: 0,
            lossless: false,
            consumer_gone: false,
            touched: false,
            check: Histogram::default(),
            stamps: Vec::new(),
        }
    }

    /// Commits what the worker was sent and delivers what it raised: the worker's check. A worker that was sent
    /// nothing since its last commit has nothing to check and no part in the flush's verdict. The end of the
    /// delivery of one that did is stamped here. Returns how long the commit took.
    pub(super) fn commit<W: Worker<Output = O>>(
        &mut self,
        worker: &mut W,
        fx: &mut Effects<O>,
        at: At,
        received: Option<Instant>,
        suspect: Option<At>,
    ) -> Duration {
        let began = Instant::now();
        worker.on(Frame::Commit(at), fx);
        let quiet = fx.out.is_empty()
            && fx.intents.is_empty()
            && fx.alerts.is_empty()
            && suspect == self.suspect;
        self.adopt(suspect);
        if self.behind {
            self.full(worker, fx, at, suspect);
        } else if !quiet {
            self.push(Rows {
                rows: std::mem::take(&mut fx.out),
                full: false,
                suspect,
                worker: (self.plugin, self.index),
                at,
                intents: std::mem::take(&mut fx.intents),
                alerts: std::mem::take(&mut fx.alerts),
            });
        }
        let done = Instant::now();
        if std::mem::take(&mut self.touched) {
            self.check.record(done - began);
            if let Some(received) = received {
                self.stamps.push((received, at, done));
            }
        }
        done - began
    }

    /// Takes the doubt as the one the consumer is told, counting a period that begins.
    fn adopt(&mut self, suspect: Option<At>) {
        if suspect.is_some() && self.suspect.is_none() {
            self.suspect_periods += 1;
            // One worker's count is the report's, the same for all of them.
            if self.index == 0 {
                self.live.suspect_periods.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.suspect = suspect;
    }

    /// Sends everything the worker holds as of `at`: what a start or a rebuild finds is a state, not changes,
    /// and what was dropped is made up by it.
    pub(super) fn full<W: Worker<Output = O>>(
        &mut self,
        worker: &W,
        fx: &mut Effects<O>,
        at: At,
        suspect: Option<At>,
    ) {
        // A rebuilt worker's doubt is what its batch just gave it, which the outbox has not seen.
        self.adopt(suspect);
        self.behind = false;
        // What the worker raised on the way is made up by what it raises for everything it holds.
        fx.out.clear();
        fx.intents.clear();
        fx.alerts.clear();
        worker.full_output(at, fx);
        self.push(Rows {
            rows: std::mem::take(&mut fx.out),
            full: true,
            suspect,
            worker: (self.plugin, self.index),
            at,
            intents: std::mem::take(&mut fx.intents),
            alerts: std::mem::take(&mut fx.alerts),
        });
    }

    /// Never waits: a full queue drops the message and the next one is the full set. A lossless outbox waits
    /// for the consumer instead.
    fn push(&mut self, message: Rows<O>) {
        if self.lossless {
            match self.queue.send(message) {
                Ok(()) => self.messages += 1,
                Err(_) => self.consumer_gone = true,
            }
            return;
        }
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
    pub(super) fn finish<W: Worker<Output = O>>(&mut self, worker: &W, fx: &mut Effects<O>) {
        if !self.behind {
            return;
        }
        let at = At {
            block: u64::MAX,
            tx: 0,
        };
        fx.out.clear();
        fx.intents.clear();
        fx.alerts.clear();
        worker.full_output(at, fx);
        // No intent can be sent after the run: only the alerts are owed.
        fx.intents.clear();
        let mut message = Rows {
            rows: std::mem::take(&mut fx.out),
            full: true,
            suspect: self.suspect,
            worker: (self.plugin, self.index),
            at,
            intents: Vec::new(),
            alerts: std::mem::take(&mut fx.alerts),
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

/// The verdict of each flush that carried a shred, from the stamps of every worker: the shred's arrival to the
/// latest end of a delivery of the flush. A worker the flush gave nothing has no stamp, so it neither adds a
/// sample nor delays one.
pub(super) fn verdicts(mut stamps: Vec<Stamp>) -> Histogram {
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

/// What the consumer counted.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ConsumerReport {
    /// Messages taken.
    pub messages: u64,
    /// Rows in the messages that were not full sets.
    pub rows: u64,
    /// Of the messages, the full sets.
    pub fulls: u64,
    /// Writes or flushes of the output that failed: the lines of those messages are lost.
    pub write_errors: u64,
}

/// The consumer: one JSON line per row, and counts. The output is flushed after each message, so that what the
/// consumer took is on disk before it takes the next; a failed write is counted, logged once, and the consumer
/// goes on.
pub(super) fn consume<O: Serialize, W: Write>(
    taken: &Receiver<Rows<O>>,
    mut out: Option<W>,
    hold: Option<&Mutex<()>>,
    effects: &Dispatch,
) -> ConsumerReport {
    let mut report = ConsumerReport::default();
    let mut suspect = None;
    while let Ok(message) = taken.recv() {
        // Held by a test while it wants the queue to fill; a lock a test poisoned panics this thread.
        drop(hold.map(|lock| lock.lock().expect("a test poisoned the consumer's hold")));
        report.messages += 1;
        if message.full {
            report.fulls += 1;
        } else {
            report.rows += message.rows.len() as u64;
        }
        // What the consumer may believe of the state is a line of its own when it changes.
        let doubt = (message.suspect != suspect).then(|| {
            serde_json::json!({ "suspect": message.suspect.map(|at| serde_json::json!({ "block": at.block, "tx": at.tx })) })
        });
        suspect = message.suspect;
        if let Some(out) = out.as_mut() {
            if let Some(line) = doubt
                && let Err(e) = writeln!(out, "{line}")
            {
                failed(&mut report, &e);
            }
            for row in &message.rows {
                let line = serde_json::to_writer(&mut *out, row)
                    .map_err(std::io::Error::from)
                    .and_then(|()| writeln!(out));
                if let Err(e) = line {
                    failed(&mut report, &e);
                }
            }
            if let Err(e) = out.flush() {
                failed(&mut report, &e);
            }
        }
        // The effects have their own files and their own count of what failed.
        if message.full || !message.intents.is_empty() || !message.alerts.is_empty() {
            report.write_errors += effects.take(
                message.worker,
                message.at,
                message.full,
                &message.intents,
                &message.alerts,
            );
        }
    }
    report
}

/// Counts a failed write; the first is logged, since the same disk fails every one after it.
fn failed(report: &mut ConsumerReport, why: &std::io::Error) {
    report.write_errors += 1;
    if report.write_errors == 1 {
        error!(%why, "the plugin's output cannot be written: its lines are lost");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex, mpsc::sync_channel},
    };

    use rise_plugin::{At, Effects, Frame, Worker};

    use super::{Dispatch, Outbox, Rows, consume};
    use crate::live::Live;

    /// Counts what was written and flushed, and fails every write when `fail`.
    #[derive(Clone, Default)]
    struct Probe {
        fail: bool,
        log: Arc<Mutex<(usize, usize)>>,
    }

    impl Write for Probe {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail {
                return Err(io::Error::other("the disk is full"));
            }
            self.log.lock().unwrap().0 += buf.len();
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.log.lock().unwrap().1 += 1;
            Ok(())
        }
    }

    /// A worker that holds nothing.
    struct Empty;

    impl Worker for Empty {
        type Record = ();
        type Output = u32;

        fn on(&mut self, _frame: Frame<()>, _fx: &mut Effects<u32>) {}
    }

    /// A worker that was just rebuilt during a doubt holds it, and its full set says so: the outbox had not
    /// seen the doubt, so the set must not repeat what the outbox last told (none).
    #[test]
    fn a_full_set_carries_the_doubt_the_shard_holds() {
        let (queue, taken) = sync_channel(4);
        let mut outbox = Outbox::new("test", 0, queue, Arc::new(Live::default()));
        let mut fx = Effects::default();
        let at = At { block: 7, tx: 1 };
        outbox.full(&Empty, &mut fx, At { block: 8, tx: 0 }, Some(at));
        assert_eq!(taken.recv().unwrap().suspect, Some(at));
        assert_eq!(outbox.suspect_periods, 1);
        // And a doubt that ended while the worker was behind is not repeated.
        outbox.full(&Empty, &mut fx, At { block: 9, tx: 0 }, None);
        assert_eq!(taken.recv().unwrap().suspect, None);
    }

    fn full(row: u32) -> Rows<u32> {
        Rows {
            rows: vec![row],
            full: true,
            suspect: None,
            worker: ("test", 0),
            at: At { block: 0, tx: 0 },
            intents: Vec::new(),
            alerts: Vec::new(),
        }
    }

    fn dispatch() -> Dispatch {
        Dispatch::new(None, Arc::default(), 0)
    }

    #[test]
    fn a_failed_write_is_counted_and_the_consumer_goes_on() {
        let (to, taken) = sync_channel(4);
        to.send(full(0)).unwrap();
        to.send(full(1)).unwrap();
        drop(to);
        let probe = Probe {
            fail: true,
            ..Probe::default()
        };
        let report = consume(&taken, Some(probe), None, &dispatch());
        assert_eq!(report.messages, 2);
        assert_eq!(report.write_errors, 2);
    }

    #[test]
    fn a_message_is_flushed_before_the_next_is_taken() {
        let (to, taken) = sync_channel(4);
        to.send(full(0)).unwrap();
        to.send(full(1)).unwrap();
        drop(to);
        let probe = Probe::default();
        let log = Arc::clone(&probe.log);
        let report = consume(&taken, Some(probe), None, &dispatch());
        assert_eq!(report.write_errors, 0);
        // One flush for each message, not one at the end.
        assert_eq!(log.lock().unwrap().1, 2);
    }
}
