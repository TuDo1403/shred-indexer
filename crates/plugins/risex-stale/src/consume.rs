//! The off-thread half: each feed's last observation, and the alert while it is older than the age.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::B256;
use rise_plugin::{Alert, At, Effects, Frame, Severity, Worker};

use crate::extract::StaleRecord;

const NS_PER_S: i128 = 1_000_000_000;

/// A feed's alert subject: the first six bytes of its price id, big-endian. A feed has no number of its own, and the
/// id is 32 bytes; this is the id's twelve leading hex digits as a number. Six bytes, not eight: a number up to 2^48 is
/// exact in a double, which the tools that read `alerts.jsonl` and the gauge's label parse it as (JavaScript, jq before
/// 1.7). `Stale::full` refuses a start in which two watched feeds share it.
pub fn subject(id: &B256) -> u64 {
    let mut head = [0u8; 8];
    head[2..].copy_from_slice(&id[..6]);
    u64::from_be_bytes(head)
}

/// The feeds, the latest block time, and which feeds the worker has told the sink are stale.
#[derive(Debug)]
pub struct StaleWorker {
    max_age_s: u64,
    /// The latest block's time, seconds. 0 until the first `Time`: nothing is stale before then.
    now: u64,
    /// Each feed's last observation, Unix nanoseconds, by price id.
    feeds: BTreeMap<B256, u64>,
    /// The feeds whose alert is on, as of the last `Time`.
    raised: BTreeSet<B256>,
    /// The feeds that are no longer watched: dropped at the next `Time`, which clears the alert of each that is on.
    unwatched: BTreeSet<B256>,
}

impl StaleWorker {
    /// A worker that holds nothing and alerts on a feed older than `max_age_s` seconds.
    pub const fn new(max_age_s: u64) -> Self {
        Self {
            max_age_s,
            now: 0,
            feeds: BTreeMap::new(),
            raised: BTreeSet::new(),
            unwatched: BTreeSet::new(),
        }
    }

    /// A feed's age at the latest time, nanoseconds; negative for an observation stamped after it.
    fn age_ns(&self, timestamp_ns: u64) -> i128 {
        i128::from(self.now) * NS_PER_S - i128::from(timestamp_ns)
    }

    /// Whether a feed observed at `timestamp_ns` is stale: strictly older than the age, to the nanosecond. A feed
    /// never observed (0) is not: no `ValueUpdate` was seen for it, and that is not an outage.
    fn stale(&self, timestamp_ns: u64) -> bool {
        timestamp_ns != 0 && self.age_ns(timestamp_ns) > i128::from(self.max_age_s) * NS_PER_S
    }

    fn alert(&self, id: &B256, timestamp_ns: u64, active: bool) -> Alert {
        Alert {
            name: "stork_stale",
            subject: subject(id),
            active,
            // A stale feed stalls the marks, and with them funding and liquidation.
            severity: Severity::Page,
            value: self.age_ns(timestamp_ns) / NS_PER_S,
        }
    }
}

impl StaleWorker {
    /// Takes `ts` as the time and says which feeds went stale and which are fresh again since the last evaluation.
    fn evaluate(&mut self, ts: u64, fx: &mut Effects<()>) {
        self.now = ts;
        for (id, &timestamp_ns) in &self.feeds {
            let stale = !self.unwatched.contains(id) && self.stale(timestamp_ns);
            if stale != self.raised.contains(id) {
                if stale {
                    self.raised.insert(*id);
                } else {
                    self.raised.remove(id);
                }
                fx.alerts.push(self.alert(id, timestamp_ns, stale));
            }
        }
        self.feeds.retain(|id, _| !self.unwatched.contains(id));
        self.unwatched.clear();
    }
}

impl Worker for StaleWorker {
    type Record = StaleRecord;
    /// The worker writes no rows: only alerts.
    type Output = ();

    fn on(&mut self, frame: Frame<StaleRecord>, fx: &mut Effects<()>) {
        match frame {
            Frame::Record(StaleRecord::Feed { id, timestamp_ns }) => {
                self.feeds.insert(id, timestamp_ns);
                // Watched again (the market was relisted).
                self.unwatched.remove(&id);
            }
            // Dropped where a feed is judged, at the next `Time`, so that its clear is said where every other is and
            // carries the age at that block's time.
            Frame::Record(StaleRecord::Unwatched(id)) => {
                self.unwatched.insert(id);
            }
            // Evaluated here, at a block's time and at the time a full set ends with (the host's last `Time`, or the
            // state's for the first of a run): so that a replay raises what the live run did, and a rebuilt worker
            // holds the alerts it raises in `full_output`. Only a change is said.
            Frame::Time { ts, .. } | Frame::Record(StaleRecord::Now(ts)) => self.evaluate(ts, fx),
            // A rebuilt worker is a fresh one: it holds no feed and no time until the full set that follows gives
            // them, and that set ends with the time, so its `full_output` is what it was.
            Frame::Reset => *self = Self::new(self.max_age_s),
            Frame::Suspect(_) | Frame::Settled | Frame::Commit(_) => {}
        }
    }

    /// The alerts a fresh worker with these feeds and this time raises: every stale feed.
    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        fx.alerts.extend(
            self.feeds
                .iter()
                .filter(|&(id, &timestamp_ns)| {
                    !self.unwatched.contains(id) && self.stale(timestamp_ns)
                })
                .map(|(id, &timestamp_ns)| self.alert(id, timestamp_ns, true)),
        );
    }
}
