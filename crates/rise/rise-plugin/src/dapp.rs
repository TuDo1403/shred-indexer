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
///
/// A `clone` does not keep the reporting switches ([`Dapp::report_touched`]): a clone starts with them off.
/// Whoever needs a copy that reports, such as a pending copy after a rollback, makes it with
/// [`Dapp::copy_for`].
pub trait Dapp: Clone + Send + 'static {
    /// What a snapshot holds and what a rollback restores.
    type State: Clone + PartialEq + Send + Sync + Serialize + DeserializeOwned + 'static;
    /// What one transaction changed that a plugin cares about. `Default` is the empty set.
    type Touched: Default + Send + 'static;

    /// Names the reducer's behaviour: a snapshot written under another version is not reused.
    fn reducer_version() -> String;
    /// A reducer starting from `state`.
    fn new(state: Self::State) -> Self;
    /// The state.
    fn state(&self) -> &Self::State;
    /// Gives the state back, consuming the reducer.
    fn into_state(self) -> Self::State;
    /// Applies one transaction. `words` is the `stateChanges` text of the shred this transaction ends, when the
    /// stream kept it: `None` for any other transaction, and in a run that does not read it. A shred that had none
    /// is given the text `null`, which holds no words.
    fn apply(&mut self, block: u64, ts: u64, tx: &TxLogs, words: Option<&str>) -> Applied;
    /// The text of the first error the most recent `apply` counted; `None` when that `apply` counted none or
    /// the dapp keeps no text. What a replay says when it stops on a reducer error: without it, only the count
    /// is known.
    fn first_error(&self) -> Option<&str> {
        None
    }
    /// A block starts, at timestamp `ts`: time-driven rules run here, before its first transaction.
    fn begin_block(&mut self, block: u64, ts: u64);
    /// An empty state with the same contracts and configuration as `self`, which has applied nothing. It
    /// stands in for a copy that is still being made.
    fn stand_in(&self) -> Self;
    /// A copy of `self` that takes `old`'s reporting switches, which a clone would reset: how a sealed copy
    /// becomes the new pending one after a rollback.
    fn copy_for(&self, old: &Self) -> Self;
    /// Whether `apply` records what it touched. Off by default so a copy nobody reads pays nothing.
    fn report_touched(&mut self, on: bool);
    /// Replaces `*into` with what `apply` touched since the last call and forgets it here, reusing `into`'s
    /// allocations. So `into` holds one transaction's touches, never a sum over several.
    fn take_touched_into(&mut self, into: &mut Self::Touched);
}
