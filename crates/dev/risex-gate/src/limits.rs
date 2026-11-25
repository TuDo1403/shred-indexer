use std::hint::black_box;

use rise_plugin::{Keys, Plugin};
use risex_dapp::Risex;
use risex_limits::{Limits, LimitsRecord};
use risex_state::state::State;

use super::{FUNDING_ROUNDS, start_state};

/// Case 17: the limits plugin extracting, again and again over one state: it sums the manager's token balances at par,
/// derives the TVL the global bucket stands on and compares both with what it last said, and says nothing because
/// nothing moved. `setup` runs one round, as for [`crate::FundingExtract`]; a flush with no move allocates nothing.
#[derive(Debug)]
pub struct LimitsExtract {
    state: State,
    limits: Limits,
    records: Vec<LimitsRecord>,
}

impl LimitsExtract {
    /// The start state's plugin, started as a run starts it.
    pub fn new() -> Self {
        let state = start_state();
        let mut limits = Limits::from_options(None).expect("the default option is valid");
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut limits, &state, &Keys::all(), &mut records);
        let mut case = Self {
            state,
            limits,
            records,
        };
        case.round();
        case
    }

    /// One extract: how many records came out.
    pub fn round(&mut self) -> usize {
        self.records.clear();
        Plugin::<Risex>::extract(&mut self.limits, &self.state, &mut self.records);
        black_box(&self.records);
        self.records.len()
    }

    /// The manager's TVL the case sums every round, WAD.
    pub fn tvl(&self) -> Option<alloy::primitives::U256> {
        self.state.manager_tvl()
    }

    /// One pass.
    pub fn run(&mut self) {
        for _ in 0..FUNDING_ROUNDS {
            self.round();
        }
    }
}

impl Default for LimitsExtract {
    fn default() -> Self {
        Self::new()
    }
}
