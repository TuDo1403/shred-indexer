//! A [`Snapshot`] as Prometheus text (format 0.0.4), written by hand: no metrics crate, nothing to keep in
//! step with the run but the table in `tests/metrics.rs`, which lists every name and type.
//!
//! A metric that can go backwards across two scrapes (a value that is stored, not added to, or reset at a
//! reconnect) is a gauge; only counters that are added to for the life of the process end in `_total`.

use std::fmt::Write;

use crate::status::{PluginDrops, ServiceFigures, Snapshot};

/// The `le` bounds of the latency histogram, in microseconds: powers of two from 8 µs to about 4 s.
const BOUNDS_US: std::ops::RangeInclusive<u32> = 3..=22;

/// Writes `# HELP`, `# TYPE` and the samples.
struct Out(String);

impl Out {
    fn family(&mut self, name: &str, kind: &str, help: &str) {
        let _ = write!(self.0, "# HELP {name} {help}\n# TYPE {name} {kind}\n");
    }

    fn one(&mut self, name: &str, kind: &str, help: &str, value: u64) {
        self.family(name, kind, help);
        let _ = writeln!(self.0, "{name} {value}");
    }

    fn counter(&mut self, name: &str, help: &str, value: u64) {
        self.one(name, "counter", help, value);
    }

    fn gauge(&mut self, name: &str, help: &str, value: u64) {
        self.one(name, "gauge", help, value);
    }
}

/// Whole microseconds as seconds, exactly: `8` is `0.000008`.
fn seconds(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

/// The text of `snapshot`. Every metric is always there, zero when the run has not said yet: a series
/// that appears late would be a gap in a graph.
// A flat table, one line per metric: splitting it would only hide the list the name test checks.
#[allow(clippy::too_many_lines)]
pub fn render(snapshot: &Snapshot) -> String {
    let mut m = Out(String::with_capacity(16 * 1024));
    let t = snapshot.ticked.as_deref();
    let d = t.map(|t| &t.drive);
    let o = d.map(|d| d.orderer).unwrap_or_default();
    let log = snapshot.log.unwrap_or_default();
    let (stopped, condemned) = (snapshot.stopped, snapshot.condemned);

    m.family(
        "shred_indexer_build_info",
        "gauge",
        "Always 1; the labels say which build this is.",
    );
    let _ = writeln!(
        m.0,
        "shred_indexer_build_info{{version=\"{}\",contracts_tag=\"{}\"}} 1",
        env!("CARGO_PKG_VERSION"),
        snapshot.contracts_label
    );
    m.gauge(
        "shred_indexer_uptime_seconds",
        "Seconds since the status was made.",
        snapshot.uptime_secs,
    );
    m.gauge(
        "shred_indexer_ticked_age_seconds",
        "Seconds since the pending thread last copied its figures; large means the pending thread is stuck. 0 before the first copy.",
        snapshot.ticked_age.map_or(0, |age| age.as_secs()),
    );
    m.counter(
        "shred_indexer_stream_malformed_total",
        "Stream frames that carried a shred notification that did not parse.",
        snapshot.malformed,
    );
    m.counter(
        "shred_indexer_stream_rpc_errors_total",
        "Stream frames carrying a JSON-RPC error.",
        snapshot.rpc_errors,
    );
    m.counter(
        "shred_indexer_stream_first_copies_total",
        "First shreds that repeat one already held.",
        snapshot.first_copies,
    );
    m.counter(
        "shred_indexer_stream_first_copies_differing_total",
        "Of those, the ones whose content differs from the copy they repeat.",
        snapshot.first_copies_differing,
    );
    m.counter(
        "shred_indexer_stream_missing_state_changes_total",
        "Shreds that came without stateChanges in a run that reads them (their marks are given up); 0 in a run that does not.",
        snapshot.missing_state_changes,
    );
    m.counter(
        "shred_indexer_stream_gaps_total",
        "Gaps in the shred stream. Up to five seconds old.",
        d.map_or(0, |d| d.stream_gaps),
    );
    m.gauge("shred_indexer_stream_connection_bytes", "Text bytes received on the current connection; it is reset at every connect, so it is a gauge.", snapshot.connection_bytes);
    m.gauge(
        "shred_indexer_since_shred_seconds",
        "Seconds since any shred arrived. Up to five seconds old.",
        d.map_or(0, |d| d.seconds_since_shred),
    );
    m.gauge("shred_indexer_since_sealed_seconds", "Seconds since the sealed side last took a block, to within one tick. Large while shreds arrive means the sealed node is behind or hung.", d.map_or(0, |d| d.seconds_since_sealed));
    m.counter(
        "shred_indexer_orderer_shred_txs_total",
        "Transactions taken from shreds into a buffer.",
        o.shred_txs,
    );
    m.counter(
        "shred_indexer_orderer_seals_from_shreds_total",
        "Blocks whose shreds matched their sealed receipts.",
        o.seals_from_shreds,
    );
    m.counter(
        "shred_indexer_orderer_seals_from_receipts_total",
        "Blocks applied from their sealed receipts.",
        o.seals_from_receipts,
    );
    m.counter(
        "shred_indexer_orderer_rollbacks_total",
        "Blocks whose pending transactions had to be undone.",
        o.rollbacks,
    );
    m.counter(
        "shred_indexer_orderer_completed_blocks_total",
        "Blocks whose receipts came before their last shreds and pending held a clean prefix.",
        o.completed_blocks,
    );
    m.counter(
        "shred_indexer_orderer_broken_blocks_total",
        "Blocks whose shred sequence was not contiguous.",
        o.broken_blocks,
    );
    m.counter(
        "shred_indexer_orderer_timestamp_mismatches_total",
        "Blocks that matched in logs and differed in timestamp.",
        o.timestamp_mismatches,
    );
    m.counter(
        "shred_indexer_blocks_sealed_total",
        "Sealed blocks the loop took.",
        d.map_or(0, |d| d.blocks),
    );
    m.gauge(
        "shred_indexer_pending_tip_block",
        "The block pending is in.",
        d.map_or(0, |d| d.pending_tip),
    );
    m.gauge(
        "shred_indexer_next_sealed_block",
        "The next block to seal.",
        d.map_or(0, |d| d.next_sealed),
    );
    m.gauge(
        "shred_indexer_cleared_block",
        "The last block whose causes passed the sealed side's checks.",
        snapshot.cleared,
    );
    m.gauge(
        "shred_indexer_stopped",
        "1 when the run stopped on a cause.",
        u64::from(stopped.is_some()),
    );
    m.gauge(
        "shred_indexer_stopped_block",
        "The block the run stopped at; 0 when it did not.",
        stopped.map_or(0, |s| s.0),
    );
    m.gauge(
        "shred_indexer_condemned",
        "1 when the run went on past a cause: its state is not one to start from.",
        u64::from(condemned.is_some()),
    );
    m.gauge(
        "shred_indexer_condemned_block",
        "The block of the first cause the run went on past; 0 when none.",
        condemned.map_or(0, |c| c.0),
    );
    m.gauge(
        "shred_indexer_sealed_backlog_messages",
        "Messages waiting for the sealed side. Up to five seconds old.",
        t.map_or(0, |t| t.sealed_backlog as u64),
    );
    m.gauge(
        "shred_indexer_sealed_backlog_max_messages",
        "The most messages that ever waited for the sealed side.",
        t.map_or(0, |t| t.sealed_backlog_max),
    );
    m.counter(
        "shred_indexer_pending_errors_total",
        "Transactions a shred carried that pending could not apply.",
        t.map_or(0, |t| t.pending_errors),
    );
    m.counter(
        "shred_indexer_fetch_timeouts_total",
        "Sealed fetch requests given up after their timeout.",
        d.map_or(0, |d| d.fetch_timeouts),
    );
    m.counter(
        "shred_indexer_fetch_errors_total",
        "Failed sealed fetch requests, timeouts included.",
        d.map_or(0, |d| d.fetch_errors),
    );
    m.gauge(
        "shred_indexer_fetch_stalled_max_seconds",
        "The longest one block took from its first request to its arrival.",
        d.map_or(0, |d| d.stalled_seconds_max),
    );
    m.counter(
        "shred_indexer_log_written_total",
        "Blocks the event log appended.",
        log.written,
    );
    m.counter(
        "shred_indexer_log_dropped_total",
        "Blocks the event log did not take: its queue was full or it had stopped.",
        log.dropped,
    );
    m.counter(
        "shred_indexer_log_skipped_known_total",
        "Blocks not written because the log already ends at or after them.",
        log.skipped_known,
    );
    m.counter(
        "shred_indexer_log_segments_sealed_total",
        "Segments the event log sealed.",
        log.segments_sealed,
    );
    m.counter(
        "shred_indexer_log_gaps_total",
        "Times a block did not continue the log.",
        log.gaps,
    );
    m.gauge(
        "shred_indexer_log_failed",
        "1 when the event log writer hit an I/O error and stopped.",
        u64::from(log.failed),
    );
    // A series of each plugin from the start, all three beside each other: an alert rule adds the three
    // counters of one plugin, and one that lacked a series would be dropped from the sum.
    for (name, help, field) in [
        (
            "shred_indexer_monitor_queue_overflows_total",
            "Messages dropped because the plugin's consumer queue was full.",
            (|d| d.queue_overflows) as fn(&PluginDrops) -> u64,
        ),
        (
            "shred_indexer_monitor_shard_overflows_total",
            "Updates dropped because a worker of the plugin had a full queue.",
            |d| d.shard_overflows,
        ),
        (
            "shred_indexer_monitor_shard_resets_total",
            "Times a worker of the plugin that had fallen behind was rebuilt.",
            |d| d.shard_resets,
        ),
    ] {
        m.family(name, "counter", help);
        for drops in &snapshot.drops {
            let _ = writeln!(
                m.0,
                "{name}{{plugin=\"{}\"}} {}",
                drops.plugin,
                field(drops)
            );
        }
    }
    m.counter(
        "shred_indexer_monitor_suspect_periods_total",
        "Times the state became suspect, counted once whatever the number of plugins.",
        snapshot.suspect_periods,
    );
    // An alert that clears is no series: a cleared one has nothing to say, and the rules that page on the
    // gauge are `== 1` for the labels they name. `severity` is `Page` or `Warn`, as `alerts.jsonl` writes it.
    m.family(
        "shred_indexer_alert",
        "gauge",
        "1 for each alert a plugin has on, by name, subject and severity; the series is gone when the alert clears.",
    );
    for (name, subject, severity) in &snapshot.alerts {
        let _ = writeln!(
            m.0,
            "shred_indexer_alert{{name=\"{name}\",subject=\"{subject}\",severity=\"{severity:?}\"}} 1"
        );
    }
    // A series for each plugin that is not critical from the start, so that `increase` sees a first death.
    m.family(
        "shred_indexer_plugin_dead_total",
        "counter",
        "Workers of a plugin that is not critical that died: the run goes on without them until it is restarted.",
    );
    for (plugin, dead) in &snapshot.plugins_dead {
        let _ = writeln!(
            m.0,
            "shred_indexer_plugin_dead_total{{plugin=\"{plugin}\"}} {dead}"
        );
    }
    m.counter(
        "shred_indexer_feed_frames_total",
        "Frames written to the feed's ring; 0 without a feed.",
        snapshot.feed_frames,
    );
    m.counter(
        "shred_indexer_feed_words_total",
        "Eight-byte words written to the feed's ring, frames and padding.",
        snapshot.feed_words,
    );
    m.counter(
        "shred_indexer_feed_lost_total",
        "Updates the feed could not carry: readers stop at the marker that took their place.",
        snapshot.feed_lost,
    );
    m.counter(
        "shred_indexer_feed_full_written_total",
        "Full sets the sealed side wrote beside the feed's ring, for readers that start late.",
        snapshot.feed_full_written,
    );
    m.counter(
        "shred_indexer_feed_full_skipped_total",
        "Full-set writes skipped because the one before was still running.",
        snapshot.feed_full_skipped,
    );
    m.counter(
        "shred_indexer_feed_full_failures_total",
        "Full-set writes that failed.",
        snapshot.feed_full_failures,
    );
    m.gauge(
        "shred_indexer_feed_full_block",
        "The block of the last full set written; 0 before the first. Far behind the sealed block: readers that start late wait.",
        snapshot.feed_full_block,
    );
    m.gauge(
        "shred_indexer_monitor_dead",
        "1 when a critical plugin's worker thread ended.",
        t.map_or(0, |t| u64::from(t.critical_dead.is_some())),
    );
    // The dapp's own gauges: up to five seconds old.
    let figures = t.map_or(&[][..], |t| &t.figures);
    for &(name, help, value) in figures {
        m.gauge(name, help, value);
    }
    m.counter(
        "shred_indexer_snapshot_failures_total",
        "Periodic snapshot writes that failed.",
        snapshot.snapshot_failures,
    );
    m.counter(
        "shred_indexer_history_snapshot_failures_total",
        "History snapshot writes that failed.",
        snapshot.history_snapshot_failures,
    );
    // The dapp's own gauges of the last state the periodic snapshot copied: as old as that snapshot.
    for &(name, help, value) in &snapshot.audit {
        m.gauge(name, help, value);
    }
    // Those the tick and the audit have not given yet are 0, not absent: a series that appears late is a gap.
    for &(name, help, _) in &snapshot.silent {
        if !figures.iter().chain(&snapshot.audit).any(|g| g.0 == name) {
            m.gauge(name, help, 0);
        }
    }
    m.gauge(
        "shred_indexer_accounts_checked_block",
        "The block that state is of; 0 before the first check.",
        snapshot.checked_block,
    );
    service(&mut m, snapshot);
    latency(&mut m, d);
    m.0
}

/// What `serve` adds to a run's figures: its phase and its companion threads.
fn service(m: &mut Out, snapshot: &Snapshot) {
    let s = snapshot.service;
    m.gauge(
        "shred_indexer_importing",
        "1 while the chain's state is being imported.",
        s.importing,
    );
    m.gauge(
        "shred_indexer_parked",
        "1 while the service is parked after a stop on a cause: alive, running nothing. /healthz says why.",
        s.parked,
    );
    m.counter(
        "shred_indexer_reimports_total",
        "Imports of the chain's state this process made after a stop on a cause (RECOVERY__REIMPORT). Each is also logged at error.",
        s.reimports,
    );
    // None of the three is published where there is no history service: a series that is 0 for ever there would read as
    // a service that never opens.
    if let Some(serving) = s.history_serving {
        m.gauge(
            "shred_indexer_history_serving",
            "1 once the account history service answers requests; 0 while its port refuses them: it waits to open \
             what it reads, or, for good, its refresher thread did not start.",
            serving,
        );
        m.counter(
            "shred_indexer_history_refresh_failures_total",
            "Refreshes of what the account history service reads that failed; it answers from the set of the last \
             good one meanwhile.",
            s.history_refresh_failures,
        );
        m.counter(
            "shred_indexer_history_internal_errors_total",
            "Reads of the account history service that failed internally (a 500): its own failure, not the caller's, \
             such as a sealed segment, the index or an anchor that does not read, or a read that panicked; the list is \
             in docs/operations.md, section 16. The count of errors.internal in /v1/status; an answer of 500 is also \
             logged at warn.",
            s.history_internal_errors,
        );
    }
    if s.index_runs {
        index(m, s);
    }
}

/// The index builder's figures: what a process that runs the engine's `serve` and one that only builds the index both
/// say of the builder, from this one function.
fn index(m: &mut Out, s: ServiceFigures) {
    m.counter(
        "shred_indexer_index_passes_total",
        "Passes the index builder finished.",
        s.index_passes,
    );
    m.counter(
        "shred_indexer_index_failures_total",
        "Passes the index builder could not finish, or finished with a part of it failed (the builder's log says \
         which); it tries again at the next one.",
        s.index_failures,
    );
    m.gauge(
        "shred_indexer_index_covered_block",
        "The highest block the account index covers; 0 before the first pass.",
        s.index_covered_block,
    );
}

/// What a process that only builds the index says at `/metrics`: the builder's figures and nothing else.
pub(crate) fn render_index(figures: ServiceFigures) -> String {
    let mut m = Out(String::new());
    index(&mut m, figures);
    m.0
}

/// The shred-to-applied histogram: the 256 internal buckets folded to the `le` bounds above. A bucket that
/// straddles a bound counts above it, so a figure read from here is never lower than the truth.
fn latency(m: &mut Out, d: Option<&crate::drive::DriveTick>) {
    let name = "shred_indexer_shred_to_applied_seconds";
    m.family(name, "histogram", "Seconds from a shred's arrival to its transactions applied, cumulative. Up to five seconds old.");
    let buckets: Vec<(u64, u64)> = d.map(|d| d.applied.buckets().collect()).unwrap_or_default();
    for k in BOUNDS_US {
        let bound = 1u64 << k;
        let n: u64 = buckets
            .iter()
            .filter(|(upper, _)| *upper <= bound)
            .map(|b| b.1)
            .sum();
        let _ = writeln!(m.0, "{name}_bucket{{le=\"{}\"}} {n}", seconds(bound));
    }
    let count: u64 = buckets.iter().map(|b| b.1).sum();
    let _ = writeln!(m.0, "{name}_bucket{{le=\"+Inf\"}} {count}");
    let _ = writeln!(
        m.0,
        "{name}_sum {}",
        seconds(d.map_or(0, |d| d.applied.sum_us()))
    );
    let _ = writeln!(m.0, "{name}_count {count}");
}
