//! The state-only invariants of RISEx as a table: one [`Rule`] per invariant, which names the owner it is about.
//! Every runner reads the same [`RULES`], so adding an invariant is adding a row. Pure, as `risex-views` is: no
//! I/O, clock or thread (DESIGN.md).
//!
//! [`check_all`] asks every rule about every owner in the state. [`check_cheap`] asks the cheap rules alone, about
//! the accounts the caller names (in both venues) and every owner of the other levels.

mod rows;

use alloy::primitives::Address;
use risex_state::{spot::Spot, state::State};
use risex_views::active_users;

pub use rows::RULES;

/// The exchange a book belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Venue {
    /// The perpetual markets.
    Perps,
    /// The spot markets.
    Spot,
}

/// What one verdict is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Owner {
    /// An account, by user id.
    Account(u32),
    /// The order book of a market.
    Book(Venue, u16),
    /// A perpetual market.
    Market(u16),
    /// The collateral manager's holding of a token.
    Pool(Address),
    /// The state as a whole.
    Global,
}

impl Owner {
    /// The id an alert names: the account's or the market's, 0 for a pool and for the whole state.
    pub fn subject(&self) -> u64 {
        match *self {
            Self::Account(user) => u64::from(user),
            Self::Book(_, market) | Self::Market(market) => u64::from(market),
            Self::Pool(_) | Self::Global => 0,
        }
    }
}

/// Which owners a rule is asked about: the variants of [`Owner`] without their ids, accounts by venue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// [`Owner::Account`], of the accounts with a balance, a position or an order in perps. Not those in spot alone: a
    /// perps market without a book makes every account asked about unknown, so they would inflate that count.
    Account,
    /// [`Owner::Account`], of the accounts with a balance or an order in spot.
    SpotAccount,
    /// [`Owner::Book`], of both venues.
    Book,
    /// [`Owner::Market`].
    Market,
    /// [`Owner::Pool`].
    Pool,
    /// [`Owner::Global`].
    Global,
}

/// What a broken rule means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The state is acceptable: the contracts' rule, or the indexer's own safety check. On a correct mirror a break is
    /// a fact about the chain.
    Protocol,
    /// Two of our derived values disagree: the mirror is wrong.
    Mirror,
}

/// What a rule may read, which decides when it can run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cost {
    /// Only its owner's own data (an account's markets and orders), so it may run at every flush.
    Cheap,
    /// All accounts or all orders: only in a pass over the whole state.
    Full,
}

/// A rule's answer for one owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The rule holds.
    Holds,
    /// It does not; the text says by what.
    Broken(String),
    /// The state cannot say (no mark, a dropped book, a sum that does not fit). Never a guess either way.
    Unknown,
}

/// One row of the table.
#[derive(Debug)]
pub struct Rule {
    /// `level.what_holds`, stable.
    pub id: &'static str,
    /// The id with `_` for `.`, a metric label as it is.
    pub alert: &'static str,
    /// The owners it is asked about.
    pub level: Level,
    /// What a break means.
    pub kind: Kind,
    /// When it can run.
    pub cost: Cost,
    /// Whether a break is an alarm. A broken alarm [`Kind::Protocol`] rule pages, a broken [`Kind::Mirror`] rule
    /// stops the run, and both fail an offline replay; a rule with `false` is only counted. `Mirror` rules always have
    /// `true`.
    pub alarm: bool,
    /// The contracts' invariant or guard it mirrors, `""` when it mirrors none.
    pub cites: &'static str,
    /// The verdict for an owner of [`Rule::level`].
    pub check: fn(&State, Owner) -> Verdict,
}

/// A rule that does not hold for an owner.
#[derive(Debug)]
pub struct Broken {
    /// The rule.
    pub rule: &'static Rule,
    /// Whom it does not hold for.
    pub owner: Owner,
    /// The [`Verdict::Broken`] text.
    pub detail: String,
}

/// What a pass over the whole state found.
#[derive(Debug)]
pub struct Checked {
    /// The broken rules, in table order, then owner order.
    pub broken: Vec<Broken>,
    /// The [`Verdict::Unknown`] answers counted by rule id, for the rules that gave any.
    pub unknown: Vec<(&'static str, u64)>,
}

/// Every owner of `level` in the state, sorted, each once.
pub fn owners(state: &State, level: Level) -> Vec<Owner> {
    let mut owners: Vec<Owner> = match level {
        Level::Account => active_users(state)
            .into_iter()
            .map(Owner::Account)
            .collect(),
        Level::SpotAccount => {
            let users = state.spot().into_iter().flat_map(Spot::users);
            users.map(Owner::Account).collect()
        }
        Level::Book => {
            let perps = state.books().map(|(id, _)| Owner::Book(Venue::Perps, id));
            let spot = state.spot().into_iter().flat_map(|spot| {
                spot.markets()
                    .filter(|&(id, _)| spot.book(id).is_some())
                    .map(|(id, _)| Owner::Book(Venue::Spot, id))
            });
            perps.chain(spot).collect()
        }
        Level::Market => state.markets().map(|(id, _)| Owner::Market(id)).collect(),
        Level::Pool => state.manager_tokens().map(Owner::Pool).collect(),
        Level::Global => vec![Owner::Global],
    };
    owners.sort_unstable();
    owners.dedup();
    owners
}

/// The owners of one pass: a level's are built once, and only when a rule asks for them.
#[derive(Default)]
struct Levels([Option<Vec<Owner>>; 6]);

impl Levels {
    fn of(&mut self, state: &State, level: Level) -> &[Owner] {
        self.0[level as usize].get_or_insert_with(|| owners(state, level))
    }
}

/// Every rule of `rules` that `wanted` accepts, for every owner of its level.
pub fn check_all_with(rules: &'static [Rule], wanted: fn(&Rule) -> bool, state: &State) -> Checked {
    let mut levels = Levels::default();
    let mut checked = Checked {
        broken: Vec::new(),
        unknown: Vec::new(),
    };
    for rule in rules.iter().filter(|rule| wanted(rule)) {
        let mut unknown = 0;
        // shortcut: each account rule builds its own view, share one view per account when the table has many account rows
        for &owner in levels.of(state, rule.level) {
            match (rule.check)(state, owner) {
                Verdict::Holds => {}
                Verdict::Broken(detail) => checked.broken.push(Broken {
                    rule,
                    owner,
                    detail,
                }),
                Verdict::Unknown => unknown += 1,
            }
        }
        if unknown > 0 {
            checked.unknown.push((rule.id, unknown));
        }
    }
    checked
}

/// [`check_all_with`] over all of [`RULES`].
pub fn check_all(state: &State) -> Checked {
    check_all_with(RULES, |_| true, state)
}

/// Every [`Cost::Cheap`] rule of `rules` that `wanted` accepts: one of either account level for each of `accounts`,
/// whatever its venue, and one of another level for every owner. It runs on a hot thread: a level's owners are listed
/// only if such a rule is about that level.
pub fn check_cheap(
    rules: &'static [Rule],
    wanted: fn(&Rule) -> bool,
    state: &State,
    accounts: &[u32],
    each: &mut dyn FnMut(&'static Rule, Owner, Verdict),
) {
    let mut levels = Levels::default();
    for rule in rules {
        if rule.cost != Cost::Cheap || !wanted(rule) {
            continue;
        }
        let mut ask = |owner| each(rule, owner, (rule.check)(state, owner));
        if matches!(rule.level, Level::Account | Level::SpotAccount) {
            for &user in accounts {
                ask(Owner::Account(user));
            }
        } else {
            for &owner in levels.of(state, rule.level) {
                ask(owner);
            }
        }
    }
}
