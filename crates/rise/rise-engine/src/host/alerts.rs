//! The alert sink: which alerts are on, and the transitions an arrival of alerts makes.
//!
//! Only a change is a line: an alert raised that is on already, or cleared that is off, writes nothing.
//! Each worker's alerts are kept apart, because a worker that was reset or rebuilt says everything it holds
//! again (a full set), and an alert it no longer raises is then over. An alert is on while any worker holds it.

use std::collections::BTreeMap;

use rise_plugin::{Alert, Severity};

/// An alert's identity.
pub(super) type Key = (&'static str, u64);

/// One alert that changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Transition {
    pub(super) name: &'static str,
    pub(super) subject: u64,
    /// The alert is on now.
    pub(super) active: bool,
    pub(super) severity: Severity,
    /// What the alert measured; none for an alert that was on and is not in the full set that cleared it.
    pub(super) value: Option<i128>,
}

/// The alerts each worker holds.
#[derive(Debug, Default)]
pub(super) struct Sink {
    held: Vec<BTreeMap<Key, Severity>>,
}

impl Sink {
    fn on(&self, key: &Key) -> bool {
        self.held.iter().any(|held| held.contains_key(key))
    }

    /// What `alerts` from `worker` change, pushed to `changes`. A `full` set is all the worker holds: what it
    /// held and does not say now is cleared.
    pub(super) fn take(
        &mut self,
        worker: usize,
        full: bool,
        alerts: &[Alert],
        changes: &mut Vec<Transition>,
    ) {
        if self.held.len() <= worker {
            self.held.resize_with(worker + 1, BTreeMap::new);
        }
        for alert in alerts {
            let key = (alert.name, alert.subject);
            let before = self.on(&key);
            if alert.active {
                self.held[worker].insert(key, alert.severity);
            } else {
                self.held[worker].remove(&key);
            }
            if before != self.on(&key) {
                changes.push(Transition {
                    name: alert.name,
                    subject: alert.subject,
                    active: alert.active,
                    severity: alert.severity,
                    value: Some(alert.value),
                });
            }
        }
        if !full {
            return;
        }
        let gone: Vec<(Key, Severity)> = self.held[worker]
            .iter()
            .filter(|(key, _)| {
                !alerts
                    .iter()
                    .any(|alert| alert.active && (alert.name, alert.subject) == **key)
            })
            .map(|(key, severity)| (*key, *severity))
            .collect();
        for (key, severity) in gone {
            self.held[worker].remove(&key);
            if !self.on(&key) {
                changes.push(Transition {
                    name: key.0,
                    subject: key.1,
                    active: false,
                    severity,
                    value: None,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rise_plugin::{Alert, Severity};

    use super::{Sink, Transition};

    fn alert(name: &'static str, subject: u64, active: bool, value: i128) -> Alert {
        Alert {
            name,
            subject,
            active,
            severity: Severity::Warn,
            value,
        }
    }

    fn change(
        sink: &mut Sink,
        worker: usize,
        full: bool,
        alerts: &[Alert],
    ) -> Vec<(&'static str, u64, bool)> {
        let mut changes = Vec::new();
        sink.take(worker, full, alerts, &mut changes);
        changes
            .iter()
            .map(
                |Transition {
                     name,
                     subject,
                     active,
                     ..
                 }| (*name, *subject, *active),
            )
            .collect()
    }

    #[test]
    fn an_alert_is_written_on_a_transition_only() {
        let mut sink = Sink::default();
        assert_eq!(
            change(&mut sink, 0, false, &[alert("stale", 7, true, 90)]),
            [("stale", 7, true)]
        );
        // Raised again, with another value: still on, nothing to write.
        assert!(change(&mut sink, 0, false, &[alert("stale", 7, true, 95)]).is_empty());
        // A clear of one that was never on writes nothing either.
        assert!(change(&mut sink, 0, false, &[alert("stale", 8, false, 0)]).is_empty());
        assert_eq!(
            change(&mut sink, 0, false, &[alert("stale", 7, false, 10)]),
            [("stale", 7, false)]
        );
        assert!(change(&mut sink, 0, false, &[alert("stale", 7, false, 10)]).is_empty());
    }

    #[test]
    fn a_full_set_clears_what_the_worker_no_longer_raises_and_writes_nothing_for_the_rest() {
        let mut sink = Sink::default();
        change(
            &mut sink,
            0,
            false,
            &[alert("a", 1, true, 0), alert("a", 2, true, 0)],
        );
        let again = [alert("a", 2, true, 0), alert("a", 3, true, 0)];
        assert_eq!(
            change(&mut sink, 0, true, &again),
            [("a", 3, true), ("a", 1, false)]
        );
        // The set that clears carries no value: nothing measured it.
        let mut changes = Vec::new();
        sink.take(0, true, &[], &mut changes);
        assert!(changes.iter().all(|c| !c.active && c.value.is_none()));
        assert_eq!(changes.len(), 2);
    }

    /// An alert two workers hold is one alert: on at the first, off at the last.
    #[test]
    fn an_alert_two_workers_hold_is_one_alert() {
        let mut sink = Sink::default();
        let raised = [alert("stale", 1, true, 0)];
        assert_eq!(change(&mut sink, 0, false, &raised), [("stale", 1, true)]);
        assert!(change(&mut sink, 1, false, &raised).is_empty());
        assert!(change(&mut sink, 0, true, &[]).is_empty());
        assert_eq!(change(&mut sink, 1, true, &[]), [("stale", 1, false)]);
    }
}
