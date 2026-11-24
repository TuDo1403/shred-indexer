//! This indexer's liquidatable monitor, driven as the monitor thread drives it: the transaction is applied
//! to the state, the publisher notes what it touched and flushes, the shard applies the updates and commits.

use std::time::Instant;

use alloy_primitives::Log;
use risex_state::{oracle::Oracle, state::State};
use risex_views::{At};
use risex_risk::{Publisher, Shard, Update};

pub struct Rig {
    pub state: State,
    publisher: Publisher,
    pub shard: Shard,
    sink: Vec<Update>,
    seq: u32,
    /// The oracle before the price transaction, put back by `reset`.
    oracle: Oracle,
}

impl Rig {
    /// Reporting on and everything published, with the wake filter when `wake`.
    pub fn start(mut state: State, wake: bool) -> Self {
        state.report_touched(true);
        state.take_touched();
        let mut publisher = Publisher::new(1);
        let mut shard = Shard::with_wake(wake);
        let mut changes = Vec::new();
        publisher.start(&state, &mut |_, update| shard.apply(update, &mut changes));
        let oracle = state.oracle().clone();
        Self {
            state,
            publisher,
            shard,
            sink: Vec::new(),
            seq: 0,
            oracle,
        }
    }

    /// Applies the transaction to the state: the reducer's whole work.
    pub fn apply(&mut self, logs: &[Log]) -> u64 {
        let began = Instant::now();
        std::hint::black_box(self.state.apply_tx(logs));
        began.elapsed().as_nanos() as u64
    }

    /// Notes, flushes and commits what the transaction just applied touched. `(publisher, shard)` time.
    pub fn publish(&mut self) -> (u64, u64) {
        self.seq += 1;
        let at = At {
            block: 1,
            tx: self.seq,
        };
        let began = Instant::now();
        self.sink.clear();
        let sink = &mut self.sink;
        self.publisher.note_tx(&mut self.state, false, at);
        self.publisher
            .flush(&self.state, &mut |_, update| sink.push(update));
        let published = began.elapsed().as_nanos() as u64;
        let began = Instant::now();
        let mut changes = Vec::new();
        for update in self.sink.drain(..) {
            self.shard.apply(update, &mut changes);
        }
        std::hint::black_box(&changes);
        (published, began.elapsed().as_nanos() as u64)
    }

    /// Puts the price transaction's effect back, and the shard with it. Not timed.
    pub fn reset(&mut self) {
        *self.state.oracle_mut() = self.oracle.clone();
        let mut changes = Vec::new();
        let shard = &mut self.shard;
        self.publisher.time_moved(&self.state, &mut |_, update| {
            shard.apply(update, &mut changes)
        });
    }

    /// The units not healthy, unknown ones apart: `(user, market, closeout)`.
    pub fn flagged(&self) -> (Vec<(u32, Option<u16>, bool)>, usize) {
        let units = self.shard.units();
        let unknown = units
            .iter()
            .filter(|u| u.2 == risex_risk::Verdict::Unknown)
            .count();
        let flagged = units
            .into_iter()
            .filter(|u| u.2 != risex_risk::Verdict::Unknown)
            .map(|(user, market, verdict)| {
                (user, market, verdict == risex_risk::Verdict::Closeout)
            })
            .collect();
        (flagged, unknown)
    }
}
