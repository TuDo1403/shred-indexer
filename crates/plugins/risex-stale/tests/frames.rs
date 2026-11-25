//! The worker over hand-built frames: when a feed is stale, and what the alert says.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::B256;
use rise_plugin::{Alert, At, Effects, Frame, Severity, Worker};
use risex_stale::{StaleRecord, StaleWorker, subject};

const NS: u64 = 1_000_000_000;
const MAX: u64 = 60;

/// A feed whose id begins with this byte.
const fn id(byte: u8) -> B256 {
    B256::repeat_byte(byte)
}

const fn record(byte: u8, timestamp_ns: u64) -> Frame<StaleRecord> {
    Frame::Record(StaleRecord {
        id: id(byte),
        timestamp_ns,
    })
}

const fn time(ts: u64) -> Frame<StaleRecord> {
    Frame::Time { block: ts, ts }
}

/// The alerts the worker raised on the last of the frames.
fn raised(
    worker: &mut StaleWorker,
    frames: impl IntoIterator<Item = Frame<StaleRecord>>,
) -> Vec<Alert> {
    let mut fx = Effects::default();
    for frame in frames {
        fx.alerts.clear();
        worker.on(frame, &mut fx);
    }
    fx.alerts
}

const fn worker() -> StaleWorker {
    StaleWorker::new(MAX)
}

#[test]
fn a_feed_is_stale_only_when_older_than_the_age_and_exactly_the_age_is_not() {
    // Observed at 940 s, to the nanosecond.
    let mut w = worker();
    raised(&mut w, [record(1, 940 * NS)]);
    // At 1,000 s the age is exactly 60 s: not stale.
    assert!(raised(&mut w, [time(1_000)]).is_empty());
    // A feed one nanosecond older is stale at the same time, and its age is 60 whole seconds.
    let mut w = worker();
    let got = raised(&mut w, [record(1, 940 * NS - 1), time(1_000)]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].value, 60);
    // A feed one nanosecond younger is not.
    let mut w = worker();
    assert!(raised(&mut w, [record(1, 940 * NS + 1), time(1_000)]).is_empty());
    // The next second the first feed is stale.
    let mut w = worker();
    let got = raised(&mut w, [record(1, 940 * NS), time(1_000), time(1_001)]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].value, 61);
}

#[test]
fn the_alert_is_a_page_named_for_the_feed_with_its_age_in_whole_seconds() {
    let mut w = worker();
    let got = raised(&mut w, [record(7, 100 * NS + 500), time(200)]);
    assert_eq!(
        got,
        [Alert {
            name: "stork_stale",
            subject: subject(&id(7)),
            active: true,
            severity: Severity::Page,
            // 99.999999500 s, whole seconds.
            value: 99,
        }]
    );
    // The subject is the first eight bytes of the id, as a number.
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&[0, 0, 0, 0, 0, 0, 1, 2]);
    bytes[8..].fill(0xff);
    assert_eq!(subject(&B256::from(bytes)), 258);
}

#[test]
fn a_feed_never_updated_is_not_alerted() {
    let mut w = worker();
    assert!(raised(&mut w, [record(1, 0), time(1_000_000)]).is_empty());
    let mut fx = Effects::default();
    w.full_output(At::default(), &mut fx);
    assert!(fx.alerts.is_empty());
}

#[test]
fn a_feed_stamped_in_the_future_is_not_stale() {
    let mut w = worker();
    assert!(raised(&mut w, [record(1, 5_000 * NS), time(1_000)]).is_empty());
}

#[test]
fn an_alert_is_raised_once_and_cleared_when_the_feed_is_updated() {
    let mut w = worker();
    assert_eq!(raised(&mut w, [record(1, 100 * NS), time(200)]).len(), 1);
    // Still stale: nothing more to say.
    assert!(raised(&mut w, [time(201)]).is_empty());
    assert!(raised(&mut w, [time(202)]).is_empty());
    // A fresh observation clears it at the next time, not before.
    assert!(raised(&mut w, [record(1, 202 * NS)]).is_empty());
    let cleared = raised(&mut w, [time(203)]);
    assert_eq!(cleared.len(), 1);
    assert!(!cleared[0].active);
    assert_eq!(cleared[0].subject, subject(&id(1)));
    assert!(raised(&mut w, [time(204)]).is_empty());
    // And it goes stale again, a new raise.
    let again = raised(&mut w, [time(263)]);
    assert_eq!(again.len(), 1);
    assert!(again[0].active);
}

#[test]
fn each_feed_is_judged_by_its_own_timestamp() {
    let mut w = worker();
    let got = raised(
        &mut w,
        [
            record(1, 100 * NS),
            record(2, 190 * NS),
            record(3, 0),
            time(200),
        ],
    );
    assert_eq!(
        got.iter().map(|a| a.subject).collect::<Vec<_>>(),
        [subject(&id(1))]
    );
}

#[test]
fn the_age_is_the_workers_option() {
    let mut w = StaleWorker::new(5);
    assert!(raised(&mut w, [record(1, 100 * NS), time(105)]).is_empty());
    assert_eq!(raised(&mut w, [time(106)]).len(), 1);
}

#[test]
fn a_full_output_raises_what_is_stale_at_the_last_time_and_a_reset_forgets_it() {
    let mut w = worker();
    raised(
        &mut w,
        [record(1, 100 * NS), record(2, 190 * NS), time(200)],
    );
    let mut fx = Effects::default();
    w.full_output(At::default(), &mut fx);
    assert_eq!(fx.alerts.len(), 1);
    assert!(fx.alerts[0].active && fx.alerts[0].subject == subject(&id(1)));
    // A reset worker is a fresh one: it holds no feed and no time, and its option stays.
    raised(&mut w, [Frame::Reset]);
    let mut fresh = Effects::default();
    w.full_output(At::default(), &mut fresh);
    assert!(fresh.alerts.is_empty());
    let got = raised(&mut w, [record(1, 100 * NS), time(200)]);
    assert_eq!(got.len(), 1);
    let mut set = Effects::default();
    w.full_output(At::default(), &mut set);
    assert_eq!(set.alerts.len(), 1);
}
