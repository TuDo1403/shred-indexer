//! The off-thread half: the broken pairs, and an alert for each rule and subject that has any.

use std::collections::BTreeSet;

use rise_plugin::{Alert, At, Effects, Frame, Severity, Worker};
use risex_rules::{Owner, Rule};

use crate::extract::RuleRecord;

/// The broken pairs, and the alerts said for them.
#[derive(Debug)]
pub struct RuleWorker {
    rules: &'static [Rule],
    /// The rule's index and the owner of each broken pair.
    broken: BTreeSet<(u16, Owner)>,
    /// The rule and [`Owner::subject`] of each alert that is on, as last said. Several owners can share a subject (every
    /// pool's is 0).
    said: BTreeSet<(u16, u64)>,
    /// `broken` may have changed since the alerts were last said.
    changed: bool,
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
            changed: false,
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

    /// Says each alert whose state differs from what was last said.
    fn say(&mut self, fx: &mut Effects<()>) {
        let on: BTreeSet<_> = self
            .broken
            .iter()
            .map(|&(rule, owner)| (rule, owner.subject()))
            .collect();
        for &key in on.symmetric_difference(&self.said) {
            fx.alerts.push(self.alert(key, on.contains(&key)));
        }
        self.said = on;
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
                if broken {
                    self.broken.insert((rule, owner));
                } else {
                    self.broken.remove(&(rule, owner));
                }
                self.changed = true;
            }
            Frame::Suspect(_) => self.suspect = true,
            Frame::Settled => self.suspect = false,
            // `said` stays: it is what the sink holds, and a rebuild in a doubt must neither raise nor clear. The doubt
            // itself goes, as its `Settled` may have been dropped: one that is still open is sent again after the records.
            Frame::Reset => {
                self.broken.clear();
                self.changed = true;
                self.suspect = false;
            }
            // Only here, where every flush and every rebuild ends: a `Suspect` of the same batch has been seen by now.
            Frame::Commit(_) => {
                if self.changed && !self.suspect {
                    self.changed = false;
                    self.say(fx);
                }
            }
            Frame::Time { .. } => {}
        }
    }

    /// The alerts that are on: in a doubt, those said before it.
    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        fx.alerts
            .extend(self.said.iter().map(|&key| self.alert(key, true)));
    }
}
