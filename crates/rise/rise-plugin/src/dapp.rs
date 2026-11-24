//! The reducer a dapp supplies: what the engine needs to drive it and to keep two copies of it in step.

use rise_source::TxLogs;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// A position in the transaction stream.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct At {
    /// The block.
    pub block: u64,
    /// The transaction's index in it.
    pub tx: u32,
}

/// What applying one transaction could not do cleanly. Both are counted, never fatal: the engine marks the
/// state suspect on `errors` and reports `undecodable` logs, and goes on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Reducer errors: an event the state could not take.
    pub errors: u32,
    /// Logs of a known contract that did not decode.
    pub undecodable: u32,
}

/// A dapp's reducer. The engine holds a sealed and a pending copy and moves transactions through both, so
/// applying the same transactions in the same order to equal copies must give equal states.
pub trait Dapp: Clone + Send + 'static {
    /// What a snapshot holds and what a rollback restores.
    type State: Clone + PartialEq + Send + Sync + Serialize + DeserializeOwned + 'static;
    /// What a transaction changed that a plugin cares about, collected between flushes. `Default` is the
    /// empty set.
    type Touched: Default + Send + 'static;

    /// Names the reducer's behaviour: a snapshot written under another version is not reused.
    fn reducer_version() -> String;
    /// A reducer starting from `state`.
    fn new(state: Self::State) -> Self;
    /// The state.
    fn state(&self) -> &Self::State;
    /// Gives the state back, consuming the reducer.
    fn into_state(self) -> Self::State;
    /// Applies one transaction. `words` is the shred's `stateChanges` text when the stream kept it.
    fn apply(&mut self, block: u64, ts: u64, tx: &TxLogs, words: Option<&str>) -> Applied;
    /// A block starts, at timestamp `ts`: time-driven rules run here, before its first transaction.
    fn begin_block(&mut self, block: u64, ts: u64);
    /// A copy that is cheap to make and applies the same way, to stand in for `self` where a full clone
    /// would cost more than it is worth.
    fn stand_in(&self) -> Self;
    /// A copy of `self` that reuses the allocations of `old`, an earlier copy of the same state.
    fn copy_for(&self, old: &Self) -> Self;
    /// Whether `apply` records what it touched. Off by default so a copy nobody reads pays nothing.
    fn report_touched(&mut self, on: bool);
    /// Moves what `apply` touched since the last call into `into` and forgets it.
    fn take_touched_into(&mut self, into: &mut Self::Touched);
}
