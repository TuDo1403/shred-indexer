//! The plugin host: runs `rise_plugin::Plugin`s on the pending state, and their workers off it.
//!
//! The pending thread applies each transaction and hands the host what it touched; the host notes it for every
//! plugin and, at a flush, has each plugin extract records from the state and hands them, in order, to the
//! plugin's workers as [`rise_plugin::Frame`]s. Every worker is a thread of its own behind a bounded queue
//! the loop never waits on, so that none can stop the loop, except a critical plugin's only worker, which is a
//! direct call on the loop's thread (see `runner`). What a worker raises goes to its
//! plugin's consumer, which writes one JSON line per row.
//!
//! The host owns what no plugin may decide: the batch (a flush never spans two blocks, and comes before a
//! seal and a time move; a rollback drops what was noted and republishes from the restored state), [`Trust`] and the frames that tell the workers of a doubt,
//! the seal order, the rebuild of a worker that fell behind, and the timings.

mod alerts;
mod batch;
mod effects;
mod executor;
mod health;
mod outbox;
mod runner;
mod thread;
mod verdict;

use std::{
    any::Any,
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use rise_plugin::{At, Dapp, FullSet, Partition, Plugin, TxView};
use rise_source::TxLogs;
use serde::Serialize;

use crate::{
    latency::{Histogram, Summary},
    live::Live,
    trust::{Told, Trust},
};
use batch::Batch;
pub use effects::Dispatch;
pub use outbox::ConsumerReport;
use outbox::Outbox;
pub use rise_plugin::{Tap, Written};
pub use runner::{FiguresOf, Slot, SlotOptions};
pub use verdict::Verdicts;

/// How many transactions the host notes before it flushes, when nothing sets it.
pub const BATCH: usize = 32;

/// One worker with a thousand messages of room in each queue: what a plugin that raises a few effects an hour, or an
/// alert a block, needs.
pub const fn one_worker() -> SlotOptions {
    SlotOptions {
        workers: 1,
        queue: 1_024,
        worker_queue: 1_024,
        out: None,
        hold: None,
        worker_hold: None,
    }
}

/// How the host runs.
#[derive(Debug, Clone)]
pub struct HostOptions {
    /// How many transactions are noted before the plugins extract, once for all of them. One extracts after
    /// every transaction. The loop also flushes when no more transactions are ready, before a seal and before the
    /// block's time moves, so that a batch is never longer than that. A rollback drops what was noted.
    pub batch: usize,
    /// The directory `intents.jsonl` and `alerts.jsonl` are written under, each when its first line is: the
    /// dry-run executor's and the alert sink's. None: they write no file.
    pub effects: Option<PathBuf>,
    /// The block of the state the host starts on: what the start's effects are judged and written at, since the
    /// start's own position says 0.
    pub block: u64,
    /// A full queue makes the sender wait for it, where it otherwise drops the message and sends the full set at
    /// the next: the loop for a worker's queue, a worker for its consumer's. For a run with no deadline whose
    /// output must not depend on timing: a replay.
    pub lossless: bool,
    /// The share of the route keys this process follows, told to every plugin before its first note. A record
    /// whose key another partition owns reaches no worker; `Route::All` records reach every one. The whole
    /// (`0/1`) is what a process on its own follows.
    pub partition: Partition,
}

/// What a plugin's workers are told besides the records.
#[derive(Debug, Clone, Copy)]
pub enum Step {
    /// Notes were extracted; `failed` is the first transaction of the batch the reducer failed on.
    Flush {
        /// Where the first reducer error of the batch is, if there was one.
        failed: Option<At>,
    },
    /// The pending state's time moved to `block`, whose timestamp is `ts`.
    Time {
        /// The block.
        block: u64,
        /// Its timestamp, seconds.
        ts: u64,
    },
    /// Pending was replaced by the sealed state.
    RolledBack,
    /// The state is not to be trusted from the commit's position on.
    Doubt,
    /// The doubt is over.
    Settled,
}

/// Where a step is in the stream.
#[derive(Debug, Clone, Copy)]
pub struct Cx {
    /// The commit's position.
    pub at: At,
    /// The number the flush was given for its end to end verdict, if its transactions came by a shred.
    pub flush: Option<u64>,
    /// Since when the state is suspect, if it is: what each consumer is told with the commit.
    pub suspect: Option<At>,
}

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

/// A plugin as the host calls it, with the plugin's own types erased: [`Slot`] makes one of any
/// `P: Plugin<D>`. Every call is on the pending thread and none may wait for anything.
pub trait Hosted<D: Dapp>: Send + 'static {
    /// Whether the run must stop rather than go on without the plugin's workers.
    fn critical(&self) -> bool;
    /// How many messages a worker's queue holds.
    fn worker_queue(&self) -> usize;
    /// Whether the plugin has a tap, with or without a file.
    fn tapped(&self) -> bool;
    /// The file of the plugin's feed and the run its writer began, when it has one.
    fn feed(&self) -> Option<(PathBuf, u64)>;
    /// The same with the full set written beside it, when the plugin has one.
    fn full_feed(&self) -> Option<FullFeed<D>>;
    /// Starts the workers and hands them everything `state` holds.
    fn start(
        &mut self,
        state: &D::State,
        live: &Arc<Live>,
        effects: &Arc<Dispatch>,
        lossless: bool,
        partition: Partition,
    ) -> eyre::Result<()>;
    /// A transaction was applied.
    fn note(&mut self, tx: &TxView<'_, D>);
    /// Extracts what the step needs and hands the workers its frames, ending with a commit.
    fn publish(&mut self, state: &D::State, step: Step, cx: Cx);
    /// Rebuilds the workers that fell behind and have room again, sending them `suspect` if the state is.
    fn recover(&mut self, state: &D::State, at: At, suspect: Option<At>);
    /// A block above every one so far starts.
    fn block_starts(&mut self, block: u64, doubt: Option<At>);
    /// A block sealed.
    fn sealed(&mut self, block: u64);
    /// The first worker whose thread ended, if one did.
    fn dead(&self) -> Option<usize>;
    /// Copies the sink's counts to what the status line reads.
    fn sync(&self);
    /// Ends the workers and the consumer and adds what they did to `into`.
    fn finish(self: Box<Self>, into: &mut Totals);
    /// For reaching the plugin's own type.
    fn as_any(&mut self) -> &mut dyn Any;
}

/// A plugin's feed that has a full set: where its ring is, the run its writer began, the partition it follows, and how
/// the sealed side writes the full set beside it.
#[allow(
    missing_debug_implementations,
    reason = "the full set need not be Debug"
)]
pub struct FullFeed<D: Dapp> {
    /// The ring's file.
    pub path: PathBuf,
    /// The run its writer began.
    pub run: u64,
    /// The share of the keys the process follows, which the ring carries.
    pub partition: Partition,
    /// Writes the full set.
    pub full: Arc<dyn FullSet<D>>,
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

/// The host: owned by the follow loop.
#[allow(
    missing_debug_implementations,
    reason = "it holds the plugins, which need not be Debug"
)]
pub struct Host<D: Dapp> {
    slots: Vec<Box<dyn Hosted<D>>>,
    /// What the plugins may believe of the pending state: the doubt a reducer error not yet confirmed by a seal
    /// or put right by a rollback leaves, and what a cause the run went on past condemns it to.
    trust: Trust,
    batch: Batch,
    live: Arc<Live>,
    /// What the last transaction touched, drained from the dapp once for every plugin.
    touched: D::Touched,
    detect: Histogram,
    /// The end to end verdicts taken from `live.verdicts`, and how many flushes were numbered for it.
    verdict: Histogram,
    flushes: u64,
    /// The highest block the slots were told started.
    highest: Option<u64>,
    rollbacks: u64,
    /// Times the state became suspect: one count for the run, not one for each plugin's workers.
    suspect_periods: u64,
}

impl<D: Dapp> Host<D> {
    /// Turns reporting on in `d` (the pending copy) and starts the plugins with everything it holds. At most one
    /// plugin may have a tap: [`Live`] keeps one set of feed counters, which every slot's `sync` overwrites.
    pub fn start(
        mut plugins: Vec<Box<dyn Hosted<D>>>,
        options: &HostOptions,
        d: &mut D,
    ) -> eyre::Result<Self> {
        eyre::ensure!(
            plugins.iter().filter(|plugin| plugin.tapped()).count() <= 1,
            "more than one plugin has a tap: the feed's counters are one set for the run"
        );
        // The verdict ring, once: as deep as the deepest worker queue (see `verdict`).
        let deepest = plugins.iter().map(|p| p.worker_queue()).max().unwrap_or(0);
        let live = Arc::new(Live {
            feed: plugins.iter().any(|plugin| plugin.feed().is_some()),
            verdicts: Verdicts::new(deepest),
            ..Live::default()
        });
        let effects = Arc::new(Dispatch::new(
            options.effects.clone(),
            Arc::clone(&live),
            options.block,
        ));
        d.report_touched(true);
        for plugin in &mut plugins {
            plugin.start(
                d.state(),
                &live,
                &effects,
                options.lossless,
                options.partition,
            )?;
            plugin.sync();
        }
        Ok(Self {
            slots: plugins,
            trust: Trust::default(),
            batch: Batch::new(options.batch),
            live,
            touched: D::Touched::default(),
            detect: Histogram::default(),
            verdict: Histogram::default(),
            flushes: 0,
            highest: None,
            rollbacks: 0,
            suspect_periods: 0,
        })
    }

    /// Before a pending transaction of `block` is applied: the transactions noted so far that are of another
    /// block are published now, from the state as it is, which the new block's time has not reached. A batch
    /// is never of two blocks. A block above the last the feed's index holds is recorded there.
    pub fn before_tx(&mut self, d: &D, block: u64) {
        if !self.batch.is_empty() && self.batch.block() != block {
            self.publish_noted(d.state());
        }
        // After that flush, so that the entry's place is after every frame of the blocks before it, and the
        // doubt is the one those frames left. Seal, time-moved, settled and rollback frames never come here.
        self.block_starts(block);
    }

    /// After one pending transaction: notes what it touched. When this makes `batch` transactions, they are
    /// published. `failed`: the transaction had a reducer error. `received`: when the shred that carried it
    /// arrived.
    pub fn note_tx(
        &mut self,
        d: &mut D,
        tx: &TxLogs,
        failed: bool,
        at: At,
        received: Option<Instant>,
    ) {
        let began = Instant::now();
        if failed {
            let told = self.trust.failed(at);
            self.count_period(told);
        }
        d.take_touched_into(&mut self.touched);
        let view = TxView {
            at,
            logs: tx,
            touched: &self.touched,
            failed,
        };
        for slot in &mut self.slots {
            slot.note(&view);
        }
        if self.batch.note(began, received, at, failed) {
            self.publish_noted(d.state());
        }
        self.detect.record(began.elapsed());
    }

    /// Publishes what was noted since the last flush. The loop calls it when no more transactions are ready,
    /// before a seal and before the block's time moves; not before a rollback, which drops what was noted.
    pub fn flush(&mut self, d: &D) {
        if self.batch.is_empty() {
            return;
        }
        let began = Instant::now();
        self.publish_noted(d.state());
        self.detect.record(began.elapsed());
    }

    /// How many transactions are noted and not published.
    pub const fn pending_notes(&self) -> usize {
        self.batch.len()
    }

    fn publish_noted(&mut self, state: &D::State) {
        let (at, received, failed) = self.batch.begin_flush();
        let flush = received.map(|received| {
            self.flushes += 1;
            self.live
                .verdicts
                .begin(self.flushes, received, &mut self.verdict);
            self.flushes
        });
        let cx = Cx {
            at,
            flush,
            suspect: self.trust.suspect(),
        };
        for slot in &mut self.slots {
            slot.publish(state, Step::Flush { failed }, cx);
        }
        self.batch.end_flush(Instant::now());
        self.recover(state, at, self.trust.suspect());
    }

    /// The pending state's time moved at a seal, to the block `at` whose timestamp is `ts`.
    pub fn time_moved(&mut self, d: &D, at: At, ts: u64) {
        // A seal of a block above every one the index holds is a block pending saw no transaction of: its time
        // move below is newer than the sealed state of the block before, so the cut goes before it. A seal
        // behind a newer entry (pending is ahead) makes none.
        self.block_starts(at.block);
        let cx = self.cx(at);
        for slot in &mut self.slots {
            slot.publish(
                d.state(),
                Step::Time {
                    block: at.block,
                    ts,
                },
                cx,
            );
        }
        self.recover(d.state(), at, self.trust.suspect());
    }

    /// Block `block` sealed, and pending agreed with it: what pending did before it is confirmed.
    pub fn sealed(&mut self, d: &D, block: u64) {
        self.sealed_through(d, block, block);
    }

    /// Block `block` sealed and pending agreed with it, when the sealed side's own checks have come as far as
    /// `cleared`: a doubt is over only once they passed the block it began at.
    pub fn sealed_through(&mut self, d: &D, block: u64, cleared: u64) {
        for slot in &mut self.slots {
            slot.sealed(block);
        }
        if self.trust.sealed_through(cleared) == Told::Settled {
            let cx = self.cx(At { block, tx: 0 });
            for slot in &mut self.slots {
                slot.publish(d.state(), Step::Settled, cx);
            }
        }
    }

    /// The run ended on a cause at `at` that the state's own errors did not announce: the state is suspect from
    /// there for good. Nothing is done when it already is.
    pub fn stopped(&mut self, d: &D, at: At) {
        let told = self.trust.stopped(at);
        self.tell(d, told);
    }

    /// The run goes on past a cause at `at`: the state is suspect from there for good, whatever the sealed
    /// side's checks come to, and again after every rollback. Only the first cause counts.
    pub fn condemned(&mut self, d: &D, at: At) {
        let told = self.trust.condemned(at);
        self.tell(d, told);
    }

    /// The sealed side ended before it answered a rollback: pending's state is a stand-in, and nothing is
    /// published from it ([`Host::may_publish`]).
    pub fn rollback_lost(&mut self) {
        self.trust.rolled_back(false);
    }

    /// Whether anything may be published from pending's state: false after [`Host::rollback_lost`].
    pub const fn may_publish(&self) -> bool {
        self.trust.may_publish()
    }

    /// Counts a doubt that began (a rollback that begins it again in a condemned run is the same period).
    fn count_period(&mut self, told: Told) {
        if matches!(told, Told::Suspect(_)) {
            self.suspect_periods += 1;
            self.live.suspect_periods.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Tells the workers of a doubt that began.
    fn tell(&mut self, d: &D, told: Told) {
        let Told::Suspect(at) = told else {
            return;
        };
        self.count_period(told);
        let cx = self.cx(at);
        for slot in &mut self.slots {
            slot.publish(d.state(), Step::Doubt, cx);
        }
    }

    /// Pending was replaced by the sealed state. A doubt ends with the state it was about, so the workers and the tap
    /// are told it settled; but a condemned run's doubt outlives a rollback (the restored state is as spoiled by
    /// the cause), and then they are told it again at the cause, after the settling, and the consumer, whose
    /// commits carry the doubt in force, is told no settling at all.
    pub fn rolled_back(&mut self, d: &D, at: At) {
        self.trust.rolled_back(true);
        let cx = self.cx(at);
        for slot in &mut self.slots {
            slot.publish(d.state(), Step::RolledBack, cx);
        }
        // The plugins took what was noted and not published into the republish.
        self.batch.clear();
        self.rollbacks += 1;
        // A worker rebuilt here is sent the doubt that is in force, as the others were.
        self.recover(d.state(), at, self.trust.suspect());
    }

    /// A step that is not a flush of notes: at `at`, from no shred, with the doubt in force.
    const fn cx(&self, at: At) -> Cx {
        Cx {
            at,
            flush: None,
            suspect: self.trust.suspect(),
        }
    }

    fn block_starts(&mut self, block: u64) {
        // The taps ignore a block that is not above the last, so a call for it is only the cost of the calls.
        if self.highest.is_some_and(|highest| block <= highest) {
            return;
        }
        self.highest = Some(block);
        let doubt = self.trust.suspect();
        for slot in &mut self.slots {
            slot.block_starts(block, doubt);
        }
    }

    /// Workers that fell behind and have room again are rebuilt; the sinks' counts are copied to the status line.
    fn recover(&mut self, state: &D::State, at: At, suspect: Option<At>) {
        for slot in &mut self.slots {
            slot.sync();
            slot.recover(state, at, suspect);
        }
    }

    /// The counters the status line reads while the run goes on.
    pub fn live(&self) -> Arc<Live> {
        Arc::clone(&self.live)
    }

    /// The feeds that have a full set, one for each plugin that has one.
    pub(crate) fn full_feeds(&self) -> Vec<FullFeed<D>> {
        self.slots
            .iter()
            .filter_map(|slot| slot.full_feed())
            .collect()
    }

    /// The first worker whose thread ended, of a plugin the run cannot go on without: its output stopped, and
    /// nothing brings it back. Of another plugin the death is counted and logged as it is found (`Live::dead`), and
    /// the run goes on.
    pub fn dead(&self) -> Option<usize> {
        self.slots
            .iter()
            .filter(|slot| slot.critical())
            .find_map(|slot| slot.dead())
    }

    /// Reads something off every worker of the plugin `P`, in order, waiting for the threads to take what
    /// the loop has sent them. Nothing when the host runs no such plugin.
    pub fn probe<P: Plugin<D>, T: Send + 'static>(
        &mut self,
        read: impl Fn(&P::Worker) -> T + Send + Sync + Clone + 'static,
    ) -> Vec<T>
    where
        P::Record: Clone,
    {
        let mut found = Vec::new();
        for slot in &mut self.slots {
            if let Some(slot) = slot.as_any().downcast_mut::<Slot<D, P>>() {
                found.extend(slot.probe(read.clone()));
            }
        }
        found
    }

    /// Ends the host on the pending state. Notes can remain only when the loop broke off between two
    /// transactions of a step: they are of transactions applied to a state that stands, so their verdicts are
    /// published as any. If the sealed side ended the run on a cause (`stopped`), pending may have seen nothing
    /// wrong, or ahead of the sealed side's check: the state is not to be trusted from there, and nothing will
    /// settle it.
    pub fn end(mut self, pending: &D, stopped: Option<At>) -> HostReport {
        // Not after a rollback that did not complete: `pending` is then a stand-in (see `Host::rollback_lost`)
        // and what is noted is dropped, not published from it.
        if self.may_publish() {
            self.flush(pending);
        }
        if let Some(at) = stopped {
            self.stopped(pending, at);
        }
        self.finish()
    }

    /// Ends the host: the workers and then the consumers take what is queued, and the counts are returned.
    pub fn finish(self) -> HostReport {
        self.finish_with(Totals::default()).0
    }

    /// [`Host::finish`], and each worker, once it has taken everything, writes its end output under `out`
    /// (`Worker::finish`). The run is not over when one could not: every worker is still ended and the
    /// consumers still take what is queued, and the error names each that failed. Only a replay ends this way:
    /// a live run's workers write what they raise through the consumer, as they go.
    pub fn finish_into(self, out: &Path) -> eyre::Result<HostReport> {
        let (report, failed) = self.finish_with(Totals {
            out: Some(out.to_path_buf()),
            ..Totals::default()
        });
        eyre::ensure!(
            failed.is_empty(),
            "ending the workers under {}: {}",
            out.display(),
            failed.join("; ")
        );
        Ok(report)
    }

    fn finish_with(mut self, mut totals: Totals) -> (HostReport, Vec<String>) {
        for slot in std::mem::take(&mut self.slots) {
            slot.finish(&mut totals);
        }
        let Totals {
            mut report,
            check,
            publish,
            out: _,
            failed,
        } = totals;
        (
            report.flushes,
            report.max_batch,
            report.batch_delay,
            report.shred_to_detected,
        ) = self.batch.figures();
        report.batch = self.batch.size() as u64;
        report.rollbacks_republished = self.rollbacks;
        report.suspect_periods = self.suspect_periods;
        report.detect = self.detect.summary();
        report.publish = publish.summary();
        report.check = check.summary();
        self.live.verdicts.drain(&mut self.verdict);
        report.shred_to_verdict = self.verdict.summary();
        report.late_verdicts = self.live.verdicts.late();
        (report, failed)
    }
}
