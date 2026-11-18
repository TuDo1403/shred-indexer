//! The monitor's consumer: what takes the queue's messages, writes one JSON line per change and counts.

use super::Message;
use risex_views::{At, Change};
use serde::Serialize;
use std::{
    io::Write,
    sync::{Mutex, mpsc::Receiver},
};
use tracing::error;

/// What the consumer counted.
#[derive(Debug, Default, Serialize)]
pub struct ConsumerReport {
    /// Messages taken.
    pub messages: u64,
    /// Changes in them.
    pub changes: u64,
    /// Of the messages, the full sets.
    pub fulls: u64,
    /// Writes or flushes of the output that failed: the lines of those messages are lost.
    pub write_errors: u64,
}

/// The consumer: one JSON line per change, and counts. The output is flushed after each message, so that what
/// the consumer took is on disk before it takes the next; a failed write is counted, logged once, and the
/// consumer goes on.
pub(super) fn consume<W: Write>(
    taken: &Receiver<Message>,
    mut out: Option<W>,
    hold: Option<&Mutex<()>>,
) -> ConsumerReport {
    let mut report = ConsumerReport::default();
    let mut suspect = None;
    while let Ok(message) = taken.recv() {
        // Held by a test while it wants the queue to fill; a lock a test poisoned panics this thread.
        drop(hold.map(|lock| lock.lock().expect("a test poisoned the consumer's hold")));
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
                if let Err(e) = writeln!(out, "{line}") {
                    failed(&mut report, &e);
                }
            }
            if let Err(e) = out.flush() {
                failed(&mut report, &e);
            }
        }
    }
    report
}

/// Counts a failed write; the first is logged, since the same disk fails every one after it.
fn failed(report: &mut ConsumerReport, why: &std::io::Error) {
    report.write_errors += 1;
    if report.write_errors == 1 {
        error!(%why, "the monitor's output cannot be written: verdict lines are lost");
    }
}

fn change_line(shard: usize, at: At, change: &Change) -> serde_json::Value {
    serde_json::json!({
        "shard": shard, "block": at.block, "tx": at.tx, "user": change.user,
        "address": change.address.to_string(), "market": change.market,
        "verdict": format!("{:?}", change.verdict),
        "balance": change.balance.map(|v| v.to_string()), "margin": change.margin.map(|v| v.to_string()),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex, mpsc::sync_channel},
    };

    use risex_views::At;

    use super::{Message, consume};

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

    fn full(shard: usize) -> Message {
        Message::Full {
            shard,
            at: At { block: 1, tx: 0 },
            units: vec![(1, None, risex_views::Verdict::Liquidatable)],
            bookless: Vec::new(),
            suspect: None,
        }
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
        let report = consume(&taken, Some(probe), None);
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
        let report = consume(&taken, Some(probe), None);
        assert_eq!(report.write_errors, 0);
        // One flush for each message, not one at the end.
        assert_eq!(log.lock().unwrap().1, 2);
    }
}
