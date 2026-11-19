//! Every interleaving of shreds, faults and seals over a small chain, against the real `Orderer` and
//! `Follower` (register rows 71, 72, 73).
//!
//! The chain is fixed: `blocks` blocks of `shreds` shreds, one log-bearing transaction each. A state of the
//! model is what the real orderer and follower hold after a sequence of actions; `Orderer` is not `Clone`,
//! so a state keeps its history and the next state is computed by replaying it (the calls are pure).
//!
//! What the bounds leave out: no block is more than `blocks` past the sealed tip, so `MAX_AHEAD` (64) is
//! never reached (`tests/shreds.rs` holds its example); a shred carries exactly one transaction, so log-less
//! transactions, empty shreds and the storage text are not explored; seals arrive in order only.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    hash::{Hash, Hasher},
    time::Instant,
};

use alloy::primitives::{B256, Bytes, Log};
use common::{sealed, shred};
use risex_order::{Apply, Cause, Follower, MAX_AHEAD, Ordered, Orderer};
use risex_source::{Block, TxLogs};
use stateright::{Checker, Model, Property};

const START: u64 = 10;

/// Every log-bearing transaction applied, with its logs: a changed log is a different state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
struct Trace(Vec<(u64, B256, Vec<Log>)>);

impl Apply for Trace {
    fn apply(&mut self, block: u64, _timestamp: u64, tx: &TxLogs) {
        if !tx.logs.is_empty() {
            self.0.push((block, tx.tx_hash, tx.logs.clone()));
        }
    }
}

/// One step of the environment. The `usize` is the index of a block in the chain; the shred meant is that
/// block's next undelivered one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Deliver(usize),
    /// The stream lost it without saying so.
    Drop(usize),
    Twice(usize),
    ChangedLog(usize),
    ChangedTime(usize),
    Gap,
    /// The next sealed block, in order.
    Seal,
}

/// What a step of the orderer told the consumer, kept so that `sometimes` properties can ask for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Told {
    broken: bool,
    timestamp: bool,
    incomplete: bool,
    logs: bool,
    /// A block was completed from its receipts without a rollback.
    completed: bool,
    from_shreds: bool,
}

/// Everything the properties read, and everything that tells two states apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Seen {
    /// The orderer's whole state, buffers and counters included, as its `Debug` text.
    orderer: String,
    next_sealed: u64,
    pending_tip: u64,
    pending_ahead: bool,
    rollbacks: u64,
    pending: Trace,
    sealed: Trace,
    delivered: Vec<u32>,
    seals: usize,
    seal_refused: bool,
    /// Pending did not begin with sealed, or differed from it with nothing ahead, after some step.
    diverged: bool,
    told: Told,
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
    /// Off: shreds arrive whole, once and in chain order; only the time of each seal is free.
    faults: bool,
}

impl Chain {
    fn new(blocks: usize, shreds: u32, faults: bool) -> Self {
        let mut seed = 0u8;
        let blocks = (0..blocks)
            .map(|b| {
                let seeds: Vec<u8> = (0..shreds)
                    .map(|_| {
                        seed += 1;
                        seed
                    })
                    .collect();
                sealed(START + b as u64, &seeds)
            })
            .collect();
        Self {
            blocks,
            shreds,
            faults,
        }
    }

    fn truth(&self) -> Trace {
        let mut trace = Trace::default();
        for block in &self.blocks {
            for tx in &block.txs {
                trace.apply(block.number, block.timestamp, tx);
            }
        }
        trace
    }

    fn replay(&self, history: &[Act]) -> Seen {
        let mut orderer = Orderer::new(START);
        let mut follower = Follower::new(Trace::default());
        let mut delivered = vec![0u32; self.blocks.len()];
        let (mut seals, mut seal_refused, mut diverged) = (0, false, false);
        let mut told = Told::default();
        let mut out = Vec::new();
        for act in history {
            out.clear();
            let completed_before = orderer.stats().completed_blocks;
            let mut next = |b: usize| {
                let block = &self.blocks[b];
                let idx = delivered[b];
                delivered[b] += 1;
                shred(block.number, idx, block.txs[idx as usize].tx_hash[0])
            };
            match *act {
                Act::Deliver(b) => orderer.on_shred(next(b), None, &mut out),
                Act::Drop(b) => drop(next(b)),
                Act::Twice(b) => {
                    let shred = next(b);
                    orderer.on_shred(shred.clone(), None, &mut out);
                    orderer.on_shred(shred, None, &mut out);
                }
                Act::ChangedLog(b) => {
                    let mut shred = next(b);
                    shred.transactions[0].receipt.logs[0].data = Bytes::from_static(b"changed");
                    orderer.on_shred(shred, None, &mut out);
                }
                Act::ChangedTime(b) => {
                    let mut shred = next(b);
                    shred.block_timestamp += 1;
                    orderer.on_shred(shred, None, &mut out);
                }
                Act::Gap => orderer.on_gap(),
                Act::Seal => {
                    seal_refused |= orderer
                        .on_sealed(self.blocks[seals].clone(), &mut out)
                        .is_err();
                    seals += 1;
                }
            }
            told = Told::default();
            for item in &out {
                follower.on(item);
                match item {
                    Ordered::Rollback { cause, .. } => match cause {
                        Cause::Broken => told.broken = true,
                        Cause::Timestamp => told.timestamp = true,
                        Cause::Incomplete => told.incomplete = true,
                        Cause::Logs => told.logs = true,
                    },
                    Ordered::Seal { from_shreds, .. } => told.from_shreds |= from_shreds,
                    Ordered::Tx { .. } => {}
                }
            }
            told.completed = orderer.stats().completed_blocks > completed_before;
            diverged |= !follower.pending().0.starts_with(&follower.sealed().0)
                || (!orderer.pending_ahead() && follower.pending() != follower.sealed());
        }
        Seen {
            orderer: format!("{orderer:?}"),
            next_sealed: orderer.next_sealed(),
            pending_tip: orderer.pending_tip(),
            pending_ahead: orderer.pending_ahead(),
            rollbacks: orderer.stats().rollbacks,
            pending: follower.pending().clone(),
            sealed: follower.sealed().clone(),
            delivered,
            seals,
            seal_refused,
            diverged,
            told,
        }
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
        let seen = &state.seen;
        if seen.seals < self.blocks.len() {
            actions.push(Act::Seal);
        }
        let open = (0..self.blocks.len()).filter(|b| seen.delivered[*b] < self.shreds);
        if !self.faults {
            // Chain order: the next shred of the first block that still has one.
            actions.extend(open.take(1).map(Act::Deliver));
            return;
        }
        for b in open {
            actions.extend([
                Act::Deliver(b),
                Act::Drop(b),
                Act::Twice(b),
                Act::ChangedLog(b),
                Act::ChangedTime(b),
            ]);
        }
        actions.push(Act::Gap);
    }

    fn next_state(&self, last: &State, action: Act) -> Option<State> {
        let mut history = last.history.clone();
        history.push(action);
        let seen = self.replay(&history);
        Some(State { history, seen })
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut properties = vec![
            Property::always("pending is not behind sealed", |_: &Self, s: &State| {
                s.seen.pending_tip >= s.seen.next_sealed
            }),
            Property::always(
                "pending leads by at most MAX_AHEAD blocks",
                |_: &Self, s: &State| s.seen.pending_tip - s.seen.next_sealed <= MAX_AHEAD,
            ),
            Property::always(
                "pending begins with sealed, and equals it with nothing ahead",
                |_: &Self, s: &State| !s.seen.diverged,
            ),
            Property::always("a seal in order is never refused", |_: &Self, s: &State| {
                !s.seen.seal_refused
            }),
            Property::always(
                "with every block sealed, pending and sealed are the chain",
                |m: &Self, s: &State| {
                    s.seen.seals < m.blocks.len()
                        || (s.seen.sealed == m.truth() && s.seen.pending == s.seen.sealed)
                },
            ),
            Property::sometimes("every block seals", |m: &Self, s: &State| {
                s.seen.seals == m.blocks.len()
            }),
            Property::sometimes("a block seals from its shreds", |_: &Self, s: &State| {
                s.seen.told.from_shreds
            }),
        ];
        if self.faults {
            properties.extend([
                Property::sometimes("a rollback for a broken buffer", |_: &Self, s: &State| {
                    s.seen.told.broken
                }),
                Property::sometimes("a rollback for a timestamp", |_: &Self, s: &State| {
                    s.seen.told.timestamp
                }),
                Property::sometimes(
                    "a rollback for an incomplete block",
                    |_: &Self, s: &State| s.seen.told.incomplete,
                ),
                Property::sometimes("a rollback for changed logs", |_: &Self, s: &State| {
                    s.seen.told.logs
                }),
                Property::sometimes("a completion without a rollback", |_: &Self, s: &State| {
                    s.seen.told.completed && s.seen.rollbacks == 0
                }),
            ]);
        } else {
            properties.push(Property::always(
                "a faultless stream never rolls back",
                |_: &Self, s: &State| s.seen.rollbacks == 0,
            ));
        }
        properties
    }
}

/// Checks every reachable state, and prints the size and the time for the write-up.
fn check(blocks: usize, shreds: u32, faults: bool) -> usize {
    let started = Instant::now();
    let checker = Chain::new(blocks, shreds, faults)
        .checker()
        .spawn_bfs()
        .join();
    checker.assert_properties();
    let states = checker.unique_state_count();
    println!(
        "model blocks={blocks} shreds={shreds} faults={faults}: {states} states, depth {}, {:.2?}",
        checker.max_depth(),
        started.elapsed()
    );
    states
}

#[test]
fn every_interleaving_of_two_blocks_of_two_shreds_holds() {
    // The `sometimes` properties are the coverage: each cause of a rollback, a completion and a seal
    // from shreds are all reached, or `assert_properties` fails.
    assert!(check(2, 2, true) > 100);
}

#[test]
#[ignore = "the larger bound: run once for the write-up"]
fn every_interleaving_of_three_blocks_of_two_shreds_holds() {
    assert!(check(3, 2, true) > 1000);
}

#[test]
fn a_faultless_stream_never_rolls_back_whenever_its_seals_come() {
    assert!(check(3, 3, false) > 10);
}
