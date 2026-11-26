//! What the program's test files write to a ring.
#![allow(clippy::unwrap_used, dead_code, missing_docs, unreachable_pub)]

use std::{io, path::Path};

use rise_feed::{Pushed, Writer, frame::Frame};
use rise_plugin::{At, Frame as Plugged};
use risex_dapp::Risex;
use risex_risk::{Publisher, RING_ID, Risk, RiskItem};
use risex_state::state::State;

/// The full set of a fresh risk plugin over `state`.
pub fn write_full(path: &Path, run: u64, block: u64, state: &State) -> io::Result<u64> {
    rise_feed::full::write_full::<Risex, _>(
        path,
        RING_ID,
        run,
        block,
        &mut Risk::new(1, false),
        state,
        &rise_plugin::Keys::all(),
    )
}

/// Waits until the program has opened the ring, which is when it makes its output file: a sleep after the spawn
/// alone is a race against the program's start, which under load takes longer than the sleep.
pub fn wait_until_open(out: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !out.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the program never opened the ring"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A publisher that has published `state` whole, and the frames of that start as the host sends them: a reset,
/// every row and record, a commit at block 0.
pub fn start(state: &State) -> (Publisher, Vec<Plugged<RiskItem>>) {
    let mut publisher = Publisher::new();
    publisher.prime(state);
    let mut items = Vec::new();
    publisher.republish(state, |_| true, &mut items);
    let frames = std::iter::once(Plugged::Reset)
        .chain(items.into_iter().map(Plugged::Record))
        .chain([Plugged::Commit(At { block: 0, tx: 0 })])
        .collect();
    (publisher, frames)
}

/// The frames of one transaction just applied to `state`, as the host sends them: the doubt if it had a reducer
/// error, what the publisher publishes, a commit at `at`.
pub fn after_tx(
    publisher: &mut Publisher,
    state: &mut State,
    errors: bool,
    at: At,
) -> Vec<Plugged<RiskItem>> {
    publisher.note_touched(&state.take_touched(), at.block);
    let mut items = Vec::new();
    publisher.flush(state, &mut items);
    errors
        .then_some(Plugged::Suspect(at))
        .into_iter()
        .chain(items.into_iter().map(Plugged::Record))
        .chain([Plugged::Commit(at)])
        .collect()
}

/// `frame` as the ring carries it: not a commit, whose clock is the caller's.
pub fn push_frame(writer: &mut Writer, frame: &Plugged<RiskItem>) -> Pushed {
    match frame {
        Plugged::Record(item) => writer.push_record(item),
        Plugged::Suspect(at) => writer.push(&Frame::<RiskItem>::Suspect(*at)),
        Plugged::Settled => writer.push(&Frame::<RiskItem>::Settled),
        Plugged::Reset => writer.push(&Frame::<RiskItem>::Reset),
        Plugged::Commit(_) | Plugged::Time { .. } => {
            unreachable!("a commit is stamped by the caller")
        }
    }
}
