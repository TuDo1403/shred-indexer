//! The pending-thread half: the manager's TVL, and the TVL its global bucket was derived from.

use alloy::primitives::{Address, U256};
use rise_plugin::{Dapp, Keys, Plugin, Route, TxView};
use risex_state::{state::State, touched::Touched};

use crate::consume::LimitsWorker;

/// How far, in basis points of the derived TVL, the TVL may move before a sync is wanted.
pub const DEFAULT_MOVE_BPS: u32 = 500;

/// Basis points in the whole: the contract's `BPS`.
const BPS: u64 = 10_000;

/// What `extract` produces: the TVL, and the TVL the buckets stand on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitsRecord {
    /// The keeper to call. Every record carries it because the worker holds no state to read it from and a replay has
    /// no configuration to take it from; the state names it once for the whole run.
    pub keeper: Address,
    /// The manager's balances of its tokens at par, WAD: what `sync()` would derive the buckets from now.
    pub tvl: U256,
    /// What the global bucket's capacity was derived from, `capacity * 10_000 / global_cap_bps`, WAD. `None` when it
    /// cannot be told: no policy is held, or the bucket's config is unknown. A sync derives it again and the worker
    /// has nothing to compare with until then.
    pub derived: Option<U256>,
}

/// The limit keeper's plugin. It reads the state only at `extract` and `full`, and remembers the last record it said, so
/// that a repeat is not said again: the TVL moves with every deposit and withdrawal, and the derived TVL only at a sync.
#[derive(Debug)]
pub struct Limits {
    move_bps: u32,
    last: Option<LimitsRecord>,
}

impl Limits {
    /// `move_bps=<n>`, the only option: how far the TVL may move from the one the buckets were derived from, in basis
    /// points of that one, before a sync is wanted. 1 or more (default [`DEFAULT_MOVE_BPS`]): the share of a move that
    /// is not worth a sync is a choice, and 0 would want one for every wei.
    pub fn from_options(options: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            move_bps: options.map_or(Ok(DEFAULT_MOVE_BPS), move_bps)?,
            last: None,
        })
    }

    /// The share the TVL may move by, in basis points.
    pub const fn move_bps(&self) -> u32 {
        self.move_bps
    }
}

/// `move_bps=<n>`: the value of the option, and the message that refuses anything else.
fn move_bps(options: &str) -> Result<u32, String> {
    let mut found = None;
    for pair in options.split(',') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("{pair:?} is not move_bps=<basis points>"));
        };
        if key != "move_bps" {
            return Err(format!("unknown option {key:?}: limits takes move_bps"));
        }
        let bps = value
            .parse::<u32>()
            .ok()
            .filter(|bps| *bps >= 1)
            .ok_or_else(|| {
                format!("move_bps={value:?} is not a whole number of basis points, 1 or more")
            })?;
        if found.replace(bps).is_some() {
            return Err("move_bps is given twice".to_owned());
        }
    }
    found.ok_or_else(|| "move_bps is not given".to_owned())
}

/// The record of the state; `None` when the TVL cannot be summed.
fn record(s: &State) -> Option<LimitsRecord> {
    let policy = s.limit_policy();
    // The contract derives the capacity as `tvl * capBps / BPS` and a bucket with no policy behind it has no TVL to
    // be told back from.
    let derived = s
        .global_bucket()
        .filter(|_| policy.global_cap_bps != 0)
        .map(|bucket| {
            U256::from(bucket.capacity) * U256::from(BPS) / U256::from(policy.global_cap_bps)
        });
    Some(LimitsRecord {
        keeper: s.contracts().collateral_limit_keeper,
        tvl: s.manager_tvl()?,
        derived,
    })
}

impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for Limits {
    type Record = LimitsRecord;
    type Worker = LimitsWorker;
    const NAME: &'static str = "limits";
    // The worker is told the time of each block, which is when its intent is judged and dated.
    const WANTS_TIME: bool = true;

    // Nothing is noted: what moves the TVL is a transfer of a token and what moves the derived TVL is a sync, and
    // reading both from the state at each flush finds them whichever log said so, a transfer no event of the
    // manager's accompanies included.
    fn note(&mut self, _: &TxView<'_, D>) {}

    fn extract(&mut self, s: &State, out: &mut Vec<LimitsRecord>) {
        if let Some(now) = record(s)
            && self.last != Some(now)
        {
            self.last = Some(now);
            out.push(now);
        }
    }

    fn full(&mut self, s: &State, _keys: &Keys, out: &mut Vec<LimitsRecord>) {
        self.last = record(s);
        out.extend(self.last);
    }

    // A single worker takes every record, so the host's routing has nothing to choose.
    fn route(_: &LimitsRecord) -> Route {
        Route::All
    }

    fn worker(&self) -> LimitsWorker {
        LimitsWorker::new(self.move_bps)
    }
}
