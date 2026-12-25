//! What one transaction may have changed that an account's margin fold reads.
//!
//! A caller that keeps something current from the state (the liquidatable monitor) asks the state to report
//! while it applies transactions, and drains the lists after each one. The lists are filled where the fields
//! are written, not per event kind (the setters, and `market_mut_or_err` for a market's own fields), so that a
//! new event that writes an old field is reported without anyone remembering to. Reporting too much is allowed
//! and costs the caller a wasted check (a fill writes a market's open interest through the map and reports
//! nothing, which the fold does not read); reporting too little is a missed liquidation.

use alloy::primitives::B256;

/// What one transaction may have changed that an account's margin fold reads.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Touched {
    /// Users with any per-account input changed, in any market. May repeat.
    pub users: Vec<u32>,
    /// Markets with a market-wide input changed: the inputs of its prices, accumulated funding, the
    /// maintenance factor, the maximum leverage, the book appearing, disappearing or changing grid. May repeat.
    pub markets: Vec<u16>,
    /// The block's time moved, or the oracle was written as a whole.
    pub oracle: bool,
    /// Users with a spot balance or spot order changed. May repeat. Apart from `users`: no margin reads spot.
    pub spot: Vec<u32>,
}

/// What a state collects while it reports: the lists of [`Touched`], and the feeds that feed events named. A
/// feed names its markets only when the lists are taken (`Shared::resolve_feeds`): the markets bound to a feed
/// are found with a pass over all of them, which is then made once for the transaction, not once per event.
#[derive(Debug, Default)]
pub(crate) struct Collected {
    pub(crate) touched: Touched,
    /// The feeds named since the last take; a feed named twice in a row is kept once.
    pub(crate) feeds: Vec<B256>,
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
