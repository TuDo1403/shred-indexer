//! The consumer's trust in the pending state, over every interleaving of the pending side and a stand-in for
//! the sealed side (register rows 74, 75, 76, 87).
//!
//! # What is real, what stands in
//!
//! Real: the `Orderer` (fed shreds, gaps and sealed blocks, with the faults of `risex-order/tests/model.rs`)
//! and `Trust`, the value the monitor keeps of what its consumer may believe. The pending side's handling of
//! each `Ordered` item is `pending.rs`'s `on_item` for the calls that reach `Trust`: a transaction that fails
//! (`note_tx` with errors), a seal (`sealed_through` with the sealed side's `cleared`, then `condemned` when
//! the sealed side went on past a cause), a rollback (a copy asked of the sealed side, then `rolled_back`),
//! and the end of the run on a stop (`rolled_back(false)` when the copy never came, then `stopped`).
//!
//! Stands in for `sealed.rs` (`SealedSide::on_block`, `Progress`, `copy_for_pending`): a counter of the
//! blocks handed over (`sent`), a counter of those applied (`passed`), and the three facts the pending side
//! reads: `cleared` (the last block whose checks passed; it stands still once a cause was passed over),
//! `condemned` (the first cause the run went on past), `stopped` (the cause the run ended on). A block of
//! the chain is either clean or carries a cause (`Chain::bad`), and `Chain::stop` says whether a cause ends
//! the run (`OnError::Stop`) or the run goes on (`OnError::Continue`). The copy is answered only once every
//! block sent before the request is applied, which is what the channel's order gives the real code.
//!
//! Left out: the reducer and its state (a pending transaction fails only when the model says it does, independently of the chain's cause: it stands for a pending state that differs from the sealed
//! one, and a cause only the sealed side checks); storage reads, files and snapshots; the channel's capacity (the hand-over never waits) and the
//! hurry; a stop that could not be recorded; more than one shard; time. The `MAX_AHEAD` window is not
//! reached (see `risex-order/tests/model.rs`).
#![allow(
    clippy::unwrap_used,
    clippy::missing_const_for_fn,
    clippy::too_many_lines,
    missing_docs
)]

use std::{
    collections::{VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    time::Instant,
};

use alloy::primitives::{Address, B256, Bytes, Log};
use risex_monitor::trust::{Told, Trust};
use risex_order::{Ordered, Orderer};
use risex_source::{
    Block, TxLogs,
    shred::{self, Receipt, Shred, ShredTx, Tx},
};
use risex_views::At;
use stateright::{Checker, Model, Property};

/// The snapshot's block is `START - 1`.
const START: u64 = 10;

fn seed_of(block: usize, shreds: u32, idx: u32) -> u8 {
    1 + (block as u32 * shreds + idx) as u8
}

fn shred_of(number: u64, idx: u32, seed: u8, changed: bool) -> Shred {
    Shred {
        block_number: number,
        block_timestamp: number * 10,
        shred_idx: idx,
        transactions: vec![ShredTx {
            transaction: Tx {
                from: None,
                to: None,
                input: Bytes::new(),
                hash: B256::repeat_byte(seed),
            },
            receipt: Receipt {
                status: Some(1),
                logs: vec![shred::Log {
                    address: Address::repeat_byte(seed),
                    topics: vec![B256::repeat_byte(seed)],
                    data: if changed {
                        Bytes::from_static(b"changed")
                    } else {
                        Bytes::from(vec![seed])
                    },
                }],
            },
        }],
        state_changes: Default::default(),
    }
}

fn sealed_of(number: u64, seeds: &[u8]) -> Block {
    Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(0xb0),
        timestamp: number * 10,
        txs: seeds
            .iter()
            .zip(0..)
            .map(|(seed, tx_index)| TxLogs {
                tx_index,
                tx_hash: B256::repeat_byte(*seed),
                from: Address::ZERO,
                first_log_index: 0,
                logs: vec![Log::new_unchecked(
                    Address::repeat_byte(*seed),
                    vec![B256::repeat_byte(*seed)],
                    Bytes::from(vec![*seed]),
                )],
            })
            .collect(),
    }
}

/// One step of the environment or of one of the two sides. The `usize` is the index of a block in the chain;
/// the shred meant is that block's next undelivered one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Deliver(usize),
    Drop(usize),
    ChangedLog(usize),
    Gap,
    /// The next sealed block arrives from the node, in order.
    Source,
    /// The pending side takes the next item the orderer gave it.
    Step,
    /// The same, and the transaction fails of itself: pending's state differs from the sealed one.
    StepFailing,
    /// The sealed side applies the next block handed over.
    SealedStep,
    /// The sealed side answers the pending side's request for a copy of its state.
    Answer,
    /// The pending side sees that the sealed side ended the run.
    Notice,
}

/// What the last step told the consumer, as a code: the coverage properties read it.
const NOTHING: u8 = 0;
const BY_FAILURE: u8 = 1;
const SETTLED: u8 = 2;
const BY_CONDEMNATION: u8 = 3;
const BY_STOP: u8 = 4;
const AFTER_ROLLBACK: u8 = 5;
const ROLLED_BACK_QUIETLY: u8 = 6;

struct World {
    orderer: Orderer,
    trust: Trust,
    queue: VecDeque<Ordered>,
    delivered: Vec<u32>,
    source_seals: usize,
    // The sealed side's stand-in.
    sent: usize,
    passed: usize,
    cleared: u64,
    condemned: Option<u64>,
    stopped: Option<u64>,
    ended: bool,
    /// A copy was asked for when this many blocks had been sent.
    awaiting: Option<usize>,
    /// Pending's state is the empty stand-in `restore` puts in its place until the copy comes.
    stand_in: bool,
    finished: bool,
    // What the consumer was told, and what the checks read.
    belief_suspect: bool,
    told_condemned: bool,
    /// The newest block of a transaction that failed since pending's state was last replaced.
    open_failure: Option<u64>,
    bad_settle: bool,
    bad_copy: bool,
    /// Settled was told in a step that could read the sealed side's condemnation.
    bad_past_cause: bool,
    /// A step that could read the condemnation left the consumer unsuspecting.
    bad_unaware: bool,
    last: (u8, u64),
}

impl World {
    fn new(chain: &Chain) -> Self {
        Self {
            orderer: Orderer::new(START),
            trust: Trust::default(),
            queue: VecDeque::new(),
            delivered: vec![0; chain.blocks.len()],
            source_seals: 0,
            sent: 0,
            passed: 0,
            cleared: START - 1,
            condemned: None,
            stopped: None,
            ended: false,
            awaiting: None,
            stand_in: false,
            finished: false,
            belief_suspect: false,
            told_condemned: false,
            open_failure: None,
            bad_settle: false,
            bad_copy: false,
            bad_past_cause: false,
            bad_unaware: false,
            last: (NOTHING, 0),
        }
    }

    fn passed_block(&self) -> u64 {
        START - 1 + self.passed as u64
    }

    /// Records what the consumer was told. `code` says what a `Suspect` is for.
    fn tell(&mut self, told: Told, code: u8) {
        match told {
            Told::Nothing => {}
            Told::Suspect(at) => {
                self.belief_suspect = true;
                self.last = (code, at.block);
            }
            Told::Settled => {
                self.belief_suspect = false;
                self.last = (SETTLED, 0);
            }
        }
    }

    fn apply(&mut self, chain: &Chain, act: Act) {
        self.last = (NOTHING, 0);
        match act {
            Act::Deliver(b) | Act::Drop(b) | Act::ChangedLog(b) => {
                let (idx, seed) = (
                    self.delivered[b],
                    seed_of(b, chain.shreds, self.delivered[b]),
                );
                self.delivered[b] += 1;
                if act != Act::Drop(b) {
                    let shred = shred_of(START + b as u64, idx, seed, act == Act::ChangedLog(b));
                    let mut out = Vec::new();
                    self.orderer.on_shred(shred, None, &mut out);
                    self.queue.extend(out);
                }
            }
            Act::Gap => self.orderer.on_gap(),
            Act::Source => {
                let mut out = Vec::new();
                self.orderer
                    .on_sealed(chain.blocks[self.source_seals].clone(), &mut out)
                    .unwrap();
                self.source_seals += 1;
                self.queue.extend(out);
            }
            Act::Step => self.step(false),
            Act::StepFailing => self.step(true),
            Act::SealedStep => self.sealed_step(chain),
            Act::Answer => {
                let asked = self.awaiting.take().unwrap();
                // The copy is of the sealed state with exactly the blocks handed over before the request.
                self.bad_copy |= self.passed != asked || self.sent != asked;
                self.stand_in = false;
                self.open_failure = None;
                // `Publisher::rolled_back` republishes from the restored state and tells the shards the
                // doubt is over; a condemned run's doubt is told again after it.
                self.belief_suspect = false;
                // `pending.rs` reads the condemnation the sealed side answered with before `rolled_back`.
                if let Some(block) = self.condemned {
                    self.told_condemned = true;
                    self.trust.condemned(At { block, tx: 0 });
                }
                let told = self.trust.rolled_back(true);
                self.tell(told, AFTER_ROLLBACK);
                if told == Told::Nothing {
                    self.last = (ROLLED_BACK_QUIETLY, 0);
                }
                // The sealed side answered after applying every block sent, so its condemnation, if any,
                // is readable now.
                self.bad_unaware |= self.condemned.is_some() && !self.belief_suspect;
            }
            Act::Notice => self.finish(),
        }
    }

    /// `pending.rs`, `on_item`, for what reaches `Trust`.
    fn step(&mut self, fails_of_itself: bool) {
        match self.queue.pop_front().unwrap() {
            Ordered::Tx { block, tx, .. } => {
                // A cause the sealed side finds need not fail a transaction of pending (an unconfirmed
                // grid is a check of the sealed side only), and a transaction can fail where the sealed
                // side finds nothing: the two are independent.
                if fails_of_itself {
                    self.open_failure = Some(self.open_failure.map_or(block, |b| b.max(block)));
                    let told = self.trust.failed(At {
                        block,
                        tx: tx.tx_index,
                    });
                    self.tell(told, BY_FAILURE);
                }
            }
            Ordered::Seal { .. } => {
                // `pending.rs` reads the condemnation before it settles.
                if let Some(block) = self.condemned {
                    self.told_condemned = true;
                    let told = self.trust.condemned(At { block, tx: 0 });
                    self.tell(told, BY_CONDEMNATION);
                }
                let told = self.trust.sealed_through(self.cleared);
                if told == Told::Settled {
                    // A doubt is over while a failed transaction of a block the sealed side has not passed
                    // is still in pending's state.
                    self.bad_settle |= self.open_failure.is_some_and(|b| b > self.passed_block());
                    self.open_failure = None;
                    if self.condemned.is_some() {
                        self.bad_past_cause = true;
                    }
                }
                self.tell(told, BY_FAILURE);
                self.sent += 1;
            }
            Ordered::Rollback { .. } => {
                self.awaiting = Some(self.sent);
                self.stand_in = true;
            }
        }
    }

    /// `sealed.rs`, `on_block`, for what `Progress` carries.
    fn sealed_step(&mut self, chain: &Chain) {
        let carries_cause = chain.bad == Some(self.passed);
        let block = START + self.passed as u64;
        self.passed += 1;
        if carries_cause {
            if chain.stop {
                self.stopped = Some(block);
                self.ended = true;
            } else if self.condemned.is_none() {
                self.condemned = Some(block);
            }
        } else if self.condemned.is_none() {
            self.cleared = block;
        }
    }

    /// `pending.rs`, the end of `run`, and `finish_monitor`.
    fn finish(&mut self) {
        self.finished = true;
        if self.awaiting.is_some() {
            // The copy never came: `restore` broke off and the stand-in is not pending's state.
            self.trust.rolled_back(false);
        }
        if let Some(block) = self.stopped {
            let told = self.trust.stopped(At { block, tx: 0 });
            self.tell(told, BY_STOP);
        }
    }
}

fn hashed(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Everything the properties read and everything that tells two states apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Seen {
    orderer: u64,
    queue: u64,
    next_is_tx: bool,
    delivered: Vec<u32>,
    source_seals: usize,
    sent: usize,
    passed: usize,
    cleared: u64,
    condemned: Option<u64>,
    stopped: Option<u64>,
    ended: bool,
    awaiting: Option<usize>,
    stand_in: bool,
    finished: bool,
    belief_suspect: bool,
    told_condemned: bool,
    open_failure: Option<u64>,
    bad_settle: bool,
    bad_copy: bool,
    /// Settled was told in a step that could read the sealed side's condemnation.
    bad_past_cause: bool,
    /// A step that could read the condemnation left the consumer unsuspecting.
    bad_unaware: bool,
    last: (u8, u64),
    trust: u64,
    trust_suspect: bool,
    may_publish: bool,
}

impl World {
    fn seen(&self) -> Seen {
        Seen {
            orderer: hashed(&format!("{:?}", self.orderer)),
            queue: hashed(&format!("{:?}", self.queue)),
            next_is_tx: matches!(self.queue.front(), Some(Ordered::Tx { .. })),
            delivered: self.delivered.clone(),
            source_seals: self.source_seals,
            sent: self.sent,
            passed: self.passed,
            cleared: self.cleared,
            condemned: self.condemned,
            stopped: self.stopped,
            ended: self.ended,
            awaiting: self.awaiting,
            stand_in: self.stand_in,
            finished: self.finished,
            belief_suspect: self.belief_suspect,
            told_condemned: self.told_condemned,
            open_failure: self.open_failure,
            bad_settle: self.bad_settle,
            bad_copy: self.bad_copy,
            bad_past_cause: self.bad_past_cause,
            bad_unaware: self.bad_unaware,
            last: self.last,
            trust: hashed(&format!("{:?}", self.trust)),
            trust_suspect: self.trust.suspect().is_some(),
            may_publish: self.trust.may_publish(),
        }
    }
}

#[derive(Debug, Clone)]
struct State {
    history: Vec<Act>,
    seen: Seen,
}

impl PartialEq for State {
    fn eq(&self, other: &Self) -> bool {
        self.seen == other.seen
    }
}

impl Hash for State {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.seen.hash(state);
    }
}

struct Chain {
    blocks: Vec<Block>,
    shreds: u32,
    /// The block (index) in which the sealed side finds a cause. A pending transaction failing is a separate
    /// choice of the model (`Act::StepFailing`).
    bad: Option<usize>,
    /// A cause ends the run (`OnError::Stop`) instead of the run going on past it.
    stop: bool,
}

impl Chain {
    fn new(blocks: usize, shreds: u32, bad: Option<usize>, stop: bool) -> Self {
        let blocks = (0..blocks)
            .map(|b| {
                let seeds: Vec<u8> = (0..shreds).map(|i| seed_of(b, shreds, i)).collect();
                sealed_of(START + b as u64, &seeds)
            })
            .collect();
        Self {
            blocks,
            shreds,
            bad,
            stop,
        }
    }

    fn replay(&self, history: &[Act]) -> Seen {
        let mut world = World::new(self);
        for act in history {
            world.apply(self, *act);
        }
        world.seen()
    }
}

impl Model for Chain {
    type State = State;
    type Action = Act;

    fn init_states(&self) -> Vec<State> {
        vec![State {
            history: Vec::new(),
            seen: self.replay(&[]),
        }]
    }

    fn actions(&self, state: &State, actions: &mut Vec<Act>) {
        let s = &state.seen;
        let waiting = s.awaiting.is_some();
        if s.ended && !s.finished {
            actions.push(Act::Notice);
        }
        if !s.ended {
            if s.passed < s.sent {
                actions.push(Act::SealedStep);
            }
            if let Some(asked) = s.awaiting
                && s.passed == asked
            {
                actions.push(Act::Answer);
            }
        }
        if s.ended || s.finished {
            return;
        }
        let queue_empty = s.queue == hashed(&format!("{:?}", VecDeque::<Ordered>::new()));
        if !queue_empty && !waiting {
            actions.push(Act::Step);
            if s.next_is_tx {
                actions.push(Act::StepFailing);
            }
        }
        if queue_empty && !waiting {
            if s.source_seals < self.blocks.len() {
                actions.push(Act::Source);
            }
            for b in (0..self.blocks.len()).filter(|b| s.delivered[*b] < self.shreds) {
                actions.extend([Act::Deliver(b), Act::Drop(b), Act::ChangedLog(b)]);
            }
            actions.push(Act::Gap);
        }
    }

    fn next_state(&self, last: &State, action: Act) -> Option<State> {
        let mut history = last.history.clone();
        history.push(action);
        let seen = self.replay(&history);
        Some(State { history, seen })
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::always(
                "settled is never told while a failed transaction of a block the sealed side has not passed is in pending",
                |_: &Self, s: &State| !s.seen.bad_settle,
            ),
            Property::always(
                "after the run was condemned the consumer is not told it is settled",
                |_: &Self, s: &State| !s.seen.told_condemned || s.seen.belief_suspect,
            ),
            Property::always(
                "when the sealed side stopped, the last thing the consumer was told is suspect",
                |_: &Self, s: &State| {
                    !(s.seen.finished && s.seen.stopped.is_some()) || s.seen.belief_suspect
                },
            ),
            Property::always(
                "nothing is published from a stand-in",
                |_: &Self, s: &State| s.seen.may_publish != (s.seen.finished && s.seen.stand_in),
            ),
            Property::always(
                "settled is never told by a step that can read the sealed side's condemnation",
                |_: &Self, s: &State| !s.seen.bad_past_cause,
            ),
            Property::always(
                "a rollback answered by a condemned sealed side leaves the consumer suspicious",
                |_: &Self, s: &State| !s.seen.bad_unaware,
            ),
            Property::always(
                "a copy is of exactly the blocks sent before the request",
                |_: &Self, s: &State| !s.seen.bad_copy,
            ),
            Property::always(
                "the consumer was told a doubt exactly when the trust holds one",
                |_: &Self, s: &State| s.seen.belief_suspect == s.seen.trust_suspect,
            ),
        ];
        // What each configuration can reach: a cause in the first block keeps the checks from ever
        // advancing, so nothing settles; a clean chain has no cause to go on past or to stop on.
        let cause = self.bad.is_some();
        properties.push(Property::sometimes(
            "a transaction that fails makes the state suspect",
            |_: &Self, s: &State| s.seen.last.0 == BY_FAILURE,
        ));
        properties.push(Property::sometimes(
            "a rollback is answered quietly",
            |_: &Self, s: &State| s.seen.last.0 == ROLLED_BACK_QUIETLY,
        ));
        properties.push(Property::sometimes(
            "a copy is asked of a sealed side that is behind",
            |_: &Self, s: &State| s.seen.awaiting.is_some_and(|asked| s.seen.passed < asked),
        ));
        if self.bad != Some(0) {
            properties.push(Property::sometimes(
                "a doubt is settled",
                |_: &Self, s: &State| s.seen.last.0 == SETTLED,
            ));
        }
        // The pending side learns of a cause from the seal after the one the sealed side passed it at, so a
        // cause in the last block is not told within the bound.
        if self.bad == Some(0) && !self.stop {
            properties.push(Property::sometimes(
                "a cause the run goes on past is told",
                |_: &Self, s: &State| s.seen.last.0 == BY_CONDEMNATION,
            ));
        }
        // Three blocks: a cause in the first, the pending side told of it at the second seal, a rollback
        // at the third.
        if self.bad == Some(0) && !self.stop && self.blocks.len() >= 3 {
            properties.push(Property::sometimes(
                "a condemned doubt is told again after a rollback",
                |_: &Self, s: &State| s.seen.last.0 == AFTER_ROLLBACK,
            ));
        }
        if cause && self.stop {
            properties.push(Property::sometimes(
                "a stop is told at the end of the run",
                |_: &Self, s: &State| s.seen.last.0 == BY_STOP,
            ));
        }
        // A rollback whose copy is asked while the sealed side is still to pass the block that stops it.
        if self.bad == Some(0) && self.stop {
            properties.push(Property::sometimes(
                "the sealed side ends before it answers",
                |_: &Self, s: &State| s.seen.finished && s.seen.stand_in,
            ));
        }
        properties
    }
}

/// Checks every reachable state of one configuration, and prints its size and time for the write-up.
fn check(blocks: usize, shreds: u32, bad: Option<usize>, stop: bool) -> usize {
    let started = Instant::now();
    let chain = Chain::new(blocks, shreds, bad, stop);
    let checker = chain.checker().spawn_bfs().join();
    let states = checker.unique_state_count();
    println!(
        "trust model blocks={blocks} shreds={shreds} bad={bad:?} stop={stop}: {states} states, depth {}, {:.2?}",
        checker.max_depth(),
        started.elapsed()
    );
    checker.assert_properties();
    states
}

#[test]
fn the_consumer_is_never_told_settled_too_early_on_a_clean_chain() {
    assert!(check(2, 1, None, false) > 100);
}

#[test]
fn the_consumer_is_never_told_settled_too_early_when_a_cause_is_passed_over() {
    assert!(check(3, 1, Some(0), false) > 100);
    // The one chain in which a settle and a condemnation meet: a failure at block 10, a cause at 11.
    assert!(check(3, 1, Some(1), false) > 100);
}

#[test]
fn the_consumer_is_never_told_settled_too_early_when_a_cause_stops_the_run() {
    assert!(check(2, 1, Some(0), true) > 100);
    assert!(check(2, 1, Some(1), true) > 100);
}

#[test]
#[ignore = "the larger bound: run once for the write-up"]
fn the_larger_bounds_of_two_blocks_of_two_shreds_and_three_blocks_of_one() {
    for (bad, stop) in [
        (None, false),
        (Some(0), false),
        (Some(1), false),
        (Some(0), true),
        (Some(1), true),
    ] {
        assert!(check(2, 2, bad, stop) > 1000);
        assert!(check(3, 1, bad, stop) > 1000);
    }
}
