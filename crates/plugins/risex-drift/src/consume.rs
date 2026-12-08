//! The off-thread half: each market's last quote, and the alert while its mid has stayed away from the index.

use std::collections::BTreeMap;

use alloy::primitives::U256;
use rise_plugin::{Alert, At, Effects, Frame, Severity, Worker};
use risex_state::sol::FixedPointMathLib::avg;

use crate::extract::{DriftRecord, Quote};

/// Basis points in one.
const BPS: u64 = 10_000;

/// What the worker holds of one market.
#[derive(Debug, Default)]
struct Held {
    /// The last quote.
    quote: Option<Quote>,
    /// How many blocks in a row have had a mid more than `raise_bps` from the index.
    over: u32,
    /// The alert is on.
    on: bool,
}

/// `|mid - index| * 10_000`, and the index it is a share of; `None` for a quote with an index of 0 or none.
/// The mid is the contract's: `(bid + ask) / 2`, rounded down.
fn drift(quote: Option<Quote>) -> Option<(U256, U256)> {
    let quote = quote.filter(|q| !q.index.is_zero())?;
    let mid = avg(quote.bid, quote.ask);
    // Saturating, so that nothing panics in a build that checks overflow: a price is under 2^88, and a value that
    // would overflow is far past any bound anyway.
    Some((
        mid.abs_diff(quote.index).saturating_mul(U256::from(BPS)),
        quote.index,
    ))
}

/// The drift in whole basis points.
fn bps((scaled, index): (U256, U256)) -> i128 {
    i128::try_from(scaled / index).unwrap_or(i128::MAX)
}

/// The markets' quotes and which ones are alerting.
#[derive(Debug)]
pub struct DriftWorker {
    raise_bps: u64,
    clear_bps: u64,
    blocks: u32,
    /// By market, so that alerts come out in one order whatever the order records came in.
    markets: BTreeMap<u16, Held>,
    /// A reset was taken and the commit that ends the full set after it has not come.
    rebuilding: bool,
}

impl DriftWorker {
    /// A worker that holds nothing: it raises when the mid is more than `raise_bps` from the index for `blocks`
    /// blocks in a row, and clears when it is less than `clear_bps` from it.
    pub const fn new(raise_bps: u64, clear_bps: u64, blocks: u32) -> Self {
        Self {
            raise_bps,
            clear_bps,
            blocks,
            markets: BTreeMap::new(),
            rebuilding: false,
        }
    }

    /// Whether the quote is under the clear bound: a market with no price is not.
    fn below_clear(&self, quote: Option<Quote>) -> bool {
        drift(quote).is_some_and(|(scaled, index)| {
            scaled < U256::from(self.clear_bps).saturating_mul(index)
        })
    }
}

fn alert(market: u16, active: bool, value: i128) -> Alert {
    Alert {
        name: "book_drift",
        subject: u64::from(market),
        active,
        severity: Severity::Warn,
        value,
    }
}

impl Worker for DriftWorker {
    type Record = DriftRecord;
    /// The worker writes no rows: only alerts.
    type Output = ();

    fn on(&mut self, frame: Frame<DriftRecord>, fx: &mut Effects<()>) {
        match frame {
            Frame::Record(record) => {
                self.markets.entry(record.market).or_default().quote = record.quote
            }
            // The time that ends a rebuild is the last block's again, not a new one.
            Frame::Time { .. } if self.rebuilding => {}
            // The one place a block is counted, so that a replay raises what the live run did.
            Frame::Time { .. } => {
                for (&market, held) in &mut self.markets {
                    let Some(drift) = drift(held.quote) else {
                        // No price says nothing about the drift: the alert stays as it is and the count starts again.
                        held.over = 0;
                        continue;
                    };
                    let (scaled, index) = drift;
                    // Strictly past a bound, in integers: exactly the raise bound does not count, exactly the
                    // clear bound does not clear.
                    let over = scaled > U256::from(self.raise_bps).saturating_mul(index);
                    held.over = if over { held.over.saturating_add(1) } else { 0 };
                    let raise = !held.on && held.over >= self.blocks;
                    let clear =
                        held.on && scaled < U256::from(self.clear_bps).saturating_mul(index);
                    if raise || clear {
                        held.on = raise;
                        fx.alerts.push(alert(market, held.on, bps(drift)));
                    }
                }
            }
            // A reset forgets the inputs, not the alerts: the sink holds the same set the worker does, and a worker
            // that forgot it would have the sink clear every market and raise the ones over the bound again after
            // `blocks` blocks. The quotes and the runs are what the full set that follows gives again.
            Frame::Reset => {
                self.markets.retain(|_, held| held.on);
                for held in self.markets.values_mut() {
                    (held.quote, held.over) = (None, 0);
                }
                self.rebuilding = true;
            }
            // The end of the full set after a reset: the alerts that are on are those still at or above the clear
            // bound. The rest are over, and `full_output`, which leaves them out, is how the sink clears them.
            Frame::Commit(_) if self.rebuilding => {
                self.rebuilding = false;
                let clear: Vec<u16> = self
                    .markets
                    .iter()
                    .filter(|(_, held)| held.on && self.below_clear(held.quote))
                    .map(|(&market, _)| market)
                    .collect();
                for market in clear {
                    self.markets.entry(market).or_default().on = false;
                }
            }
            Frame::Suspect(_) | Frame::Settled | Frame::Commit(_) => {}
        }
    }

    /// The alerts that are on.
    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        fx.alerts.extend(
            self.markets
                .iter()
                .filter(|(_, held)| held.on)
                .map(|(&market, held)| alert(market, true, drift(held.quote).map_or(0, bps))),
        );
    }
}
