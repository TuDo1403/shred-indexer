//! What one transaction may have changed that an account's margin fold reads.
//!
//! A caller that keeps something current from the state (the liquidatable monitor) asks the state to report
//! while it applies transactions, and drains the lists after each one. The lists are filled where the fields
//! are written, not per event kind, so that a new event that writes an old field is reported without anyone
//! remembering to. Reporting too much is allowed and costs the caller a wasted check; reporting too little is
//! a missed liquidation.

/// What one transaction may have changed that an account's margin fold reads.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Touched {
    /// Users with any per-account input changed, in any market. May repeat.
    pub users: Vec<u32>,
    /// Markets with a market-wide input changed: the inputs of its prices, accumulated funding, the
    /// maintenance factor, the maximum leverage, the book appearing, disappearing or changing grid. May repeat.
    pub markets: Vec<u16>,
    /// A feed or an oracle field was written, or the block's time moved. A feed names no market: the caller
    /// compares the marks.
    pub oracle: bool,
}

/// A list a mutator fills only while a caller asked for it. It is bookkeeping for that caller, not state:
/// two values are equal whatever they hold, it is not encoded, and a clone starts empty and off (a copy
/// of a state, a book for a projection, a snapshot, must not carry another holder's list).
#[derive(Debug, Default)]
pub(crate) struct Report<T> {
    pub(crate) on: bool,
    pub(crate) lists: T,
}

impl<T: Default> Clone for Report<T> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl<T> PartialEq for Report<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<T> Eq for Report<T> {}
