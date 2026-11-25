//! The pending-thread half: which markets a lock or a settlement named, and who still holds a position in them.

use alloy::{primitives::Address, sol_types::SolEvent};
use rise_plugin::{Dapp, Keys, Plugin, Route, TxView};
use risex_abi::RisexEvents::{DelistedPositionSettled, SetMarketLock, Takeover};
use risex_state::{position::MarginMode, state::State, touched::Touched};

use crate::consume::DelistWorker;

/// How many users one `settleDelisted` names when no option says.
pub const DEFAULT_BATCH: usize = 50;

/// What `extract` produces: the users left in a market to settle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelistRecord {
    /// The contract to call. Every record carries it because the worker holds no state to read it from and a replay has
    /// no configuration to take it from.
    pub perps_manager: Address,
    /// The market.
    pub market: u16,
    /// The users with a cross-margin position in it, ascending (the contract refuses any other order).
    pub users: Vec<u32>,
    /// The users with an isolated-margin position in it, ascending. The contract refuses a whole call that holds one
    /// in deficit, so each is settled alone. Both lists are empty when there is nothing to settle: the market is not
    /// delisted (a relisting), or no one holds a position in it any longer.
    pub isolated: Vec<u32>,
}

/// The delist keeper's plugin. It reads the state only at `extract` and `full`.
#[derive(Debug)]
pub struct Delist {
    /// How many users a batch holds at most.
    batch: usize,
    /// The perps manager, as the state named it at the first `full` of a run, before any transaction.
    perps_manager: Address,
    /// The markets a lock, a settlement or a takeover named since the last extract, repeats included.
    noted: Vec<u16>,
}

impl Delist {
    /// `batch=<n>`, the only option: how many users one `settleDelisted` names, 1 or more (default [`DEFAULT_BATCH`]).
    pub fn from_options(options: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            batch: options.map_or(Ok(DEFAULT_BATCH), batch)?,
            perps_manager: Address::ZERO,
            noted: Vec::new(),
        })
    }

    /// How many users a batch holds at most.
    pub const fn batch(&self) -> usize {
        self.batch
    }
}

/// `batch=<n>`: the value of the option, and the message that refuses anything else.
fn batch(options: &str) -> Result<usize, String> {
    let mut found = None;
    for pair in options.split(',') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("{pair:?} is not batch=<users>"));
        };
        if key != "batch" {
            return Err(format!("unknown option {key:?}: delist takes batch"));
        }
        let users = value
            .parse::<usize>()
            .ok()
            .filter(|users| *users >= 1)
            .ok_or_else(|| format!("batch={value:?} is not a whole number of users, 1 or more"))?;
        if found.replace(users).is_some() {
            return Err("batch is given twice".to_owned());
        }
    }
    found.ok_or_else(|| "batch is not given".to_owned())
}

/// A market's record. The users are those of a delisted market with a position that is not flat: a settled user's
/// position stays in the state flat, and `settleDelisted` does nothing for it. The scan reads every position, which
/// is why only a market a lock, a settlement or a takeover named is looked at.
fn record(s: &State, perps_manager: Address, market: u16) -> DelistRecord {
    let delisted = s
        .oracle()
        .market(market)
        .is_some_and(|oracle| oracle.delisted);
    let (mut users, mut isolated) = (Vec::new(), Vec::new());
    if delisted {
        for ((m, user), position) in s.positions() {
            if m == market && position.size != 0 {
                match position.margin_mode {
                    MarginMode::Cross => users.push(user),
                    MarginMode::Isolated => isolated.push(user),
                }
            }
        }
        users.sort_unstable();
        isolated.sort_unstable();
    }
    DelistRecord {
        perps_manager,
        market,
        users,
        isolated,
    }
}

impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for Delist {
    type Record = DelistRecord;
    type Worker = DelistWorker;
    const NAME: &'static str = "delist";
    // An intent whose deadline passed unsettled is raised again, and a deadline is a block.
    const WANTS_TIME: bool = true;

    fn note(&mut self, tx: &TxView<'_, D>) {
        for log in &tx.logs.logs {
            if log.address != self.perps_manager {
                continue;
            }
            let Some(signature) = log.topics().first() else {
                continue;
            };
            if *signature == Takeover::SIGNATURE_HASH {
                // The RLP took a deficit user's positions, which `settleDelisted` then closes in the RLP's name: a
                // delisted market among them has other users now. The markets are in the data, not a topic.
                if let Ok(takeover) = Takeover::decode_log_data(&log.data) {
                    self.noted.extend(takeover.marketIds);
                }
            } else if let [_, market, ..] = log.topics()
                && (*signature == SetMarketLock::SIGNATURE_HASH
                    || *signature == DelistedPositionSettled::SIGNATURE_HASH)
            {
                // The market is the first indexed topic, a `uint16` in a word; a lock has it alone, a settlement
                // beside the user.
                self.noted
                    .push(u16::from_be_bytes([market[30], market[31]]));
            }
        }
    }

    fn extract(&mut self, s: &State, out: &mut Vec<DelistRecord>) {
        self.noted.sort_unstable();
        self.noted.dedup();
        out.extend(
            self.noted
                .drain(..)
                .map(|market| record(s, self.perps_manager, market)),
        );
    }

    fn full(&mut self, s: &State, _keys: &Keys, out: &mut Vec<DelistRecord>) {
        // The full set says everything: what was noted before it is not said again.
        self.noted.clear();
        self.perps_manager = s.contracts().perps_manager;
        // A fresh worker holds nothing, so a market with no one to settle needs no record.
        out.extend(
            s.markets()
                .map(|(market, _)| record(s, self.perps_manager, market))
                .filter(|record| !record.users.is_empty() || !record.isolated.is_empty()),
        );
    }

    // A single worker takes every record, so the host's routing has nothing to choose.
    fn route(_: &DelistRecord) -> Route {
        Route::All
    }

    fn worker(&self) -> DelistWorker {
        DelistWorker::new(self.batch)
    }
}
