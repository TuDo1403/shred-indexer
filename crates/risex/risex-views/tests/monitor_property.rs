//! The monitor against the full pass over random populations and random histories: mark moves, collateral
//! and position changes, flushes, seals, rollbacks, resets of one shard with and without a doubt held, and
//! reads of a stale feed (register rows 77, 79; `DESIGN.md`, "Suspect and settled" and "Rollback republish").
//!
//! After every flush the units the shards hold equal the full pass over the same state. After every rollback
//! they equal a fresh start from the restored state, and no shard holds a doubt. A shard that was reset is
//! given back the units of its accounts and the doubt the others hold. Each branch that matters (a rollback
//! with notes unpublished, a reset in a doubt, a seal that moves the time out of the feed's range) is counted
//! and the run fails if one was never reached: a property that never gets there proves nothing about it.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use common::{
    Monitor, NOW, USDC, W, add_market_apart, assert_equals_sweep, assert_rows, i, scale_mark,
    state, sweep_unhealthy,
};
use proptest::{prelude::*, test_runner::TestRunner};
use risex_state::{
    position::{MarginMode, Position},
    state::State,
};
use risex_views::{At, Shard, Update, shard_of};

#[derive(Debug, Clone)]
struct Setup {
    markets: u16,
    shards: usize,
    wake: bool,
    users: Vec<UserSpec>,
}

#[derive(Debug, Clone)]
struct UserSpec {
    /// Stored collateral in whole units.
    collateral: i64,
    /// `(market index, size in quarter units, isolated)`.
    legs: Vec<(u16, i64, bool)>,
}

#[derive(Debug, Clone, Copy)]
enum Mutation {
    /// The mark of a market moves by this many basis points.
    Mark { market: u16, bp: i64 },
    /// A user's collateral becomes this many whole units.
    Balance { user: u32, units: i64 },
    /// A user's position in a market becomes this many quarter units long (negative: short).
    Size { user: u32, market: u16, size: i64 },
}

#[derive(Debug, Clone, Copy)]
enum Op {
    /// A transaction: the state changes and the publisher notes it; `errors` is a reducer error.
    Tx { mutation: Mutation, errors: bool },
    /// Published at once, then compared with the full pass.
    Flush,
    /// A seal: published, the block's time moves, the publisher is told, pending and sealed agree.
    Seal { advance: u64 },
    /// A seal whose block time is far past the feeds' (every unit unknown) and back.
    Stale,
    /// Pending is replaced by the sealed state.
    Rollback,
    /// A shard thread that fell behind is reset and sent its accounts again.
    Reset { shard: usize },
    /// The sealed side's checks passed the doubt.
    Settle,
}

fn setup() -> impl Strategy<Value = Setup> {
    (
        1..=3u16,
        prop::sample::select(vec![1usize, 2, 4]),
        any::<bool>(),
    )
        .prop_flat_map(|(markets, shards, wake)| {
            let leg = (0..markets, -8..=8i64, prop::bool::weighted(0.25));
            let user = (-60..=60i64, prop::collection::vec(leg, 0..=3))
                .prop_map(|(collateral, legs)| UserSpec { collateral, legs });
            prop::collection::vec(user, 1..=6).prop_map(move |users| Setup {
                markets,
                shards,
                wake,
                users,
            })
        })
}

fn mutation(setup: &Setup) -> impl Strategy<Value = Mutation> + use<> {
    let (markets, users) = (setup.markets, setup.users.len() as u32);
    prop_oneof![
        4 => (0..markets, -3_000..=3_000i64).prop_map(|(market, bp)| Mutation::Mark { market, bp }),
        2 => (0..users, -60..=60i64).prop_map(|(user, units)| Mutation::Balance { user, units }),
        2 => (0..users, 0..markets, -8..=8i64)
            .prop_map(|(user, market, size)| Mutation::Size { user, market, size }),
    ]
}

fn ops(setup: &Setup) -> impl Strategy<Value = Vec<Op>> + use<> {
    let (shards, mutation) = (setup.shards, mutation(setup));
    let op = prop_oneof![
        10 => (mutation, prop::bool::weighted(0.1))
            .prop_map(|(mutation, errors)| Op::Tx { mutation, errors }),
        4 => Just(Op::Flush),
        3 => (0..=5u64).prop_map(|advance| Op::Seal { advance }),
        1 => Just(Op::Stale),
        2 => Just(Op::Rollback),
        2 => (0..shards).prop_map(|shard| Op::Reset { shard }),
        1 => Just(Op::Settle),
    ];
    prop::collection::vec(op, 1..40)
}

/// Market ids are 1-based; `index` is 0-based. The mark is 100, and a position opens at it.
fn position(size: i64, isolated: bool) -> Position {
    let size = i128::from(size) * W / 4;
    Position {
        size,
        quote: -size * 100,
        last_funding: 0,
        leverage: 10,
        margin_mode: if isolated {
            MarginMode::Isolated
        } else {
            MarginMode::Cross
        },
        isolated_balance: if isolated { (20 * W) as u128 } else { 0 },
    }
}

fn start(setup: &Setup) -> State {
    let mut s = state();
    for market in 2..=setup.markets {
        add_market_apart(&mut s, market);
    }
    for (user, spec) in setup.users.iter().enumerate() {
        let user = user as u32 + 1;
        s.set_balance(USDC, user, i(i128::from(spec.collateral) * W));
        for &(market, size, isolated) in &spec.legs {
            s.set_position(market + 1, user, position(size, isolated));
        }
    }
    s
}

static FLUSHES: AtomicUsize = AtomicUsize::new(0);
static UNHEALTHY: AtomicUsize = AtomicUsize::new(0);
static ROLLBACKS: AtomicUsize = AtomicUsize::new(0);
static ROLLBACKS_WITH_NOTES: AtomicUsize = AtomicUsize::new(0);
static ROLLBACKS_IN_DOUBT: AtomicUsize = AtomicUsize::new(0);
static RESETS: AtomicUsize = AtomicUsize::new(0);
static RESETS_IN_DOUBT: AtomicUsize = AtomicUsize::new(0);
static STALE_READS: AtomicUsize = AtomicUsize::new(0);
static SETTLES: AtomicUsize = AtomicUsize::new(0);
static SEALS: AtomicUsize = AtomicUsize::new(0);

fn hit(counter: &AtomicUsize) {
    counter.fetch_add(1, Relaxed);
}

/// Applies an update to a shard, the way a shard thread does.
fn deliver(shards: &mut [Shard], to: Option<usize>, update: Update) {
    let mut changes = Vec::new();
    match to {
        Some(shard) => shards[shard].apply(update, &mut changes),
        None => {
            for shard in shards {
                shard.apply(update.clone(), &mut changes);
            }
        }
    }
}

struct Run {
    state: State,
    /// Pending and sealed agree at the last seal.
    sealed: State,
    monitor: Monitor,
    block: u64,
    /// Seconds past [`NOW`] of the pending state's time.
    time: u64,
    noted: bool,
    /// Whether a doubt was published since the last settle or rollback.
    doubt: bool,
    doubt_at: Option<At>,
    shards: usize,
    wake: bool,
}

impl Run {
    fn new(setup: &Setup) -> Self {
        let mut state = start(setup);
        let sealed = state.clone();
        let monitor = Monitor::start_wake(&mut state, setup.shards, setup.wake);
        Self {
            state,
            sealed,
            monitor,
            block: 1,
            time: 0,
            noted: false,
            doubt: false,
            doubt_at: None,
            shards: setup.shards,
            wake: setup.wake,
        }
    }

    fn flush(&mut self) {
        self.monitor.flush(&self.state);
        self.noted = false;
        hit(&FLUSHES);
        if self.doubt && self.doubt_at.is_none() {
            self.doubt_at = self.monitor.shards[0].suspect();
        }
    }

    fn check(&self, at: &str) {
        assert_equals_sweep(&self.monitor, &self.state);
        assert_rows(&self.monitor, &self.state, at);
        let doubts: Vec<_> = self.monitor.shards.iter().map(Shard::suspect).collect();
        assert!(
            doubts.iter().all(|d| d.is_some() == self.doubt),
            "{at}: shards hold {doubts:?}, a doubt is {}",
            self.doubt
        );
        assert!(
            doubts.windows(2).all(|pair| pair[0] == pair[1]),
            "{at}: shards disagree on where the doubt began: {doubts:?}"
        );
        if !sweep_unhealthy(&self.state).is_empty() {
            hit(&UNHEALTHY);
        }
    }

    fn apply(&mut self, op: Op) {
        match op {
            Op::Tx { mutation, errors } => {
                match mutation {
                    Mutation::Mark { market, bp } => {
                        scale_mark(&mut self.state, market + 1, (10_000 + bp) as u64, 10_000);
                    }
                    Mutation::Balance { user, units } => {
                        let user = user + 1;
                        self.state.set_balance(USDC, user, i(i128::from(units) * W));
                    }
                    Mutation::Size { user, market, size } => {
                        let (user, market) = (user + 1, market + 1);
                        let was = self.state.position(market, user);
                        let new = position(size, was.margin_mode == MarginMode::Isolated);
                        self.state.set_position(market, user, new);
                    }
                }
                self.monitor.note_tx(&mut self.state, errors, self.block);
                self.noted = true;
                self.doubt |= errors;
            }
            Op::Flush => {
                self.flush();
                self.check("after a flush");
            }
            Op::Seal { advance } => self.seal(advance),
            Op::Stale => {
                self.flush();
                self.state.begin_block(NOW + 1_000);
                self.monitor.time_moved(&self.state);
                hit(&STALE_READS);
                self.check("with every feed stale");
                // And back: the next seal brings the time into the feeds' range again.
                self.state.begin_block(NOW + self.time);
                self.monitor.time_moved(&self.state);
                self.check("with the feeds fresh again");
            }
            Op::Rollback => {
                hit(&ROLLBACKS);
                if self.noted {
                    hit(&ROLLBACKS_WITH_NOTES);
                }
                if self.doubt {
                    hit(&ROLLBACKS_IN_DOUBT);
                }
                self.state.restore_from(&self.sealed);
                self.monitor.rolled_back(&self.state);
                self.noted = false;
                self.doubt = false;
                self.doubt_at = None;
                self.check("after a rollback");
                let mut again = self.state.clone();
                let fresh = Monitor::start_wake(&mut again, self.shards, self.wake);
                assert_eq!(
                    self.monitor.units(),
                    fresh.units(),
                    "a rollback is a fresh start from the restored state"
                );
            }
            Op::Reset { shard } => {
                if self.noted {
                    self.flush();
                }
                hit(&RESETS);
                if self.doubt {
                    hit(&RESETS_IN_DOUBT);
                }
                let mut changes = Vec::new();
                self.monitor.shards[shard].apply(Update::Reset, &mut changes);
                let mut updates = Vec::new();
                let suspect = self.doubt.then_some(self.doubt_at).flatten();
                let shards = self.shards;
                self.monitor.publisher.republish(
                    &self.state,
                    |user| shard_of(user, shards) == shard,
                    suspect,
                    &mut |_, update| updates.push(update),
                );
                for update in updates {
                    self.monitor.shards[shard].apply(update, &mut changes);
                }
                self.check("after a shard was reset");
            }
            Op::Settle => {
                if self.noted {
                    self.flush();
                }
                if self.doubt {
                    let monitor = &mut self.monitor;
                    monitor
                        .publisher
                        .settled(&mut |to, update| deliver(&mut monitor.shards, to, update));
                    self.doubt = false;
                    self.doubt_at = None;
                    hit(&SETTLES);
                    self.check("after the doubt was settled");
                }
            }
        }
    }

    fn seal(&mut self, advance: u64) {
        if self.noted {
            self.flush();
        }
        self.time += advance;
        self.state.begin_block(NOW + self.time);
        self.monitor.time_moved(&self.state);
        self.monitor.publisher.sealed(self.block);
        self.sealed = self.state.clone();
        self.block += 1;
        hit(&SEALS);
        self.check("after a seal");
    }
}

fn run(setup: &Setup, ops: &[Op]) -> Result<(), TestCaseError> {
    let mut run = Run::new(setup);
    run.check("at the start");
    for op in ops {
        // A panic of the checks is the failure; proptest shrinks the case that causes it.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run.apply(*op)));
        prop_assert!(outcome.is_ok(), "{op:?} broke an equality");
    }
    if run.noted {
        run.flush();
        run.check("at the end");
    }
    Ok(())
}

fn runner(cases: u32) {
    let mut runner = TestRunner::new(ProptestConfig::with_cases(cases));
    runner
        .run(
            &setup().prop_flat_map(|setup| {
                let ops = ops(&setup);
                (Just(setup), ops)
            }),
            |(setup, ops)| run(&setup, &ops),
        )
        .unwrap();
}

#[test]
fn the_monitor_equals_the_full_pass_under_resets_rollbacks_and_doubt() {
    runner(256);
    for (name, counter) in [
        ("a flush", &FLUSHES),
        ("an unhealthy unit at a check", &UNHEALTHY),
        ("a seal", &SEALS),
        ("a rollback", &ROLLBACKS),
        ("a rollback with notes unpublished", &ROLLBACKS_WITH_NOTES),
        ("a rollback in a doubt", &ROLLBACKS_IN_DOUBT),
        ("a reset of a shard", &RESETS),
        ("a reset of a shard in a doubt", &RESETS_IN_DOUBT),
        ("a read of a stale feed", &STALE_READS),
        ("a settled doubt", &SETTLES),
    ] {
        assert!(counter.load(Relaxed) > 0, "never reached: {name}");
    }
}

#[test]
#[ignore = "20,000 cases: run with `cargo test --release -p risex-views --test monitor_property -- --ignored`"]
fn the_monitor_equals_the_full_pass_on_20000_random_histories() {
    runner(20_000);
}
