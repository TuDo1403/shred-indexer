//! The frames a host sends the risk monitor, written once for the tests and the cases that play the host: the
//! start, and one transaction. The order is `Slot::start` (`opening`) and `Slot::publish` in
//! `crates/rise/rise-engine/src/host/runner.rs`: a change there is a change here, and reaches every caller.

use rise_plugin::{At, Frame};
use risex_risk::{Publisher, RiskItem};
use risex_state::state::State;

/// A publisher that has published `state` whole, and what it sent: every market row, then the record of every
/// active account, as a full set holds them.
pub fn started(state: &State) -> (Publisher, Vec<RiskItem>) {
    let mut publisher = Publisher::new();
    publisher.prime(state);
    let mut sent = Vec::new();
    publisher.republish(state, |_| true, &mut sent);
    (publisher, sent)
}

/// [`started`], as the frames a host sends a worker at the start: a reset, the items, a commit at `at`.
pub fn opening(state: &State, at: At) -> (Publisher, Vec<Frame<RiskItem>>) {
    let (publisher, sent) = started(state);
    let frames = std::iter::once(Frame::Reset)
        .chain(sent.into_iter().map(Frame::Record))
        .chain([Frame::Commit(at)])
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
) -> Vec<Frame<RiskItem>> {
    publisher.note_touched(&state.take_touched(), at.block);
    let mut items = Vec::new();
    publisher.flush(state, &mut items);
    errors
        .then_some(Frame::Suspect(at))
        .into_iter()
        .chain(items.into_iter().map(Frame::Record))
        .chain([Frame::Commit(at)])
        .collect()
}
