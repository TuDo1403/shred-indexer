//! What the engine asks of the dapp it runs beyond [`Dapp`] itself: the checks and reads that may do I/O and
//! so run on the sealed side only, and the plugins the host runs on the pending side.
//!
//! [`Dapp`] is pure. A run also needs a dapp's own knowledge of what makes the sealed state untrustworthy,
//! of how to settle what an event cannot carry from the node's storage, and of which figures a status page
//! reports. That is [`Glue`]. Everything in it runs on the sealed side or at the end of a run, never per
//! shred; [`Glue::figures`] is the one call the pending thread makes, at its status tick.

use std::{fmt::Debug, future::Future, path::Path};

use rise_plugin::Dapp;
use rise_source::Block;
use serde::Serialize;

use crate::{
    host::{HostOptions, Hosted},
    stopped::Stopped,
};

/// What a report says about the run it came from: whether anything in it makes the run untrustworthy.
pub trait Sound {
    /// Whether the figures are all what a run that proved what it is for has.
    fn sound(&self) -> bool;
}

/// The count of reducer errors the dapp's `apply` reported before a sealed block, which a block's causes are
/// measured from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Since {
    /// Reducer errors.
    pub errors: u64,
}

/// One gauge of the dapp's, for `/metrics`: the metric's full name, its help text and its value. The engine knows
/// nothing of what they measure.
pub type Gauge = (&'static str, &'static str, u64);

/// The plugins a run has, and how the host runs them.
#[allow(
    missing_debug_implementations,
    reason = "the plugins need not be Debug"
)]
pub struct Plugins<D: Dapp> {
    /// The plugins, each one a [`crate::host::Slot`].
    pub hosted: Vec<Box<dyn Hosted<D>>>,
    /// How the host batches.
    pub options: HostOptions,
}

/// The dapp's side of a run: see the module documentation.
pub trait Glue<D: Dapp>: Send + Sync + 'static {
    /// The dapp's fields of a run's report.
    type Report: Serialize + Debug + Default + Sound + Send + 'static;

    /// Sets up a run's two copies of the dapp, `pending` and `sealed` equal and fresh, and says which plugins
    /// the host runs on `pending`, when the run has any.
    fn begin(&self, pending: &mut D, sealed: &D) -> eyre::Result<Option<Plugins<D>>>;

    /// Everything in `block`, just applied to `sealed`, that makes the sealed state untrustworthy, in the
    /// order of their transactions where that is known. `since` counts what `apply` reported before the block.
    fn causes(&self, sealed: &D, block: &Block, since: Since)
    -> impl Future<Output = Vec<Stopped>>;

    /// What makes the sealed state disagree with itself, if anything: a cause of the block it is asked at. Asked on
    /// the sealed loop when a periodic snapshot is due, before the state is copied: a copy builds every derived
    /// value anew, so only the state itself can show one that went wrong.
    fn drift(&self, state: &D::State) -> Option<String> {
        let _ = state;
        None
    }

    /// Settles what the events of `block` could not say, from the node at the end of the block. A failure
    /// leaves things as they are: it is not a cause.
    fn settle(&self, sealed: &mut D, block: &Block) -> impl Future<Output = ()>;

    /// Every gauge that `figures` and `audit` return, each at 0: what a scrape shows until the first tick or the
    /// first audit gives the value, so that the series is there from the start. The names are fixed.
    fn gauges(&self) -> Vec<Gauge> {
        Vec::new()
    }

    /// The gauges of `state` the status page shows. Called on the pending thread at its tick: cheap.
    fn figures(&self, state: &D::State) -> Vec<Gauge>;

    /// The gauges of one pass over all of `state`. Runs where a copy of the state is already being written, never
    /// on either loop.
    fn audit(&self, state: &D::State) -> Vec<Gauge>;

    /// Writes the sealed side's rows (what went wrong, with the transaction) to files under `out`.
    fn rows(&self, sealed: &D, out: &Path) -> eyre::Result<()>;

    /// The dapp's fields of the report of a run that ended with these two copies.
    fn report(&self, pending: &D, sealed: &D) -> Self::Report;
}
