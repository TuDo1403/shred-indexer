//! The pending-thread half: asks the cheap protocol rules, and says which verdicts changed.

use std::collections::BTreeSet;

use rise_plugin::{Dapp, Keys, Plugin, Route, TxView};
use risex_rules::{Cost, Kind, Level, Owner, RULES, Rule, Verdict, check_cheap, owners};
use risex_state::{state::State, touched::Touched};

use crate::consume::RuleWorker;

/// A rule that broke for an owner, or that holds for it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleRecord {
    /// The rule's index in the table.
    pub rule: u16,
    /// Whom it is about.
    pub owner: Owner,
    /// Whether it is broken now.
    pub broken: bool,
}

/// The plugin over one table of rules.
#[derive(Debug)]
pub struct RuleWatch {
    rules: &'static [Rule],
    /// The accounts touched since the last extract, repeats included. Kept for its capacity.
    noted: Vec<u32>,
    /// The broken pairs, by the rule's index: what the worker was told.
    broken: BTreeSet<(u16, Owner)>,
}

const fn account(owner: Owner) -> Option<u32> {
    match owner {
        Owner::Account(user) => Some(user),
        _ => None,
    }
}

/// The cheap rules the plugin asks.
fn wanted(rule: &Rule) -> bool {
    rule.alarm && rule.kind == Kind::Protocol
}

impl RuleWatch {
    /// The plugin over `rules`, of which it asks the cheap protocol ones that are alarms.
    pub const fn new(rules: &'static [Rule]) -> Self {
        Self {
            rules,
            noted: Vec::new(),
            broken: BTreeSet::new(),
        }
    }

    /// The plugin for `--plugin rules`, over [`RULES`]. It takes no options.
    pub fn from_options(options: Option<&str>) -> Result<Self, String> {
        match options {
            None => Ok(Self::new(RULES)),
            Some(options) => Err(format!("rules takes no options ({options:?})")),
        }
    }

    /// Asks about the noted accounts, those held broken and every other owner, and hands `changed` each verdict that
    /// differs from what is held. `Unknown` changes nothing: only `Holds` ends a break.
    fn ask(&mut self, s: &State, mut changed: impl FnMut(RuleRecord)) {
        let Self {
            rules,
            noted,
            broken: held,
        } = self;
        // A break can end with no transaction of the account (a price move). Normally none is held.
        noted.extend(held.iter().filter_map(|&(_, owner)| account(owner)));
        noted.sort_unstable();
        noted.dedup();
        check_cheap(rules, wanted, s, noted, &mut |rule, owner, verdict| {
            let broken = match verdict {
                Verdict::Broken(_) => true,
                // Nearly every answer: nothing is broken, so nothing can end.
                Verdict::Holds if held.is_empty() => return,
                Verdict::Holds => false,
                Verdict::Unknown => return,
            };
            let index = rules
                .iter()
                .position(|row| std::ptr::eq(row, rule))
                .and_then(|index| u16::try_from(index).ok())
                .expect("the rule is a row of the table, which is short");
            let change = if broken {
                held.insert((index, owner))
            } else {
                held.remove(&(index, owner))
            };
            if change {
                changed(RuleRecord {
                    rule: index,
                    owner,
                    broken,
                });
            }
        });
        noted.clear();
    }
}

impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for RuleWatch {
    type Record = RuleRecord;
    type Worker = RuleWorker;
    const NAME: &'static str = "rules";

    fn note(&mut self, tx: &TxView<'_, D>) {
        self.noted.extend_from_slice(&tx.touched.users);
        self.noted.extend_from_slice(&tx.touched.spot);
    }

    fn extract(&mut self, s: &State, out: &mut Vec<RuleRecord>) {
        self.ask(s, |record| out.push(record));
    }

    // The same questions as a flush, about every account of a level that has one. A pair held broken stays while the
    // answer is `Unknown`, so a worker that is rebuilt does not lose its page.
    fn full(&mut self, s: &State, _keys: &Keys, out: &mut Vec<RuleRecord>) {
        for level in [Level::Account, Level::SpotAccount] {
            let asked = |rule: &Rule| rule.level == level && rule.cost == Cost::Cheap;
            if self.rules.iter().any(|rule| asked(rule) && wanted(rule)) {
                self.noted
                    .extend(owners(s, level).into_iter().filter_map(account));
            }
        }
        // Relies on the plugin having one worker, the one rebuilt: the changes dropped here are news to any other.
        self.ask(s, |_| {});
        out.extend(self.broken.iter().map(|&(rule, owner)| RuleRecord {
            rule,
            owner,
            broken: true,
        }));
    }

    // What was held is of the blocks rolled back: the restored state alone answers, as at a start.
    fn rolled_back(&mut self, s: &State, out: &mut Vec<RuleRecord>) {
        self.noted.clear();
        self.broken.clear();
        Plugin::<D>::full(self, s, &Keys::all(), out);
    }

    fn route(_: &RuleRecord) -> Route {
        Route::All
    }

    fn worker(&self) -> RuleWorker {
        RuleWorker::new(self.rules)
    }
}
