//! Which contracts the indexer listens to.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

use alloy::primitives::Address;
use risex_state::state::Contracts;
use serde::Deserialize;

use crate::ConfigError;

#[derive(Deserialize)]
struct File {
    chain_id: u64,
    emitters: BTreeMap<String, Address>,
    #[serde(default)]
    tokens: HashMap<Address, u8>,
    #[serde(default)]
    token_balances: HashMap<Address, u64>,
}

/// The text of the file at `path`.
pub(crate) fn read(path: &Path) -> Result<String, ConfigError> {
    std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })
}

/// `error`, said to have been found in the file at `path`.
pub(crate) fn in_file(path: &Path, error: ConfigError) -> ConfigError {
    ConfigError::File {
        path: path.to_path_buf(),
        source: Box::new(error),
    }
}

/// The contracts whose logs and storage writes the indexer attributes, by address.
///
/// Decoding alone cannot tell a RISEx event from the same event emitted by an unrelated contract, so every
/// log is first matched against this set.
#[derive(Debug, Clone, Default)]
pub struct Emitters {
    chain_id: u64,
    names: HashMap<Address, String>,
    /// The `[tokens]` of the file: emitters that are not ours, tracked for the one event the reducer reads, with
    /// their ERC-20 decimals.
    tokens: HashMap<Address, u8>,
    /// The `[token_balances]` of the file: the slot of each token's mapping of balances.
    balance_slots: HashMap<Address, u64>,
}

impl Emitters {
    /// A set with no contracts.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Reads the `chain_id` and `[emitters]` table (`name = "0x…"`) from a TOML file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        Self::parse(&read(path)?).map_err(|e| in_file(path, e))
    }

    /// Parses the TOML text of a config file. Two names for one address are rejected: a log could then be
    /// attributed to either.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let file: File = toml::from_str(text)?;
        let mut names = HashMap::with_capacity(file.emitters.len());
        for (name, address) in file.emitters {
            if let Some(first) = names.insert(address, name.clone()) {
                return Err(ConfigError::DuplicateAddress {
                    address,
                    first,
                    second: name,
                });
            }
        }
        Ok(Self {
            chain_id: file.chain_id,
            names,
            tokens: file.tokens,
            balance_slots: file.token_balances,
        })
    }

    /// The chain these addresses belong to.
    pub const fn chain_id(&self) -> u64 {
        self.chain_id
    }

    /// The tracked addresses in ascending order: the same list on every start, so that a log written for it
    /// is recognised as the same.
    pub fn addresses(&self) -> Vec<Address> {
        let mut all: Vec<_> = self.names.keys().copied().collect();
        all.sort_unstable();
        all
    }

    /// The address configured under `name`. A scan: the map is keyed for the per-log lookup, [`Self::name`].
    pub fn address(&self, name: &str) -> Option<Address> {
        self.names
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(address, _)| *address)
    }

    /// The nine contracts the reducer listens to, by their names in the config. The one lookup by name the
    /// callers share: a config that lacks one is an error naming it.
    pub fn contracts(&self) -> Result<Contracts, ConfigError> {
        let address =
            |name: &'static str| self.address(name).ok_or(ConfigError::MissingEmitter(name));
        Ok(Contracts {
            perps_manager: address("perps_manager")?,
            orders_manager: address("orders_manager")?,
            collateral_manager: address("collateral_manager")?,
            collateral_limit_keeper: address("collateral_limit_keeper")?,
            fee_manager: address("fee_manager")?,
            funding: address("funding")?,
            account_registry: address("account_registry")?,
            oracle: address("oracle")?,
            stork: address("stork")?,
        })
    }

    /// Whether `address` is a collateral token of the `[tokens]` table. What that means for a log or an
    /// implementation is [`Self::ours`]'s rule.
    pub fn is_token(&self, address: &Address) -> bool {
        self.tokens.contains_key(address)
    }

    /// The name of `address` when it is one of RISEx's own contracts: a named emitter that is not a collateral
    /// token of `[tokens]`. The one rule for what counts against a run: a log of ours that does not decode, and
    /// an implementation of ours that `versions.toml` does not list, are reasons to stop. A token's contract is
    /// its issuer's, tracked for its transfers alone: it emits events the reducer has no use for (a mint, a burn)
    /// and upgrades its own implementation, of which `versions.toml` lists none. The live run, the replay, `scan`,
    /// the import's check and the audit all read this, so none keeps a copy of the rule.
    pub fn ours(&self, address: &Address) -> Option<&str> {
        self.name(address).filter(|_| !self.is_token(address))
    }

    /// Each collateral token of `[tokens]` with its ERC-20 decimals: no event carries them.
    pub fn token_decimals(&self) -> HashMap<Address, u8> {
        self.tokens.clone()
    }

    /// The slot of the balance mapping of each token of `[tokens]` that the config gives one.
    pub fn token_balance_slots(&self) -> Vec<(Address, u64)> {
        self.tokens
            .keys()
            .filter_map(|token| Some((*token, self.balance_slots.get(token).copied()?)))
            .collect()
    }

    /// The slot of the `address => uint256` mapping where `token` keeps its holders' balances: the token's layout is
    /// not in the layout files, so it is configuration. `None` for a token the config gives none.
    pub fn token_balance_slot(&self, token: &Address) -> Option<u64> {
        self.balance_slots.get(token).copied()
    }

    /// The configured name of `address`, if it is one of ours.
    pub fn name(&self, address: &Address) -> Option<&str> {
        self.names.get(address).map(String::as_str)
    }
}
