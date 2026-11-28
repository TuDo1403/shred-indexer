//! What a run of the host reports: what each plugin's extract cost, what the workers and consumers did, and
//! the totals the plugins add into when they finish.

use std::{collections::BTreeMap, path::PathBuf};

use serde::Serialize;

use super::{ConsumerReport, outbox::Outbox};
use crate::latency::{Histogram, Summary};

/// What a plugin's run came to, built by [`crate::host::Hosted::finish`].
#[derive(Debug, Default)]
pub struct Totals {
    pub(super) report: HostReport,
    pub(super) check: Histogram,
    pub(super) publish: Histogram,
    /// Where each worker writes its end output (`Worker::finish`); none: it writes none.
    pub(super) out: Option<PathBuf>,
    /// The workers whose end output could not be written, as a line each.
    pub(super) failed: Vec<String>,
}

impl Totals {
    pub(super) fn figures(&mut self, value: serde_json::Value) {
        if let serde_json::Value::Object(map) = value {
            self.report.figures.extend(map);
        }
    }

    pub(super) fn add_slot(
        &mut self,
        name: &'static str,
        extract: &Histogram,
        publish: &Histogram,
        (overflows, resets, dead): (u64, u64, u64),
        ended: u64,
    ) {
        self.report.plugins.push(PluginReport {
            name,
            extract: extract.summary(),
            dead: ended,
        });
        self.publish.merge(publish);
        self.report.shard_overflows += overflows;
        self.report.shard_resets += resets;
        self.report.shards_dead += dead;
    }

    pub(in crate::host) fn add_outbox<O>(&mut self, outbox: Outbox<O>) {
        self.check.merge(&outbox.check);
        self.report.messages += outbox.messages;
        self.report.queue_overflows += outbox.overflows;
        self.report.consumer_gone |= outbox.consumer_gone;
    }
}

impl ConsumerReport {
    pub(super) const fn add(&mut self, other: &Self) {
        self.messages += other.messages;
        self.rows += other.rows;
        self.fulls += other.fulls;
        self.write_errors += other.write_errors;
    }
}

/// What one plugin's extract cost.
#[derive(Debug, Serialize)]
pub struct PluginReport {
    /// The plugin.
    pub name: &'static str,
    /// The time of one extract, which a batch shares between its transactions.
    pub extract: Summary,
    /// Worker threads of the plugin that ended while the run went on. Of a plugin that is not critical the run
    /// goes on without them, and is not sound.
    pub dead: u64,
}

/// What the host did.
#[derive(Debug, Default, Serialize)]
pub struct HostReport {
    /// Messages the consumers were sent.
    pub messages: u64,
    /// Messages dropped because a consumer's queue was full.
    pub queue_overflows: u64,
    /// Frames dropped because a worker's queue was full.
    pub shard_overflows: u64,
    /// Times a worker that had fallen behind was reset and sent its keys again.
    pub shard_resets: u64,
    /// Rollbacks published again.
    pub rollbacks_republished: u64,
    /// Worker threads that ended while the run went on: their output stopped.
    pub shards_dead: u64,
    /// A consumer's thread ended while the run went on: nobody took the output.
    pub consumer_gone: bool,
    /// Worker and consumer threads that panicked.
    pub panicked: u64,
    /// Times the state became suspect (a reducer error on the pending side).
    pub suspect_periods: u64,
    /// What the consumers took.
    pub consumed: ConsumerReport,
    /// The batch size the run was given.
    pub batch: u64,
    /// Times the noted transactions were published.
    pub flushes: u64,
    /// The most transactions one flush published.
    pub max_batch: u64,
    /// From a transaction being noted to its flush: what a batch delays a verdict by.
    pub batch_delay: Summary,
    /// What one call of the loop into the host cost: noting a transaction, with the flush it caused when it
    /// did, or a flush of its own (a direct worker's check included).
    pub detect: Summary,
    /// From the arrival of a shred to the end of detecting its transaction: with workers on threads it ends at
    /// the extract, when the frames are queued and not yet checked.
    pub shred_to_detected: Summary,
    /// The loop's time in one flush of the extract with the hand-over to the workers, a direct worker's check
    /// not included.
    pub publish: Summary,
    /// One worker's time to commit and deliver, for each commit that had updates: a worker a flush gave nothing
    /// is not counted.
    pub check: Summary,
    /// From the arrival of a shred to the end of the last check of its flush, one per flush that carried a
    /// shred: the end to end time. Only the workers the flush gave updates are waited for. Not taken for a
    /// worker that is rebuilt.
    pub shred_to_verdict: Summary,
    /// Ends of a delivery that came after the ring had taken the flush's verdict (a worker rebuilt after it fell
    /// behind still had commits queued): so many verdicts may read short. Absent when none.
    #[serde(skip_serializing_if = "is_zero")]
    pub late_verdicts: u64,
    /// Frames written to the feed, and their words: absent from the report when there is no feed.
    #[serde(skip_serializing_if = "is_zero")]
    pub feed_frames: u64,
    /// See [`HostReport::feed_frames`].
    #[serde(skip_serializing_if = "is_zero")]
    pub feed_words: u64,
    /// Records the feed could not carry: readers stop at the marker that took their place. See
    /// [`HostReport::feed_frames`] for when it is absent.
    #[serde(skip_serializing_if = "is_zero")]
    pub feed_lost: u64,
    /// Each plugin's extract time.
    pub plugins: Vec<PluginReport>,
    /// What the plugins say of themselves (see [`crate::host::Slot::with_figures`]), beside the host's own.
    #[serde(flatten)]
    pub figures: BTreeMap<String, serde_json::Value>,
}

const fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl HostReport {
    /// Whether every output reached its consumer: no worker or consumer thread ended early and no write failed.
    /// Dropped messages are not here: they are made up by a full set.
    pub const fn healthy(&self) -> bool {
        self.shards_dead == 0
            && !self.consumer_gone
            && self.panicked == 0
            && self.consumed.write_errors == 0
    }
}
