//! The pending-thread half: each market's index and impact prices at every block's time.

use std::str::FromStr;

use alloy::primitives::U256;
use rise_plugin::{Dapp, Keys, Plugin, Route, TxView};
use risex_state::{state::State, touched::Touched};

use crate::consume::DriftWorker;

/// The prices of a market that the drift is read from: `getPerpsPrices`, less the mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quote {
    /// The index price.
    pub index: U256,
    /// The impact bid, the index when the side is empty.
    pub bid: U256,
    /// The impact ask, the index when the side is empty.
    pub ask: U256,
}

/// What `extract` produces: a market and its prices at the block's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriftRecord {
    /// The market.
    pub market: u16,
    /// `State::prices`: `None` when the market has no mark (not seeded, or a feed has no price).
    pub quote: Option<Quote>,
}

/// The default of `raise_bps`.
pub const DEFAULT_RAISE_BPS: u64 = 100;
/// The default of `clear_bps`.
pub const DEFAULT_CLEAR_BPS: u64 = 50;
/// The default of `blocks`.
pub const DEFAULT_BLOCKS: u32 = 5;

/// The book-drift alert's plugin. It keeps its options, and whether the time moved since the last extract.
#[derive(Debug)]
pub struct Drift {
    raise_bps: u64,
    clear_bps: u64,
    blocks: u32,
    /// The block's time moved since the last extract: the prices are looked at then and not at a flush.
    moved: bool,
}

impl Drift {
    /// The plugin for `--plugin drift[:raise_bps=<n>,clear_bps=<m>,blocks=<k>]`: `options` is what followed
    /// `drift:`, as typed, each key optional. The message that refuses them names the option.
    pub fn from_options(options: Option<&str>) -> Result<Self, String> {
        let (mut raise, mut clear, mut blocks) = (None, None, None);
        for pair in options.into_iter().flat_map(|options| options.split(',')) {
            let Some((key, value)) = pair.split_once('=') else {
                return Err(format!(
                    "{pair:?} is not key=value: drift takes raise_bps, clear_bps and blocks"
                ));
            };
            let given = match key {
                "raise_bps" => number(key, value).map(|n| raise.replace(n)),
                "clear_bps" => number(key, value).map(|n| clear.replace(n)),
                "blocks" => number(key, value).map(|n| blocks.replace(n)),
                _ => Err(format!(
                    "unknown option {key:?}: drift takes raise_bps, clear_bps and blocks"
                )),
            }?;
            if given.is_some() {
                return Err(format!("{key} is given twice"));
            }
        }
        let raise_bps = raise.unwrap_or(DEFAULT_RAISE_BPS);
        let clear_bps = clear.unwrap_or(DEFAULT_CLEAR_BPS);
        let blocks = blocks.unwrap_or(u64::from(DEFAULT_BLOCKS));
        if clear_bps > raise_bps {
            return Err(format!(
                "clear_bps={clear_bps} is above raise_bps={raise_bps}: an alert would clear before it could be raised"
            ));
        }
        let blocks = u32::try_from(blocks)
            .ok()
            .filter(|&blocks| blocks >= 1)
            .ok_or_else(|| {
                format!(
                    "blocks={blocks} is not a whole number from 1 to {}",
                    u32::MAX
                )
            })?;
        Ok(Self {
            raise_bps,
            clear_bps,
            blocks,
            moved: false,
        })
    }

    /// `raise_bps`, `clear_bps` and `blocks`.
    pub const fn settings(&self) -> (u64, u64, u32) {
        (self.raise_bps, self.clear_bps, self.blocks)
    }
}

/// The value of `key=<value>`, or the message that names the key.
fn number<T: FromStr>(key: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{key}={value:?} is not a whole number"))
}

/// A market's record at the state's time.
fn record(s: &State, market: u16) -> DriftRecord {
    DriftRecord {
        market,
        quote: s.prices(market).map(|p| Quote {
            index: p.index,
            bid: p.bid,
            ask: p.ask,
        }),
    }
}

impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for Drift {
    type Record = DriftRecord;
    type Worker = DriftWorker;
    const NAME: &'static str = "drift";
    // The drift is judged at each block's time.
    const WANTS_TIME: bool = true;

    // Nothing is noted: a price can leave the set with no event (a feed past its age gives no price), so what is
    // looked at is every market, each time.
    fn note(&mut self, _tx: &TxView<'_, D>) {}

    fn time(&mut self, _block: u64, _ts: u64) {
        self.moved = true;
    }

    fn extract(&mut self, s: &State, out: &mut Vec<DriftRecord>) {
        // A flush in the middle of a block has nothing to say: the worker looks at the prices once a block.
        if std::mem::take(&mut self.moved) {
            out.extend(s.markets().map(|(market, _)| record(s, market)));
        }
    }

    fn full(&mut self, s: &State, _keys: &Keys, out: &mut Vec<DriftRecord>) {
        out.extend(s.markets().map(|(market, _)| record(s, market)));
    }

    // A single worker takes every record, so the host's routing has nothing to choose.
    fn route(_: &DriftRecord) -> Route {
        Route::All
    }

    fn worker(&self) -> DriftWorker {
        DriftWorker::new(self.raise_bps, self.clear_bps, self.blocks)
    }
}
