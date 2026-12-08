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
use crate::{
    latency::Histogram,
    live::{Drops, Live},
};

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

/// What a worker hands to the consumer: its queue, and whether it has dropped a message.
#[derive(Debug)]
pub(super) struct Outbox<O> {
    /// The plugin this worker is of, and which of its workers this is.
    plugin: &'static str,
    pub(super) index: usize,
    queue: SyncSender<Rows<O>>,
    /// The counters the status line reads.
    live: Arc<Live>,
    /// The plugin's own, which the metrics tell apart from the other plugins'.
    drops: Arc<Drops>,
    /// The queue was full: the next message is the full set.
    behind: bool,
    /// The doubt the consumer was last told by this worker.
    suspect: Option<At>,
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
    /// Where the worker last committed or sent a full set: what the full set owed at the end is dated.
    last: At,
}

impl<O> Outbox<O> {
    pub(super) fn new(
        plugin: &'static str,
        index: usize,
        queue: SyncSender<Rows<O>>,
        live: Arc<Live>,
        drops: Arc<Drops>,
    ) -> Self {
        Self {
            plugin,
            index,
            queue,
            live,
            drops,
            behind: false,
            suspect: None,
            messages: 0,
            overflows: 0,
            lossless: false,
            consumer_gone: false,
            touched: false,
            check: Histogram::default(),
            last: At { block: 0, tx: 0 },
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
        flush: Option<u64>,
        suspect: Option<At>,
    ) -> Duration {
        let began = Instant::now();
        self.last = at;
        worker.on(Frame::Commit(at), fx);
        let quiet = fx.out.is_empty()
            && fx.intents.is_empty()
            && fx.alerts.is_empty()
            && suspect == self.suspect;
        self.suspect = suspect;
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
            if let Some(flush) = flush {
                self.live.verdicts.end(flush, done);
            }
        }
        done - began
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
        self.suspect = suspect;
        self.last = at;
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
                self.drops.queue_overflows.fetch_add(1, Ordering::Relaxed);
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
        let at = self.last;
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
    // The doubt the file last said, and the last message of each worker: where it was and the doubt it carried.
    let mut suspect = None;
    let mut workers: Vec<Option<(At, Option<At>)>> = Vec::new();
    while let Ok(message) = taken.recv() {
        // Held by a test while it wants the queue to fill; a lock a test poisoned panics this thread.
        drop(hold.map(|lock| lock.lock().expect("a test poisoned the consumer's hold")));
        report.messages += 1;
        if message.full {
            report.fulls += 1;
        } else {
            report.rows += message.rows.len() as u64;
        }
        // What the consumer may believe of the state is a line of its own when it changes: the doubt of the newest
        // message of any worker. A worker that is behind carries the doubt of its own place, which must not flip it.
        let index = message.worker.1;
        if workers.len() <= index {
            workers.resize(index + 1, None);
        }
        workers[index] = Some((message.at, message.suspect));
        let newest = workers
            .iter()
            .flatten()
            .max_by_key(|(at, _)| *at)
            .and_then(|&(_, doubt)| doubt);
        let doubt = (newest != suspect).then(|| {
            serde_json::json!({ "suspect": newest.map(|at| serde_json::json!({ "block": at.block, "tx": at.tx })) })
        });
        suspect = newest;
        if let Some(out) = out.as_mut() {
            if let Some(line) = doubt
                && let Err(e) = writeln!(out, "{line}")
            {
                failed(&mut report, &e);
            }
            // A full set with no row would leave no trace, and a reader that applies full sets could not drop what it
            // held of the worker: it says so in the keys of a full set's first row.
            if message.full
                && message.rows.is_empty()
                && let Err(e) = writeln!(
                    out,
                    "{}",
                    serde_json::json!({ "full": true, "shard": index, "block": message.at.block, "tx": message.at.tx })
                )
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
        sync::{Arc, Mutex, atomic::Ordering, mpsc::sync_channel},
    };

    use rise_plugin::{At, Effects, Frame, Worker};

    use super::{Dispatch, Outbox, Rows, consume};
    use crate::live::{Drops, Live};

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
        let mut outbox = Outbox::new("test", 0, queue, Arc::new(Live::default()), Arc::default());
        let mut fx = Effects::default();
        let at = At { block: 7, tx: 1 };
        outbox.full(&Empty, &mut fx, At { block: 8, tx: 0 }, Some(at));
        assert_eq!(taken.recv().unwrap().suspect, Some(at));
        // And a doubt that ended while the worker was behind is not repeated.
        outbox.full(&Empty, &mut fx, At { block: 9, tx: 0 }, None);
        assert_eq!(taken.recv().unwrap().suspect, None);
    }

    /// A consumer owed the full set at the end gets it dated at the worker's last commit, not at the end of time.
    #[test]
    fn the_full_set_owed_at_the_end_is_dated_at_the_last_commit() {
        let (queue, taken) = sync_channel(1);
        let drops = Arc::<Drops>::default();
        let mut outbox = Outbox::new(
            "test",
            0,
            queue,
            Arc::new(Live::default()),
            Arc::clone(&drops),
        );
        let mut fx = Effects::default();
        outbox.full(&Empty, &mut fx, At { block: 7, tx: 1 }, None);
        // The queue is full: this one is dropped, the plugin's own counter says so, and the worker is behind.
        let last = At { block: 8, tx: 0 };
        outbox.full(&Empty, &mut fx, last, None);
        assert_eq!(drops.queue_overflows.load(Ordering::Relaxed), 1);
        assert_eq!(taken.recv().unwrap().at, At { block: 7, tx: 1 });
        outbox.finish(&Empty, &mut fx);
        assert_eq!(taken.recv().unwrap().at, last);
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

    /// A writer the test reads back.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A message of worker `index` as of block `block`, with the doubt it carries.
    fn message(index: usize, block: u64, full: bool, suspect: Option<u64>) -> Rows<u32> {
        Rows {
            rows: Vec::new(),
            full,
            suspect: suspect.map(|block| At { block, tx: 0 }),
            worker: ("test", index),
            at: At { block, tx: 0 },
            intents: Vec::new(),
            alerts: Vec::new(),
        }
    }

    fn lines_of(messages: Vec<Rows<u32>>) -> Vec<String> {
        let (to, taken) = sync_channel(messages.len().max(1));
        for message in messages {
            to.send(message).unwrap();
        }
        drop(to);
        let out = Shared::default();
        consume(&taken, Some(out.clone()), None, &dispatch());
        String::from_utf8(out.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// A full set of no row is a line of its own, in the keys a full set's first row has: a reader that applies full
    /// sets drops what it held of that worker, which a set with nothing in it would otherwise leave it unable to say.
    /// A message that is not a full set, and has no rows, writes none.
    #[test]
    fn a_full_set_with_no_row_is_a_line() {
        assert_eq!(
            lines_of(vec![message(1, 5, true, None), message(1, 6, false, None)]),
            [r#"{"block":5,"full":true,"shard":1,"tx":0}"#]
        );
    }

    /// The doubt line follows the newest message of any worker, not the last one to arrive: a worker that is behind
    /// reports the doubt of its own place, which must not flip what the file says.
    #[test]
    fn a_worker_behind_does_not_flip_the_doubt_line() {
        let doubt = r#"{"suspect":{"block":7,"tx":0}}"#;
        // Worker 0 is at block 9 in doubt since 7; worker 1, behind at block 6, has none yet; then it catches up to 9.
        assert_eq!(
            lines_of(vec![
                message(0, 9, false, Some(7)),
                message(1, 6, false, None),
                message(1, 9, false, Some(7)),
            ]),
            [doubt]
        );
        // The doubt ends when the newest worker says so, and the one behind saying it later is not another end.
        assert_eq!(
            lines_of(vec![
                message(0, 9, false, Some(7)),
                message(0, 10, false, None),
                message(1, 8, false, Some(7)),
            ]),
            [doubt.to_owned(), r#"{"suspect":null}"#.to_owned()]
        );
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
