//! The metrics text: its names and types are an interface, so one table lists them all. The dapp's six gauges are
//! named by the glue (`GAUGES`) and read from there, so a name changed in the glue fails `FAMILIES` here.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use rise_engine::{
    drive::DriveTick,
    latency::Histogram,
    metrics::render,
    status::{PluginDrops, ServiceFigures, Snapshot, Status, Ticked},
};
use risex_indexer::glue::{
    GAUGES, MARKETS, NEGATIVE_EQUITY, RULES_BROKEN, RULES_UNKNOWN, UNKNOWN, WITHOUT_MARK,
};

/// A status that no run has attached to yet already says which contracts the reducer implements.
#[test]
fn a_status_not_yet_attached_renders_the_contracts_tag() {
    let status = Status::new(Arc::default(), "v0.1.31");
    let text = render(&status.read());
    assert!(text.contains("contracts_tag=\"v0.1.31\"} 1"), "{text}");
}

/// Every metric the service exposes. Renaming one breaks a dashboard and a rule: do it on purpose, here.
const FAMILIES: &[(&str, &str)] = &[
    ("shred_indexer_build_info", "gauge"),
    ("shred_indexer_uptime_seconds", "gauge"),
    ("shred_indexer_ticked_age_seconds", "gauge"),
    ("shred_indexer_stream_malformed_total", "counter"),
    ("shred_indexer_stream_rpc_errors_total", "counter"),
    ("shred_indexer_stream_first_copies_total", "counter"),
    (
        "shred_indexer_stream_first_copies_differing_total",
        "counter",
    ),
    (
        "shred_indexer_stream_missing_state_changes_total",
        "counter",
    ),
    ("shred_indexer_stream_gaps_total", "counter"),
    ("shred_indexer_stream_connection_bytes", "gauge"),
    ("shred_indexer_since_shred_seconds", "gauge"),
    ("shred_indexer_since_sealed_seconds", "gauge"),
    ("shred_indexer_orderer_shred_txs_total", "counter"),
    ("shred_indexer_orderer_seals_from_shreds_total", "counter"),
    ("shred_indexer_orderer_seals_from_receipts_total", "counter"),
    ("shred_indexer_orderer_rollbacks_total", "counter"),
    ("shred_indexer_orderer_completed_blocks_total", "counter"),
    ("shred_indexer_orderer_broken_blocks_total", "counter"),
    (
        "shred_indexer_orderer_timestamp_mismatches_total",
        "counter",
    ),
    ("shred_indexer_blocks_sealed_total", "counter"),
    ("shred_indexer_pending_tip_block", "gauge"),
    ("shred_indexer_next_sealed_block", "gauge"),
    ("shred_indexer_cleared_block", "gauge"),
    ("shred_indexer_stopped", "gauge"),
    ("shred_indexer_stopped_block", "gauge"),
    ("shred_indexer_condemned", "gauge"),
    ("shred_indexer_condemned_block", "gauge"),
    ("shred_indexer_sealed_backlog_messages", "gauge"),
    ("shred_indexer_sealed_backlog_max_messages", "gauge"),
    ("shred_indexer_pending_errors_total", "counter"),
    ("shred_indexer_fetch_timeouts_total", "counter"),
    ("shred_indexer_fetch_errors_total", "counter"),
    ("shred_indexer_fetch_stalled_max_seconds", "gauge"),
    ("shred_indexer_log_written_total", "counter"),
    ("shred_indexer_log_dropped_total", "counter"),
    ("shred_indexer_log_skipped_known_total", "counter"),
    ("shred_indexer_log_segments_sealed_total", "counter"),
    ("shred_indexer_log_gaps_total", "counter"),
    ("shred_indexer_log_failed", "gauge"),
    ("shred_indexer_monitor_queue_overflows_total", "counter"),
    ("shred_indexer_monitor_shard_overflows_total", "counter"),
    ("shred_indexer_monitor_shard_resets_total", "counter"),
    ("shred_indexer_monitor_suspect_periods_total", "counter"),
    ("shred_indexer_monitor_dead", "gauge"),
    ("shred_indexer_alert", "gauge"),
    ("shred_indexer_plugin_dead_total", "counter"),
    ("shred_indexer_feed_frames_total", "counter"),
    ("shred_indexer_feed_words_total", "counter"),
    ("shred_indexer_feed_lost_total", "counter"),
    ("shred_indexer_feed_full_written_total", "counter"),
    ("shred_indexer_feed_full_skipped_total", "counter"),
    ("shred_indexer_feed_full_failures_total", "counter"),
    ("shred_indexer_feed_full_block", "gauge"),
    ("shred_indexer_markets", "gauge"),
    ("shred_indexer_markets_without_mark", "gauge"),
    ("shred_indexer_snapshot_failures_total", "counter"),
    ("shred_indexer_history_snapshot_failures_total", "counter"),
    ("shred_indexer_accounts_negative_equity", "gauge"),
    ("shred_indexer_accounts_unknown", "gauge"),
    ("shred_indexer_rules_broken", "gauge"),
    ("shred_indexer_rules_unknown", "gauge"),
    ("shred_indexer_accounts_checked_block", "gauge"),
    ("shred_indexer_importing", "gauge"),
    ("shred_indexer_parked", "gauge"),
    ("shred_indexer_reimports_total", "counter"),
    ("shred_indexer_history_serving", "gauge"),
    ("shred_indexer_history_refresh_failures_total", "counter"),
    ("shred_indexer_history_internal_errors_total", "counter"),
    ("shred_indexer_index_passes_total", "counter"),
    ("shred_indexer_index_failures_total", "counter"),
    ("shred_indexer_index_covered_block", "gauge"),
    ("shred_indexer_shred_to_applied_seconds", "histogram"),
];

/// A process with what not every one has: an index builder, and a history service that waits to open what it reads.
fn with_both() -> ServiceFigures {
    ServiceFigures {
        index_runs: true,
        history_serving: Some(0),
        ..ServiceFigures::default()
    }
}

/// What the text says: the `# TYPE` of each family, and its samples as (full name, labels, value).
struct Parsed {
    types: BTreeMap<String, String>,
    samples: Vec<(String, String, f64)>,
}

/// Reads `text` as the Prometheus text format: `# HELP` then `# TYPE` before the samples of a family, no
/// family twice, every sample a name, optional labels and a number.
fn parse(text: &str) -> Parsed {
    let mut types = BTreeMap::new();
    let mut helped = None::<String>;
    let mut samples = Vec::new();
    assert!(text.ends_with('\n'));
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# HELP ") {
            helped = Some(rest.split_once(' ').unwrap().0.to_owned());
        } else if let Some(rest) = line.strip_prefix("# TYPE ") {
            let (name, kind) = rest.split_once(' ').unwrap();
            assert_eq!(
                helped.as_deref(),
                Some(name),
                "TYPE without its HELP: {line}"
            );
            assert!(
                types.insert(name.to_owned(), kind.to_owned()).is_none(),
                "{name} twice"
            );
        } else {
            let (head, value) = line.rsplit_once(' ').unwrap();
            let (name, labels) = head
                .split_once('{')
                .map_or((head, ""), |(n, l)| (n, l.strip_suffix('}').unwrap()));
            let family = ["_bucket", "_sum", "_count"]
                .iter()
                .find_map(|suffix| {
                    name.strip_suffix(suffix)
                        .filter(|f| types.get(*f).is_some_and(|t| t == "histogram"))
                })
                .unwrap_or(name);
            assert!(types.contains_key(family), "sample before its TYPE: {line}");
            samples.push((name.to_owned(), labels.to_owned(), value.parse().unwrap()));
        }
    }
    Parsed { types, samples }
}

fn ticked(applied: Histogram) -> Ticked {
    Ticked {
        at: Instant::now(),
        drive: DriveTick {
            blocks: 7,
            pending_tip: 120,
            next_sealed: 118,
            orderer: rise_order::Stats {
                shred_txs: 5,
                rollbacks: 1,
                ..Default::default()
            },
            stream_gaps: 2,
            seconds_since_shred: 3,
            receipts_since_shreds: 0,
            applied,
            fetch_timeouts: 4,
            fetch_errors: 6,
            stalled_seconds_max: 9,
            seconds_since_sealed: 8,
        },
        sealed_backlog: 11,
        sealed_backlog_max: 12,
        pending_errors: 13,
        figures: vec![
            (MARKETS.0, MARKETS.1, 14),
            (WITHOUT_MARK.0, WITHOUT_MARK.1, 1),
        ],
        critical_dead: Some(0),
    }
}

#[test]
fn every_metric_is_listed_with_its_type() {
    let mut applied = Histogram::default();
    applied.record(Duration::from_micros(30));
    let snapshot = Snapshot {
        ticked: Some(Arc::new(ticked(applied))),
        ticked_age: Some(Duration::from_secs(2)),
        audit: vec![
            (NEGATIVE_EQUITY.0, NEGATIVE_EQUITY.1, 1),
            (UNKNOWN.0, UNKNOWN.1, 2),
            (RULES_BROKEN.0, RULES_BROKEN.1, 3),
            (RULES_UNKNOWN.0, RULES_UNKNOWN.1, 4),
        ],
        service: with_both(),
        ..Snapshot::default()
    };
    let got = parse(&render(&snapshot)).types;
    let want: BTreeMap<_, _> = FAMILIES
        .iter()
        .map(|(n, t)| ((*n).to_owned(), (*t).to_owned()))
        .collect();
    assert_eq!(got, want);
}

/// The dapp's six gauges are named by the dapp before any value of them exists: a scrape before the first tick and
/// the first audit shows each at 0, and a value, once there is one, replaces it and is not shown twice.
#[test]
fn a_snapshot_of_zeros_renders_every_metric() {
    let silent = GAUGES.map(|(name, help)| (name, help, 0)).to_vec();
    let snapshot = Snapshot {
        silent: silent.clone(),
        service: with_both(),
        ..Snapshot::default()
    };
    let parsed = parse(&render(&snapshot));
    assert_eq!(parsed.types.len(), FAMILIES.len());
    for (name, ..) in &silent {
        let values: Vec<_> = parsed.samples.iter().filter(|s| s.0 == *name).collect();
        assert_eq!(values.len(), 1, "{name}");
        assert_eq!(values[0].2, 0.0, "{name}");
    }
    let with_tick = Snapshot {
        ticked: Some(Arc::new(ticked(Histogram::default()))),
        ..snapshot
    };
    let parsed = parse(&render(&with_tick));
    let markets: Vec<_> = parsed
        .samples
        .iter()
        .filter(|s| s.0 == MARKETS.0)
        .map(|s| s.2)
        .collect();
    assert_eq!(markets, [14.0]);
    // No tick yet: the histogram is empty, and says so.
    let count = parse(&render(&Snapshot::default()))
        .samples
        .into_iter()
        .find(|s| s.0 == "shred_indexer_shred_to_applied_seconds_count")
        .unwrap();
    assert_eq!(count.2, 0.0);
}

/// The history service's three figures are published by a process that has the service, from its first scrape and at
/// 0 while it waits to open, and by no other: a series that is 0 for ever where there is no service would read as one
/// that never opens.
#[test]
fn the_history_figures_are_published_only_where_there_is_a_history_service() {
    let figures = |service| {
        let text = render(&Snapshot {
            service,
            ..Snapshot::default()
        });
        let parsed = parse(&text);
        let value = |name: &str| parsed.samples.iter().find(|s| s.0 == name).map(|s| s.2);
        (
            value("shred_indexer_history_serving"),
            value("shred_indexer_history_refresh_failures_total"),
            value("shred_indexer_history_internal_errors_total"),
        )
    };
    assert_eq!(figures(ServiceFigures::default()), (None, None, None));
    assert_eq!(figures(with_both()), (Some(0.0), Some(0.0), Some(0.0)));
    let serving = ServiceFigures {
        history_serving: Some(1),
        history_refresh_failures: 3,
        history_internal_errors: 2,
        ..ServiceFigures::default()
    };
    assert_eq!(figures(serving), (Some(1.0), Some(3.0), Some(2.0)));
}

/// The index builder's three figures are published by a process that has a builder, from its first scrape, and by no
/// other: the indexer beside an `index` process would otherwise show a series that is 0 for ever beside the builder's.
#[test]
fn the_index_figures_are_published_only_where_an_index_builder_runs() {
    let published = |service| {
        let types = parse(&render(&Snapshot {
            service,
            ..Snapshot::default()
        }))
        .types;
        [
            "shred_indexer_index_passes_total",
            "shred_indexer_index_failures_total",
            "shred_indexer_index_covered_block",
        ]
        .map(|name| types.contains_key(name))
    };
    assert_eq!(published(ServiceFigures::default()), [false; 3]);
    assert_eq!(published(with_both()), [true; 3]);
}

/// What a plugin dropped is labelled with the plugin, all three of its counters from the start, at 0: a rule that
/// adds the three of a plugin must find each of them. The suspect periods are the run's, one series for any number
/// of plugins.
#[test]
fn what_a_plugin_dropped_is_labelled_with_it() {
    let drops = |plugin, n| PluginDrops {
        plugin,
        queue_overflows: n,
        shard_overflows: 0,
        shard_resets: 0,
    };
    let snapshot = Snapshot {
        drops: vec![drops("funding", 0), drops("risk", 3)],
        suspect_periods: 2,
        ..Snapshot::default()
    };
    let parsed = parse(&render(&snapshot));
    for name in [
        "shred_indexer_monitor_queue_overflows_total",
        "shred_indexer_monitor_shard_overflows_total",
        "shred_indexer_monitor_shard_resets_total",
    ] {
        let series: Vec<_> = parsed
            .samples
            .iter()
            .filter(|s| s.0 == name)
            .map(|s| s.1.as_str())
            .collect();
        assert_eq!(
            series,
            [r#"plugin="funding""#, r#"plugin="risk""#],
            "{name}"
        );
    }
    let queue: Vec<_> = parsed
        .samples
        .iter()
        .filter(|s| s.0 == "shred_indexer_monitor_queue_overflows_total")
        .map(|s| s.2)
        .collect();
    assert_eq!(queue, [0.0, 3.0]);
    let suspect: Vec<_> = parsed
        .samples
        .iter()
        .filter(|s| s.0 == "shred_indexer_monitor_suspect_periods_total")
        .collect();
    assert_eq!(suspect.len(), 1);
    assert!(suspect[0].1.is_empty());
    assert_eq!(suspect[0].2, 2.0);
}

#[test]
fn the_histogram_is_cumulative_ends_at_its_count_and_has_a_sum() {
    let mut applied = Histogram::default();
    for us in [3, 9, 30, 30, 700, 5_000, 90_000, 9_000_000] {
        applied.record(Duration::from_micros(us));
    }
    let snapshot = Snapshot {
        ticked: Some(Arc::new(ticked(applied))),
        ..Snapshot::default()
    };
    let parsed = parse(&render(&snapshot));
    let name = "shred_indexer_shred_to_applied_seconds";
    let buckets: Vec<_> = parsed
        .samples
        .iter()
        .filter(|s| s.0 == format!("{name}_bucket"))
        .collect();
    assert!(buckets.windows(2).all(|w| w[0].2 <= w[1].2), "{buckets:?}");
    assert!(buckets.last().unwrap().1 == r#"le="+Inf""#);
    let value = |suffix: &str| {
        parsed
            .samples
            .iter()
            .find(|s| s.0 == format!("{name}{suffix}"))
            .unwrap()
            .2
    };
    assert_eq!(buckets.last().unwrap().2, 8.0);
    assert_eq!(value("_count"), 8.0);
    assert!(
        (value("_sum") - 9_095_772e-6).abs() < 1e-9,
        "{}",
        value("_sum")
    );
    // The bounds are powers of two from 8 µs to 4 s: 8 µs holds the 3 and the 9 lands above it.
    assert_eq!(buckets[0].1, r#"le="0.000008""#);
    assert_eq!(buckets[0].2, 1.0);
    let four_seconds = buckets.iter().find(|b| b.1 == r#"le="4.194304""#).unwrap();
    assert_eq!(four_seconds.2, 7.0);
}

/// An alert is a series while it is on, labelled with what it is about and how loud it is; one that cleared is not rendered, and the
/// family is there all the same.
#[test]
fn an_alert_is_a_series_while_it_is_on_and_none_after() {
    let on = Snapshot {
        alerts: vec![
            ("stale", 7, rise_plugin::Severity::Page),
            ("drift", 0, rise_plugin::Severity::Warn),
        ],
        ..Snapshot::default()
    };
    let parsed = parse(&render(&on));
    let alerts: Vec<_> = parsed
        .samples
        .iter()
        .filter(|s| s.0 == "shred_indexer_alert")
        .collect();
    assert_eq!(
        alerts,
        [
            &(
                "shred_indexer_alert".into(),
                r#"name="stale",subject="7",severity="Page""#.into(),
                1.0
            ),
            &(
                "shred_indexer_alert".into(),
                r#"name="drift",subject="0",severity="Warn""#.into(),
                1.0
            ),
        ]
    );
    let cleared = parse(&render(&Snapshot::default()));
    assert_eq!(cleared.types["shred_indexer_alert"], "gauge");
    assert!(cleared.samples.iter().all(|s| s.0 != "shred_indexer_alert"));
}

/// A plugin that is not critical has a series from the start, at 0, so that its first death is an increase.
#[test]
fn a_plugin_that_can_die_has_a_counter_from_the_start() {
    let snapshot = Snapshot {
        plugins_dead: vec![("drift", 0), ("funding", 2)],
        ..Snapshot::default()
    };
    let parsed = parse(&render(&snapshot));
    assert_eq!(parsed.types["shred_indexer_plugin_dead_total"], "counter");
    let dead: Vec<_> = parsed
        .samples
        .iter()
        .filter(|s| s.0 == "shred_indexer_plugin_dead_total")
        .map(|s| (s.1.as_str(), s.2))
        .collect();
    assert_eq!(
        dead,
        [(r#"plugin="drift""#, 0.0), (r#"plugin="funding""#, 2.0)]
    );
}

#[test]
fn values_come_from_the_snapshot() {
    let snapshot = Snapshot {
        ticked: Some(Arc::new(ticked(Histogram::default()))),
        malformed: 21,
        stopped: Some((500, 3)),
        ..Snapshot::default()
    };
    let parsed = parse(&render(&snapshot));
    let get = |name: &str| parsed.samples.iter().find(|s| s.0 == name).unwrap().2;
    assert_eq!(get("shred_indexer_stream_malformed_total"), 21.0);
    assert_eq!(get("shred_indexer_stopped"), 1.0);
    assert_eq!(get("shred_indexer_stopped_block"), 500.0);
    assert_eq!(get("shred_indexer_condemned"), 0.0);
    assert_eq!(get("shred_indexer_orderer_rollbacks_total"), 1.0);
    assert_eq!(get("shred_indexer_monitor_dead"), 1.0);
    assert_eq!(get(WITHOUT_MARK.0), 1.0);
    assert_eq!(get("shred_indexer_fetch_stalled_max_seconds"), 9.0);
    assert_eq!(get("shred_indexer_since_sealed_seconds"), 8.0);
}
