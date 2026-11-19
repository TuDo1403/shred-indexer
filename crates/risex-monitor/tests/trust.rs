//! `Trust`, the consumer's belief in the pending state, over random sequences of its six calls (register rows
//! 75, 76, 79, 87).
//!
//! The reference is a few counters kept here, written from what the monitor promises its consumer (a doubt is
//! announced once, is withdrawn only once the sealed side's checks passed the block it began at, and is never
//! withdrawn after the run went on past a cause), not from the code of `Trust`.
#![allow(clippy::unwrap_used, missing_docs)]

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use proptest::{prelude::*, test_runner::TestRunner};
use risex_monitor::trust::{Told, Trust};
use risex_views::At;

#[derive(Debug, Clone, Copy)]
enum Op {
    Failed(u64),
    Stopped(u64),
    Condemned(u64),
    SealedThrough(u64),
    RolledBack(bool),
}

/// Blocks are drawn from a small range so that a clearing block meets a doubt's block often.
fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0..8u64).prop_map(Op::Failed),
        2 => (0..8u64).prop_map(Op::Stopped),
        2 => (0..8u64).prop_map(Op::Condemned),
        6 => (0..8u64).prop_map(Op::SealedThrough),
        2 => any::<bool>().prop_map(Op::RolledBack),
    ]
}

const fn at(block: u64) -> At {
    At { block, tx: 0 }
}

/// How often each branch was reached over the whole run: a property that never reaches one proves nothing
/// about it.
static SETTLED: AtomicUsize = AtomicUsize::new(0);
static SUSPECT_BY_FAILED: AtomicUsize = AtomicUsize::new(0);
static SUSPECT_BY_STOPPED: AtomicUsize = AtomicUsize::new(0);
static SUSPECT_BY_CONDEMNED: AtomicUsize = AtomicUsize::new(0);
static REFUSED_WHILE_CONDEMNED: AtomicUsize = AtomicUsize::new(0);
static LOST: AtomicUsize = AtomicUsize::new(0);
static RECOVERED_FRESH: AtomicUsize = AtomicUsize::new(0);
static TOLD_AGAIN_AFTER_ROLLBACK: AtomicUsize = AtomicUsize::new(0);

fn hit(counter: &AtomicUsize) {
    counter.fetch_add(1, Relaxed);
}

fn run(ops: &[Op]) -> Result<(), TestCaseError> {
    let mut trust = Trust::default();
    // The reference: where the current doubt began, how many times it was announced, whether the run went on
    // past a cause, whether pending's state is a stand-in.
    let (mut since, mut announced, mut condemned, mut lost) = (None::<u64>, 0, false, false);
    // The newest block of a failure or stop in the doubt: the checks must reach it to settle.
    let mut until = 0;
    for op in ops {
        match *op {
            Op::Failed(b) | Op::Stopped(b) | Op::Condemned(b) => {
                let was_doubt = since.is_some();
                let told = match *op {
                    Op::Failed(_) => trust.failed(at(b)),
                    Op::Stopped(_) => trust.stopped(at(b)),
                    _ => trust.condemned(at(b)),
                };
                if matches!(op, Op::Condemned(_)) {
                    condemned = true;
                }
                if was_doubt {
                    prop_assert_eq!(
                        told,
                        Told::Nothing,
                        "a doubt already told is not told again"
                    );
                    // A first condemnation also raises it, but nothing settles a condemned run.
                    if !matches!(op, Op::Condemned(_)) {
                        until = until.max(b);
                    }
                } else {
                    prop_assert_eq!(told, Told::Suspect(at(b)));
                    since = Some(b);
                    until = b;
                    announced += 1;
                    prop_assert_eq!(announced, 1, "a doubt is announced once");
                    hit(match op {
                        Op::Failed(_) => &SUSPECT_BY_FAILED,
                        Op::Stopped(_) => &SUSPECT_BY_STOPPED,
                        _ => &SUSPECT_BY_CONDEMNED,
                    });
                }
            }
            Op::SealedThrough(cleared) => {
                let told = trust.sealed_through(cleared);
                match (since, condemned) {
                    (Some(_), false) if until <= cleared => {
                        prop_assert_eq!(told, Told::Settled);
                        hit(&SETTLED);
                        since = None;
                        announced = 0;
                    }
                    (Some(_), true) if until <= cleared => {
                        prop_assert_eq!(told, Told::Nothing, "never settled after a condemnation");
                        hit(&REFUSED_WHILE_CONDEMNED);
                    }
                    _ => prop_assert_eq!(told, Told::Nothing),
                }
            }
            Op::RolledBack(completed) => {
                let told = trust.rolled_back(completed);
                lost = !completed;
                if completed {
                    // The restored state is the sealed one: the doubts of the pending state are over, except
                    // that a condemned run's sealed state is itself not one to trust.
                    announced = 0;
                    if condemned {
                        let cause = trust.suspect().unwrap();
                        prop_assert_eq!(told, Told::Suspect(cause));
                        since = Some(cause.block);
                        until = cause.block;
                        announced = 1;
                        hit(&TOLD_AGAIN_AFTER_ROLLBACK);
                    } else {
                        prop_assert_eq!(told, Told::Nothing);
                        since = None;
                        // Row 79: with nothing condemned, a completed rollback leaves nothing behind.
                        prop_assert_eq!(&trust, &Trust::default());
                        hit(&RECOVERED_FRESH);
                    }
                } else {
                    prop_assert_eq!(told, Told::Nothing);
                    hit(&LOST);
                }
            }
        }
        prop_assert_eq!(trust.suspect().map(|at| at.block), since);
        prop_assert_eq!(trust.may_publish(), !lost);
    }
    Ok(())
}

#[test]
fn trust_keeps_its_promises_over_random_sequences() {
    let mut runner = TestRunner::new(ProptestConfig::with_cases(2_000));
    runner
        .run(&prop::collection::vec(op(), 0..40), |ops| run(&ops))
        .unwrap();
    for (name, counter) in [
        ("settled", &SETTLED),
        ("suspect by a failed transaction", &SUSPECT_BY_FAILED),
        ("suspect by a stop", &SUSPECT_BY_STOPPED),
        ("suspect by a condemnation", &SUSPECT_BY_CONDEMNED),
        ("settling refused while condemned", &REFUSED_WHILE_CONDEMNED),
        ("a rollback that did not complete", &LOST),
        ("a completed rollback that left nothing", &RECOVERED_FRESH),
        (
            "a doubt told again after a rollback",
            &TOLD_AGAIN_AFTER_ROLLBACK,
        ),
    ] {
        assert!(counter.load(Relaxed) > 0, "never reached: {name}");
    }
}

#[test]
fn a_doubt_is_settled_only_once_the_checks_passed_its_block() {
    let mut trust = Trust::default();
    assert_eq!(trust.failed(at(5)), Told::Suspect(at(5)));
    assert_eq!(trust.sealed_through(4), Told::Nothing);
    assert_eq!(trust.sealed_through(5), Told::Settled);
    assert_eq!(trust.sealed_through(6), Told::Nothing);
    assert_eq!(trust, Trust::default());
}

/// Found by the model of `bin/risex-indexer/tests/trust_model.rs`: a transaction fails at block 10 and another
/// at block 11 (pending runs ahead of the sealed side), then the sealed side passes block 10. The doubt began
/// at 10, but the failure at 11 is in pending's state and the sealed side has not looked at it: the consumer
/// is not told the doubt is over before the checks reach block 11. Before the fix it was told at block 10,
/// and a failure that the sealed side then finds clean (the pending state differing from the sealed one) was
/// never told again.
#[test]
fn a_doubt_is_not_settled_while_a_later_failure_is_unchecked() {
    let mut trust = Trust::default();
    assert_eq!(trust.failed(at(10)), Told::Suspect(at(10)));
    assert_eq!(trust.failed(at(11)), Told::Nothing);
    assert_eq!(trust.sealed_through(10), Told::Nothing);
    assert_eq!(trust.suspect(), Some(at(10)), "the doubt still began at 10");
    assert_eq!(trust.sealed_through(11), Told::Settled);
    assert_eq!(trust, Trust::default());
}

/// A pending failure at block 5, then the run goes on past a cause at block 8, and the checks come as far as
/// block 7: the doubt of block 5 is not withdrawn, since the state is not trusted from block 8 on.
#[test]
fn an_earlier_doubt_is_not_settled_once_the_run_is_condemned() {
    let mut trust = Trust::default();
    assert_eq!(trust.failed(at(5)), Told::Suspect(at(5)));
    assert_eq!(trust.condemned(at(8)), Told::Nothing);
    assert_eq!(trust.sealed_through(7), Told::Nothing);
    assert!(trust.suspect().is_some());
}

#[test]
fn a_rollback_that_did_not_complete_withholds_publishing_until_one_does() {
    let mut trust = Trust::default();
    assert!(trust.may_publish());
    assert_eq!(trust.rolled_back(false), Told::Nothing);
    assert!(!trust.may_publish());
    assert_eq!(trust.rolled_back(false), Told::Nothing);
    assert!(!trust.may_publish());
    assert_eq!(trust.rolled_back(true), Told::Nothing);
    assert!(trust.may_publish());
}
