//! The plugin and its worker over a table made for the test: what a flush asks, and which alerts are on after it.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use alloy::primitives::{Address, B256, I256, U256};
use rise_plugin::{Alert, At, Effects, Frame, Keys, Plugin, Severity, TxView, Worker};
use rise_source::TxLogs;
use risex_dapp::Risex;
use risex_rules::{Cost, Kind, Level, Owner, Rule, Verdict, check_all_with};
use risex_rulewatch::{RuleRecord, RuleWatch, RuleWorker};
use risex_state::{state::State, touched::Touched};
use risex_testkit::one_market::{self, USDC};

/// A second collateral token.
const OTHER: Address = Address::repeat_byte(1);
const AT: At = At { block: 0, tx: 0 };

const fn row(
    id: &'static str,
    level: Level,
    kind: Kind,
    cost: Cost,
    check: fn(&State, Owner) -> Verdict,
) -> Rule {
    Rule {
        id,
        alert: id,
        level,
        kind,
        cost,
        alarm: true,
        cites: "",
        check,
    }
}

const fn broken() -> Verdict {
    Verdict::Broken(String::new())
}

fn balance(state: &State, owner: Owner) -> I256 {
    let Owner::Account(user) = owner else {
        panic!("asked about {owner:?}");
    };
    state.balance(USDC, user)
}

const TABLE: &[Rule] = &[
    row(
        "account",
        Level::Account,
        Kind::Protocol,
        Cost::Cheap,
        |state, owner| match balance(state, owner) {
            I256::MINUS_ONE => Verdict::Unknown,
            held if held.is_negative() => broken(),
            _ => Verdict::Holds,
        },
    ),
    // Of the spot accounts, yet it can break for an account in perps alone.
    row(
        "spot",
        Level::SpotAccount,
        Kind::Protocol,
        Cost::Cheap,
        |state, owner| {
            if balance(state, owner) == amount(-7) {
                broken()
            } else {
                Verdict::Holds
            }
        },
    ),
    row(
        "pool",
        Level::Pool,
        Kind::Protocol,
        Cost::Cheap,
        |state, owner| {
            let Owner::Pool(token) = owner else {
                panic!("asked about {owner:?}");
            };
            if state.manager_balance(&token) == Some(U256::ZERO) {
                broken()
            } else {
                Verdict::Holds
            }
        },
    ),
    row(
        "mirror",
        Level::Global,
        Kind::Mirror,
        Cost::Cheap,
        |_, _| broken(),
    ),
    row("full", Level::Global, Kind::Protocol, Cost::Full, |_, _| {
        broken()
    }),
    Rule {
        alarm: false,
        ..row(
            "quiet",
            Level::Global,
            Kind::Protocol,
            Cost::Cheap,
            |_, _| broken(),
        )
    },
];

fn amount(of: i64) -> I256 {
    I256::try_from(of).unwrap()
}

/// Two pools that hold something, and no account.
fn state() -> State {
    let mut s = one_market::state();
    s.set_token_decimals(OTHER, 18);
    fill(&mut s, USDC, 1);
    fill(&mut s, OTHER, 1);
    s
}

fn fill(s: &mut State, token: Address, holds: u64) {
    assert!(s.set_manager_balance(token, U256::from(holds)));
}

fn set(s: &mut State, user: u32, balance: i64) {
    s.set_balance(USDC, user, amount(balance));
}

const fn alert(name: &'static str, subject: u64, active: bool) -> Alert {
    Alert {
        name,
        subject,
        active,
        severity: Severity::Page,
        value: 1,
    }
}

/// What a worker that has these frames says.
fn told(
    worker: &mut RuleWorker,
    frames: impl IntoIterator<Item = Frame<RuleRecord>>,
) -> Vec<Alert> {
    let mut fx = Effects::default();
    for frame in frames {
        worker.on(frame, &mut fx);
    }
    fx.alerts
}

fn full_output(worker: &RuleWorker) -> Vec<Alert> {
    let mut fx = Effects::default();
    worker.full_output(AT, &mut fx);
    fx.alerts
}

/// A plugin and its worker, started on a state as the host starts them.
struct Run {
    plugin: RuleWatch,
    worker: RuleWorker,
}

impl Run {
    fn start(s: &State) -> Self {
        let plugin = RuleWatch::new(TABLE);
        let mut run = Self {
            worker: Plugin::<Risex>::worker(&plugin),
            plugin,
        };
        run.rebuild(s);
        run
    }

    /// A worker that fell behind: a reset and the full set.
    fn rebuild(&mut self, s: &State) {
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut self.plugin, s, &Keys::all(), &mut records);
        let frames = std::iter::once(Frame::Reset)
            .chain(records.into_iter().map(Frame::Record))
            .chain(std::iter::once(Frame::Commit(AT)));
        told(&mut self.worker, frames);
    }

    fn note(&mut self, touched: &Touched) {
        let logs = TxLogs {
            tx_index: 0,
            tx_hash: B256::ZERO,
            from: Address::ZERO,
            first_log_index: 0,
            logs: Vec::new(),
        };
        self.plugin.note(&TxView::<Risex> {
            at: AT,
            logs: &logs,
            touched,
            failed: false,
        });
    }

    fn extract(&mut self, s: &State, touched: &Touched) -> Vec<RuleRecord> {
        self.note(touched);
        let mut records = Vec::new();
        Plugin::<Risex>::extract(&mut self.plugin, s, &mut records);
        records
    }

    /// One flush after a transaction that touched `users`: what the worker says.
    fn flush(&mut self, s: &State, users: &[u32]) -> Vec<Alert> {
        let touched = Touched {
            users: users.to_vec(),
            ..Touched::default()
        };
        let records = self.extract(s, &touched);
        let frames = records.into_iter().map(Frame::Record);
        told(
            &mut self.worker,
            frames.chain(std::iter::once(Frame::Commit(AT))),
        )
    }
}

#[test]
fn a_touched_account_that_breaks_a_rule_raises_one_page_and_holding_again_clears_it() {
    let mut s = state();
    let mut run = Run::start(&s);
    set(&mut s, 5, -2);
    assert_eq!(run.flush(&s, &[5, 5]), [alert("account", 5, true)]);
    assert_eq!(run.flush(&s, &[5]), [], "said once");
    set(&mut s, 5, 0);
    assert_eq!(run.flush(&s, &[5]), [alert("account", 5, false)]);
    // An account that only its spot side touched is asked too.
    set(&mut s, 6, -2);
    let spot = Touched {
        spot: vec![6],
        ..Touched::default()
    };
    let expected = RuleRecord {
        rule: 0,
        owner: Owner::Account(6),
        broken: true,
    };
    assert_eq!(run.extract(&s, &spot), [expected]);
}

/// The accepted gap: a break with no transaction of the account is left to the full pass.
#[test]
fn an_account_no_transaction_touched_is_not_asked() {
    let mut s = state();
    let mut run = Run::start(&s);
    set(&mut s, 5, -2);
    assert_eq!(run.extract(&s, &Touched::default()), []);
    assert_eq!(run.flush(&s, &[6]), []);
}

/// A price move can end a break as it can begin one: an account whose alert is on is asked at every flush.
#[test]
fn an_alert_goes_off_when_the_rule_holds_again_without_the_account_being_touched() {
    let mut s = state();
    let mut run = Run::start(&s);
    set(&mut s, 5, -2);
    assert_eq!(run.flush(&s, &[5]), [alert("account", 5, true)]);
    assert_eq!(run.flush(&s, &[]), []);
    set(&mut s, 5, 0);
    assert_eq!(run.flush(&s, &[]), [alert("account", 5, false)]);
}

#[test]
fn every_pool_is_asked_at_each_flush_without_being_touched() {
    let mut s = state();
    let mut run = Run::start(&s);
    fill(&mut s, OTHER, 0);
    assert_eq!(run.flush(&s, &[]), [alert("pool", 0, true)]);
    fill(&mut s, OTHER, 1);
    assert_eq!(run.flush(&s, &[]), [alert("pool", 0, false)]);
}

/// Also over a rebuild of the worker, which is no `Holds` either.
#[test]
fn unknown_after_broken_leaves_the_alert_on() {
    let mut s = state();
    let mut run = Run::start(&s);
    set(&mut s, 5, -2);
    run.flush(&s, &[5]);
    set(&mut s, 5, -1);
    assert_eq!(run.flush(&s, &[5]), []);
    run.rebuild(&s);
    assert_eq!(full_output(&run.worker), [alert("account", 5, true)]);
    set(&mut s, 5, 0);
    assert_eq!(run.flush(&s, &[5]), [alert("account", 5, false)]);
    // Unknown alone raises nothing.
    set(&mut s, 5, -1);
    assert_eq!(run.flush(&s, &[5]), []);
}

#[test]
fn a_mirror_rule_a_full_rule_and_a_rule_that_is_no_alarm_are_never_asked() {
    let s = state();
    let mut run = Run::start(&s);
    assert_eq!(full_output(&run.worker), []);
    assert_eq!(run.flush(&s, &[5]), []);
}

#[test]
fn two_pools_breaking_one_rule_share_an_alert_that_clears_with_the_last() {
    let mut s = state();
    let mut run = Run::start(&s);
    fill(&mut s, USDC, 0);
    assert_eq!(run.flush(&s, &[]), [alert("pool", 0, true)]);
    fill(&mut s, OTHER, 0);
    assert_eq!(run.flush(&s, &[]), []);
    fill(&mut s, USDC, 1);
    assert_eq!(run.flush(&s, &[]), []);
    fill(&mut s, OTHER, 1);
    assert_eq!(run.flush(&s, &[]), [alert("pool", 0, false)]);
}

#[test]
fn a_full_set_names_everything_broken_and_a_fresh_worker_raises_it() {
    let mut s = state();
    // Account 5 breaks the rule of the spot accounts too, though it is in perps alone.
    set(&mut s, 5, -7);
    set(&mut s, 6, 3);
    set(&mut s, 7, -2);
    fill(&mut s, USDC, 0);
    let mut run = Run::start(&s);
    let expected = [
        alert("account", 5, true),
        alert("account", 7, true),
        alert("spot", 5, true),
        alert("pool", 0, true),
    ];
    assert_eq!(full_output(&run.worker), expected);
    assert_eq!(run.flush(&s, &[5, 6, 7]), [], "the flush agrees");
    run.rebuild(&s);
    assert_eq!(full_output(&run.worker), expected);
}

/// A table whose only account rule asked is about spot: a full set does not ask it of an account in perps alone.
#[test]
fn a_full_set_asks_no_account_of_a_level_without_a_wanted_rule() {
    const SPOT: &[Rule] = &[
        row(
            "spot",
            Level::SpotAccount,
            Kind::Protocol,
            Cost::Cheap,
            |_, _| broken(),
        ),
        Rule {
            alarm: false,
            ..row(
                "quiet",
                Level::Account,
                Kind::Protocol,
                Cost::Cheap,
                |_, _| broken(),
            )
        },
    ];
    let mut s = state();
    set(&mut s, 5, 1);
    let mut plugin = RuleWatch::new(SPOT);
    let mut records = Vec::new();
    Plugin::<Risex>::full(&mut plugin, &s, &Keys::all(), &mut records);
    assert_eq!(records, []);
}

#[test]
fn nothing_is_said_during_a_doubt_and_the_change_is_said_when_it_ends() {
    let mut s = state();
    set(&mut s, 5, -2);
    let mut run = Run::start(&s);
    assert_eq!(
        told(&mut run.worker, [Frame::Suspect(AT), Frame::Commit(AT)]),
        []
    );
    set(&mut s, 5, 0);
    set(&mut s, 6, -2);
    set(&mut s, 7, -2);
    assert_eq!(run.flush(&s, &[5, 6, 7]), []);
    set(&mut s, 7, 0);
    assert_eq!(run.flush(&s, &[7]), []);
    // A reader that asks for everything meanwhile is told what was said before the doubt.
    assert_eq!(full_output(&run.worker), [alert("account", 5, true)]);
    assert_eq!(
        told(&mut run.worker, [Frame::Settled, Frame::Commit(AT)]),
        [alert("account", 5, false), alert("account", 6, true)]
    );
    assert_eq!(full_output(&run.worker), [alert("account", 6, true)]);
    set(&mut s, 6, 0);
    assert_eq!(run.flush(&s, &[6]), [alert("account", 6, false)]);
}

/// The host's order for a worker that fell behind in a doubt: the doubt follows the records, before the `Commit`.
#[test]
fn a_worker_rebuilt_during_a_doubt_keeps_what_was_said_until_it_ends() {
    let mut s = state();
    set(&mut s, 5, -2);
    let mut run = Run::start(&s);
    told(&mut run.worker, [Frame::Suspect(AT), Frame::Commit(AT)]);
    let changed = [(5, false), (6, true)].map(|(user, broken)| {
        Frame::Record(RuleRecord {
            rule: 0,
            owner: Owner::Account(user),
            broken,
        })
    });
    let frames = std::iter::once(Frame::Reset)
        .chain(changed)
        .chain([Frame::Suspect(AT), Frame::Commit(AT)]);
    assert_eq!(told(&mut run.worker, frames), []);
    assert_eq!(full_output(&run.worker), [alert("account", 5, true)]);
    assert_eq!(
        told(&mut run.worker, [Frame::Settled, Frame::Commit(AT)]),
        [alert("account", 5, false), alert("account", 6, true)]
    );
}

#[test]
fn after_a_rollback_the_alerts_are_those_of_a_fresh_worker() {
    let mut s = state();
    set(&mut s, 7, -2);
    set(&mut s, 8, -1);
    let restored = s.clone();
    let mut run = Run::start(&s);
    for user in [5, 8] {
        set(&mut s, user, -2);
    }
    set(&mut s, 7, 0);
    fill(&mut s, USDC, 0);
    assert_eq!(run.flush(&s, &[5, 7, 8]).len(), 4);
    // Noted and not extracted when the rollback comes.
    run.note(&Touched {
        users: vec![5],
        ..Touched::default()
    });

    let mut records = Vec::new();
    Plugin::<Risex>::rolled_back(&mut run.plugin, &restored, &mut records);
    let frames = std::iter::once(Frame::Suspect(AT))
        .chain(std::iter::once(Frame::Reset))
        .chain(records.into_iter().map(Frame::Record))
        .chain([Frame::Settled, Frame::Commit(AT)]);
    told(&mut run.worker, frames);

    let fresh = Run::start(&restored);
    assert_eq!(full_output(&fresh.worker), [alert("account", 7, true)]);
    assert_eq!(full_output(&run.worker), full_output(&fresh.worker));
    // The plugin went back too: what the restored state does not break is a change again, and account 7, which it
    // does, is none.
    set(&mut s, 7, -2);
    assert_eq!(
        run.flush(&s, &[5]),
        [alert("account", 5, true), alert("pool", 0, true)]
    );
}

/// The replay fixture, a flush per transaction. One account's balance goes below, to unknown and back to zero, a step
/// at every 64th transaction that touches it, and a pool empties and fills with it; another account breaks untouched.
#[test]
fn after_every_flush_no_alert_is_on_that_the_full_pass_does_not_find() {
    const UNTOUCHED: u32 = u32::MAX;
    let (mut s, blocks) = risex_testkit::replay_fixture(100);
    // A token no event of the fixture names, followed as a pool too.
    assert_eq!(s.manager_balance(&USDC), None);
    s.set_token_decimals(USDC, 6);
    fill(&mut s, USDC, 1);
    s.report_touched(true);
    s.take_touched();
    let mut run = Run::start(&s);
    let (mut subject, mut hits, mut steps) = (None, 0, 0);
    let mut on = BTreeSet::new();
    // The broken accounts noted since they broke.
    let mut noted = BTreeSet::new();
    let (mut raised, mut cleared) = (0, 0);
    for (index, block) in blocks.iter().enumerate() {
        s.begin_block(block.timestamp);
        let last = block.txs.last().unwrap().tx_index;
        for tx in &block.txs {
            s.apply_tx(&tx.logs);
            s.opened_markets();
            s.take_inexact();
            let touched = s.take_touched();
            if index >= 9 && subject.is_none() {
                subject = touched.users.first().copied();
                set(&mut s, UNTOUCHED, -5);
            }
            let hit = subject.is_some_and(|user| touched.users.contains(&user));
            let stepped = hit && hits % 64 == 0;
            hits += usize::from(hit);
            if stepped {
                set(&mut s, subject.unwrap(), [-5, -1, -5, 0][steps % 4]);
                fill(&mut s, USDC, u64::from(steps % 3 != 0));
                steps += 1;
            }
            let users: Vec<u32> = touched.users.iter().chain(&touched.spot).copied().collect();
            let alerts = run.flush(&s, &users);
            // Between these flushes no verdict of the table can change, and a full pass in a debug build is slow.
            let check = stepped || !alerts.is_empty() || tx.tx_index == last;
            for alert in alerts {
                let key = (alert.name, alert.subject);
                if alert.active {
                    assert!(on.insert(key), "{key:?} raised twice");
                    raised += 1;
                } else {
                    assert!(on.remove(&key), "{key:?} cleared and not on");
                    cleared += 1;
                }
            }
            noted.extend(users.iter().copied().map(Owner::Account));
            if !check {
                continue;
            }

            let full = check_all_with(TABLE, |_| true, &s);
            for (name, subject) in &on {
                assert!(
                    full.broken
                        .iter()
                        .any(|b| (b.rule.alert, b.owner.subject()) == (*name, *subject))
                        || full.unknown.iter().any(|(id, _)| id == name),
                    "{name} {subject} is on and the full pass does not find it"
                );
            }
            let cheap: Vec<_> = full
                .broken
                .iter()
                .filter(|b| {
                    b.rule.cost == Cost::Cheap && b.rule.kind == Kind::Protocol && b.rule.alarm
                })
                .map(|b| (b.rule.alert, b.owner))
                .collect();
            noted.retain(|owner| cheap.iter().any(|(_, broken)| broken == owner));
            for (name, owner) in cheap {
                let asked = !matches!(owner, Owner::Account(_)) || noted.contains(&owner);
                assert_eq!(
                    on.contains(&(name, owner.subject())),
                    asked,
                    "{name} {owner:?}"
                );
            }
        }
    }
    assert!(steps > 8, "{steps} steps: the account was hardly touched");
    assert!(
        raised > 4 && cleared > 4,
        "{raised} raised, {cleared} cleared"
    );
}
