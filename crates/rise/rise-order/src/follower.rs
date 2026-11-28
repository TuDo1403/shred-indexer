//! Two copies of one state: sealed, and pending, which is sealed plus the unsealed transactions.

use rise_plugin::Dapp;
use rise_source::TxLogs;

use crate::Ordered;

/// A state that transactions are applied to. Errors are the implementor's to record.
pub trait Apply {
    /// Applies one transaction of `block`, whose timestamp is `timestamp`.
    fn apply(&mut self, block: u64, timestamp: u64, tx: &TxLogs);

    /// A sealed block starts, or sealed without this copy having seen a transaction of it: a state that
    /// reads the block time moves it here. Nothing by default.
    ///
    /// Pending may already be in a later block (its first shred came before the seal), so the call can name
    /// an older block than the state's: an implementor must not move its clock back for it.
    fn begin_block(&mut self, _block: u64, _timestamp: u64) {}
}

/// A dapp's reducer is a state to follow: both methods are the dapp's own, so a follower and the engine apply
/// a transaction by one body. No shred's words are given, so no marks are settled from them.
impl<D: Dapp> Apply for D {
    fn apply(&mut self, block: u64, timestamp: u64, tx: &TxLogs) {
        Dapp::apply(self, block, timestamp, tx, None);
    }

    fn begin_block(&mut self, block: u64, timestamp: u64) {
        Dapp::begin_block(self, block, timestamp);
    }
}

/// Keeps a sealed and a pending copy of `S` in step with an [`crate::Orderer`]'s output.
///
/// There is no undo journal: a rollback copies the sealed state over the pending one. That doubles the
/// state's memory and applies every transaction twice, and in exchange no mutation needs an inverse.
#[derive(Debug, Clone)]
pub struct Follower<S> {
    sealed: S,
    pending: S,
}

impl<S: Apply + Clone> Follower<S> {
    /// Both copies start as `state`.
    pub fn new(state: S) -> Self {
        Self {
            pending: state.clone(),
            sealed: state,
        }
    }

    /// Applies one item of the orderer's output. Items must be given in the order they were emitted.
    pub fn on(&mut self, item: &Ordered) {
        match item {
            Ordered::Tx {
                block,
                timestamp,
                tx,
                ..
            } => self.pending.apply(*block, *timestamp, tx),
            Ordered::Seal { block, .. } => {
                self.sealed.begin_block(block.number, block.timestamp);
                for tx in &block.txs {
                    self.sealed.apply(block.number, block.timestamp, tx);
                }
                // Pending is told too: a block without transactions gave it nothing to apply.
                self.pending.begin_block(block.number, block.timestamp);
            }
            Ordered::Rollback { .. } => self.pending.clone_from(&self.sealed),
        }
    }

    /// The sealed state plus every unsealed transaction emitted so far.
    pub const fn pending(&self) -> &S {
        &self.pending
    }

    /// The state after the last sealed block.
    pub const fn sealed(&self) -> &S {
        &self.sealed
    }
}
