//! The off-thread half: the broken pairs, and an alert for each rule and subject that has any.

use std::collections::BTreeSet;

use rise_plugin::{Alert, At, Effects, Frame, Severity, Worker};
use risex_rules::{Owner, Rule};

use crate::extract::RuleRecord;

/// The broken pairs, and the alerts said for them.
#[derive(Debug)]
pub struct RuleWorker {
    rules: &'static [Rule],
    /// The rule's index, [`Owner::subject`] and the owner of each broken pair: sorted, so that the pairs of one alert are
    /// together. Several owners can share a subject (every pool's is 0).
    broken: BTreeSet<(u16, u64, Owner)>,
    /// The rule and subject of each alert that is on, as last said.
    said: BTreeSet<(u16, u64)>,
    /// Between `Suspect` and `Settled`: what is held changes and nothing is said.
    suspect: bool,
}

impl RuleWorker {
    /// A worker that holds nothing. `rules` is the table the records index.
    pub const fn new(rules: &'static [Rule]) -> Self {
        Self {
            rules,
            broken: BTreeSet::new(),
            said: BTreeSet::new(),
            suspect: false,
        }
    }

    fn alert(&self, (rule, subject): (u16, u64), active: bool) -> Alert {
        Alert {
            name: self.rules[usize::from(rule)].alert,
            subject,
            active,
            severity: Severity::Page,
            value: 1,
        }
    }

    /// Says the alert of `key` if whether it is on differs from what was last said.
    fn say(&mut self, key: (u16, u64), fx: &mut Effects<()>) {
        // `Account(0)` is the least owner.
        let first = (key.0, key.1, Owner::Account(0));
        let on = self
            .broken
            .range(first..)
            .next()
            .is_some_and(|&(rule, subject, _)| (rule, subject) == key);
        let change = if on {
            self.said.insert(key)
        } else {
            self.said.remove(&key)
        };
        if change {
            fx.alerts.push(self.alert(key, on));
        }
    }
}

impl Worker for RuleWorker {
    type Record = RuleRecord;
    /// The worker writes no rows: only alerts.
    type Output = ();

    fn on(&mut self, frame: Frame<RuleRecord>, fx: &mut Effects<()>) {
        match frame {
            Frame::Record(RuleRecord {
                rule,
                owner,
                broken,
            }) => {
                let subject = owner.subject();
                if broken {
                    self.broken.insert((rule, subject, owner));
                } else {
                    self.broken.remove(&(rule, subject, owner));
                }
                if !self.suspect {
                    self.say((rule, subject), fx);
                }
            }
            Frame::Suspect(_) => self.suspect = true,
            Frame::Settled => {
                self.suspect = false;
                let mut keys = self.said.clone();
                keys.extend(
                    self.broken
                        .iter()
                        .map(|&(rule, subject, _)| (rule, subject)),
                );
                for key in keys {
                    self.say(key, fx);
                }
            }
            Frame::Reset => *self = Self::new(self.rules),
            Frame::Commit(_) | Frame::Time { .. } => {}
        }
    }

    /// The alerts that are on: in a doubt, those said before it.
    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        fx.alerts
            .extend(self.said.iter().map(|&key| self.alert(key, true)));
    }
}
