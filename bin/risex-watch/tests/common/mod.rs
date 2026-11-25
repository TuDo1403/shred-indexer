//! What the program's test files write to a ring.
#![allow(clippy::unwrap_used, dead_code, missing_docs, unreachable_pub)]

use std::{io, path::Path};

use rise_feed::{Pushed, Writer, frame::Frame};
use risex_dapp::Risex;
use risex_risk::Update;
use risex_risk::{RING_ID, Risk, RiskItem};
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

/// `update` as the frame the ring carries for it: not a commit, whose position and clock are the caller's.
pub fn push_update(writer: &mut Writer, update: &Update) -> Pushed {
    match update {
        Update::Record(record) => writer.push_record(&RiskItem::Record(record.clone())),
        Update::Market(row) => writer.push_record(&RiskItem::Market(*row)),
        Update::Suspect(at) => writer.push(&Frame::<RiskItem>::Suspect(*at)),
        Update::Settled => writer.push(&Frame::<RiskItem>::Settled),
        Update::Reset => writer.push(&Frame::<RiskItem>::Reset),
        Update::Commit => unreachable!("a commit is stamped by the caller"),
    }
}
