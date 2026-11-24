//! The follower: a sealed and a pending copy of one state, driven by the orderer's output.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::sync::Arc;

use alloy::primitives::{B256, Bytes, Log};
use common::{sealed, shred, shred_of, tx_item};
use proptest::{prelude::*, sample::Index};
use risex_order::{Apply, Cause, Follower, Ordered, Orderer};
use risex_source::{Block, TxLogs, shred::Shred};

/// Records every log-bearing transaction applied, with its logs, so a changed log is a different state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Trace(Vec<(u64, B256, Vec<Log>)>);

impl Apply for Trace {
    fn apply(&mut self, block: u64, _timestamp: u64, tx: &TxLogs) {
        if !tx.logs.is_empty() {
            self.0.push((block, tx.tx_hash, tx.logs.clone()));
        }
    }
}

fn trace_of(blocks: &[Block]) -> Trace {
    let mut trace = Trace::default();
    for block in blocks {
        for tx in &block.txs {
            trace.apply(block.number, block.timestamp, tx);
        }
    }
    trace
}

#[test]
fn rollback_restores_the_sealed_state() {
    let mut f = Follower::new(Trace::default());
    f.on(&tx_item(10, 0, 1));
    assert_ne!(f.pending(), f.sealed());
    f.on(&Ordered::Rollback {
        block: 10,
        cause: Cause::Logs,
    });
    assert_eq!(f.pending(), f.sealed());
    assert_eq!(f.pending(), &Trace::default());
}

#[test]
fn seal_applies_every_transaction_to_sealed() {
    let mut f = Follower::new(Trace::default());
    let block = sealed(10, &[1, 2]);
    f.on(&Ordered::Seal {
        block: Arc::new(block.clone()),
        from_shreds: true,
    });
    assert_eq!(f.sealed(), &trace_of(&[block]));
    assert_eq!(f.pending(), &Trace::default());
}

#[test]
fn pending_equals_sealed_after_a_completion() {
    let block = sealed(START, &[1, 2, 3, 4]);
    let (orderer, follower) = run(&[
        Ev::Shred(shred(START, 0, 1)),
        Ev::Shred(shred(START, 1, 2)),
        Ev::Sealed(block.clone()),
    ]);
    assert_eq!(
        (orderer.stats().rollbacks, orderer.stats().completed_blocks),
        (0, 1)
    );
    // Each transaction once, in the block's order, in both copies.
    assert_eq!(follower.pending(), &trace_of(&[block]));
    assert_eq!(follower.pending(), follower.sealed());
}

#[derive(Debug, Clone)]
enum Ev {
    Shred(Shred),
    Gap,
    Sealed(Block),
}

#[derive(Debug, Clone)]
enum Fault {
    Drop(Index),
    Duplicate(Index),
    ChangeLog(Index),
    SwapNeighbours(Index),
    Gap(Index),
    /// The process joined after this many shreds had gone by.
    StartLate(Index),
}

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        any::<Index>().prop_map(Fault::Drop),
        any::<Index>().prop_map(Fault::Duplicate),
        any::<Index>().prop_map(Fault::ChangeLog),
        any::<Index>().prop_map(Fault::SwapNeighbours),
        any::<Index>().prop_map(Fault::Gap),
        any::<Index>().prop_map(Fault::StartLate),
    ]
}

const START: u64 = 10;

/// Blocks from `START` with the given transaction counts; every transaction has its own seed.
fn blocks(sizes: &[usize]) -> Vec<Block> {
    let mut seed = 0u8;
    sizes
        .iter()
        .zip(START..)
        .map(|(size, number)| {
            let seeds: Vec<u8> = (0..*size)
                .map(|_| {
                    seed += 1;
                    seed
                })
                .collect();
            sealed(number, &seeds)
        })
        .collect()
}

/// The shreds a node would send for `blocks`: one transaction per shred, and one empty shred for an empty
/// block. With each shred, the index in `blocks` of the block it belongs to.
fn shreds(blocks: &[Block]) -> Vec<(usize, Shred)> {
    let mut out = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        if block.txs.is_empty() {
            out.push((i, shred_of(block.number, 0, Vec::new())));
        }
        for tx in &block.txs {
            out.push((i, shred(block.number, tx.tx_index, tx.tx_hash[0])));
        }
    }
    out
}

fn apply_fault(events: &mut Vec<Ev>, fault: &Fault) {
    if events.is_empty() {
        return;
    }
    match fault {
        Fault::Drop(i) => {
            events.remove(i.index(events.len()));
        }
        Fault::Duplicate(i) => {
            let i = i.index(events.len());
            events.insert(i, events[i].clone());
        }
        Fault::ChangeLog(i) => {
            let i = i.index(events.len());
            if let Ev::Shred(s) = &mut events[i]
                && let Some(log) = s
                    .transactions
                    .first_mut()
                    .and_then(|tx| tx.receipt.logs.first_mut())
            {
                log.data = Bytes::from_static(b"changed");
            }
        }
        Fault::SwapNeighbours(i) => {
            let i = i.index(events.len());
            if i + 1 < events.len() {
                events.swap(i, i + 1);
            }
        }
        Fault::Gap(i) => events.insert(i.index(events.len() + 1), Ev::Gap),
        Fault::StartLate(i) => {
            events.drain(..i.index(events.len()));
        }
    }
}

/// Puts sealed block `i` before the event at `positions[i]`; the positions must not decrease.
fn interleave(events: Vec<Ev>, blocks: &[Block], positions: &[usize]) -> Vec<Ev> {
    let mut out = Vec::new();
    let mut next = 0;
    for (at, ev) in events.into_iter().enumerate() {
        while next < blocks.len() && positions[next] <= at {
            out.push(Ev::Sealed(blocks[next].clone()));
            next += 1;
        }
        out.push(ev);
    }
    out.extend(blocks[next..].iter().cloned().map(Ev::Sealed));
    out
}

fn run(events: &[Ev]) -> (Orderer, Follower<Trace>) {
    let mut orderer = Orderer::new(START);
    let mut follower = Follower::new(Trace::default());
    let mut out = Vec::new();
    for ev in events {
        out.clear();
        match ev {
            Ev::Shred(s) => orderer.on_shred(s.clone(), None, &mut out),
            Ev::Gap => orderer.on_gap(),
            Ev::Sealed(b) => orderer.on_sealed(b.clone(), &mut out).unwrap(),
        }
        for item in &out {
            follower.on(item);
        }
        // Not only at the end: a later rollback would hide an earlier divergence.
        assert!(follower.pending().0.starts_with(&follower.sealed().0));
        if !orderer.pending_ahead() {
            assert_eq!(follower.pending(), follower.sealed());
        }
    }
    (orderer, follower)
}

fn sizes() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(0..=4usize, 1..=6)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn pending_equals_sealed_once_everything_is_sealed(
        sizes in sizes(),
        faults in prop::collection::vec(fault(), 0..=4),
        seal_at in prop::collection::vec(any::<Index>(), 6),
    ) {
        let blocks = blocks(&sizes);
        let mut events: Vec<Ev> = shreds(&blocks).into_iter().map(|(_, s)| Ev::Shred(s)).collect();
        for fault in &faults {
            apply_fault(&mut events, fault);
        }
        let mut positions: Vec<usize> =
            seal_at[..blocks.len()].iter().map(|i| i.index(events.len() + 1)).collect();
        positions.sort_unstable();
        let (_, follower) = run(&interleave(events, &blocks, &positions));

        prop_assert_eq!(follower.pending(), follower.sealed());
        prop_assert_eq!(follower.sealed(), &trace_of(&blocks));
    }

    #[test]
    fn faultless_stream_ahead_of_its_seals_never_rolls_back(
        sizes in sizes(),
        delays in prop::collection::vec(0..=5usize, 6),
    ) {
        let blocks = blocks(&sizes);
        let shreds = shreds(&blocks);
        // Each block seals after its last shred, by a random number of later shreds.
        let mut positions = Vec::new();
        for (i, delay) in delays[..blocks.len()].iter().enumerate() {
            let after_last = shreds.iter().rposition(|(b, _)| *b == i).unwrap() + 1;
            let at = (after_last + delay).max(positions.last().copied().unwrap_or(0));
            positions.push(at);
        }
        let events = shreds.into_iter().map(|(_, s)| Ev::Shred(s)).collect();
        let (orderer, follower) = run(&interleave(events, &blocks, &positions));

        prop_assert_eq!(orderer.stats().rollbacks, 0);
        prop_assert_eq!(orderer.stats().seals_from_shreds, blocks.len() as u64);
        prop_assert_eq!(follower.pending(), follower.sealed());
        prop_assert_eq!(follower.sealed(), &trace_of(&blocks));
    }
}
