//! The collateral manager's withdrawal limits and what the limit keeper derives them from (contracts v0.1.31):
//! the keeper's policy, the manager's global bucket, and the manager's balance of each collateral token.
//!
//! `CollateralLimitKeeper.sync()` sums the manager's token balances at par, normalized to WAD (the TVL), derives
//! the buckets' capacities from it and the policy, and emits `ConfigUpdated` for each bucket, then
//! `LimitsSynced(tvl)`. The mirror holds the inputs and the global bucket it ends in, so that a reader can tell
//! how far the TVL has moved since the buckets were derived.

use alloy::primitives::{Address, U256};
use risex_abi::{RisexEvents, Transfer};
use serde::{Deserialize, Serialize};

use crate::{
    math::MathError,
    reduce::{Applied, ReduceError},
    shared::Shared,
    sol::LibMathHelper::toWad,
    state::State,
};

/// `ICollateralLimitKeeper.Policy`: the shares of the TVL the buckets hold and the blocks they refill in.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Policy {
    /// A token bucket's capacity, basis points of the TVL.
    pub token_cap_bps: u16,
    /// The global bucket's capacity, basis points of the TVL.
    pub global_cap_bps: u16,
    /// Blocks for a full refill of a token bucket.
    pub token_window_blocks: u32,
    /// Blocks for a full refill of the global bucket.
    pub global_window_blocks: u32,
}

/// `LibRateLimiter.Config`: a bucket as the manager is told to hold it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Bucket {
    /// Whether the bucket limits at all.
    pub enabled: bool,
    /// The most it holds, WAD.
    pub capacity: u128,
    /// What it refills each block, WAD.
    pub refill_per_block: u128,
}

/// A collateral token the mirror follows: its ERC-20 decimals, and the collateral manager's balance of it. They
/// share a map so that following a token's transfers adds no allocation to the state or to a copy of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Token {
    /// The token's decimals: deposit and withdrawal amounts, and balances, are in its own units.
    pub decimals: u8,
    /// The manager's balance, in the token's own units.
    pub manager_balance: U256,
    /// Whether the manager still lists the token as collateral (`getSupportedCollateralTokens`). A token it dropped
    /// keeps its decimals, since it can still be withdrawn, and leaves the keeper's TVL.
    pub supported: bool,
}

/// What the state holds of the manager's limits.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Limits {
    pub(crate) policy: Policy,
    /// The global bucket's config. `None` = unknown: never seeded, or configured in a transaction that holds no
    /// `LimitsSynced` to say which bucket the event is of (a log that does not keep the keeper's events, or an
    /// admin's call). The next sync, or a seed, makes it known again.
    pub(crate) global: Option<Bucket>,
    /// The first `ConfigUpdated` of the transaction being reduced. The event does not name its bucket: a `sync()`
    /// emits the global bucket's first and then each token's, and `LimitsSynced` closes it. Transaction-scoped.
    ///
    /// A residual: an admin's `configure*RateLimit` batched (a multicall) before a `sync()` in one transaction
    /// is the first `ConfigUpdated`, so the sync's global bucket is taken to be the admin's. `LimitsSynced`'s TVL
    /// check does not catch it, since the TVL is the same. It has not been seen on chain; the next sync, or a
    /// seed, replaces the bucket.
    pub(crate) pending: Option<Bucket>,
}

impl State {
    /// The limit keeper's policy: all zero before the first `PolicyUpdated`.
    pub const fn limit_policy(&self) -> Policy {
        self.shared.limits.policy
    }

    /// Seeds the limit keeper's policy.
    pub const fn set_limit_policy(&mut self, policy: Policy) {
        self.shared.limits.policy = policy;
    }

    /// The manager's global withdrawal bucket, as it was last configured. `None` = unknown: never seeded, or
    /// configured in a transaction that holds no `LimitsSynced`.
    pub const fn global_bucket(&self) -> Option<Bucket> {
        self.shared.limits.global
    }

    /// Seeds the manager's global withdrawal bucket.
    pub const fn set_global_bucket(&mut self, bucket: Bucket) {
        self.shared.limits.global = Some(bucket);
    }

    /// The manager's balance of a collateral token, in the token's units. `None` when the token is not followed.
    pub fn manager_balance(&self, token: &Address) -> Option<U256> {
        self.shared.tokens.get(token).map(|t| t.manager_balance)
    }

    /// A followed collateral token's ERC-20 decimals. `None` when the token is not followed.
    pub fn token_decimals(&self, token: &Address) -> Option<u8> {
        self.shared.tokens.get(token).map(|t| t.decimals)
    }

    /// Every collateral token followed, in no particular order.
    pub fn manager_tokens(&self) -> impl Iterator<Item = Address> + '_ {
        self.shared.tokens.keys().copied()
    }

    /// Whether the manager lists the token as collateral. `None` when the token is not followed.
    pub fn token_supported(&self, token: &Address) -> Option<bool> {
        self.shared.tokens.get(token).map(|t| t.supported)
    }

    /// Seeds whether the manager lists a followed token as collateral. `false`, and nothing seeded, when the token's
    /// decimals were not.
    pub fn set_token_supported(&mut self, token: Address, supported: bool) -> bool {
        self.shared
            .tokens
            .get_mut(&token)
            .map(|t| t.supported = supported)
            .is_some()
    }

    /// Seeds the manager's balance of a collateral token. `false`, and nothing seeded, when the token's decimals
    /// were not: a balance is worth nothing without them.
    pub fn set_manager_balance(&mut self, token: Address, balance: U256) -> bool {
        self.shared
            .tokens
            .get_mut(&token)
            .map(|t| t.manager_balance = balance)
            .is_some()
    }

    /// The TVL as the keeper sums it: the manager's balance of each followed token at par, normalized to WAD.
    /// `None` when the sum does not fit, where the keeper would revert.
    ///
    /// Contracts v0.1.31 `CollateralLimitKeeper._computeTvlInUsdc`. Since v0.1.32 it is the balance of USDC alone,
    /// the only collateral left: the same sum, since the manager's stored list, which nothing writes any more, holds
    /// that one token.
    pub fn manager_tvl(&self) -> Option<U256> {
        self.shared.manager_tvl()
    }
}

impl Shared {
    /// `SupportedCollateralToken`: the manager lists a token or drops it. A token the state does not follow cannot be
    /// valued, so listing one is an error (the keeper's TVL would include what the mirror cannot sum); dropping one
    /// changes nothing here.
    pub(crate) fn collateral_token_listed(
        &mut self,
        token: Address,
        supported: bool,
    ) -> Result<Applied, ReduceError> {
        match self.tokens.get_mut(&token) {
            Some(t) => {
                t.supported = supported;
                Ok(Applied::Changed)
            }
            None if supported => Err(ReduceError::UnknownTokenDecimals(token)),
            None => Ok(Applied::Ignored),
        }
    }

    /// The TVL as the keeper sums it (see [`State::manager_tvl`]).
    pub(crate) fn manager_tvl(&self) -> Option<U256> {
        let mut tvl = U256::ZERO;
        for t in self.tokens.values().filter(|t| t.supported) {
            tvl = tvl.checked_add(toWad(t.manager_balance, t.decimals).ok()?)?;
        }
        Some(tvl)
    }

    /// An ERC-20 `Transfer` of `token`: a collateral token's transfers to and from the manager move its balance.
    /// Every ERC-20 transfer on the chain reaches here, so the token is checked first and costs one lookup.
    pub(crate) fn token_transfer(
        &mut self,
        token: &Address,
        e: &Transfer,
    ) -> Result<Applied, ReduceError> {
        let manager = self.contracts.collateral_manager;
        let Some(held) = self.tokens.get_mut(token) else {
            return Ok(Applied::Ignored);
        };
        if e.from != manager && e.to != manager {
            return Ok(Applied::Ignored);
        }
        let balance = &mut held.manager_balance;
        // Credited before it is debited: a transfer from the manager to itself leaves the balance as it was.
        if e.to == manager {
            *balance = balance.checked_add(e.value).ok_or(MathError::Overflow)?;
        }
        if e.from == manager {
            let below = ReduceError::ManagerBalanceBelowTransfer {
                token: *token,
                balance: *balance,
                value: e.value,
            };
            *balance = balance.checked_sub(e.value).ok_or(below)?;
        }
        Ok(Applied::Changed)
    }

    /// A `ConfigUpdated` of the manager: a rate-limit bucket was configured. Only the first of a transaction is
    /// kept, for the `LimitsSynced` that follows it; see [`Limits::pending`].
    pub(crate) fn bucket_configured(&mut self, config: Bucket) -> Applied {
        self.limits.pending.get_or_insert(config);
        Applied::Changed
    }

    /// `PolicyUpdated` of the limit keeper.
    pub(crate) const fn policy_updated(&mut self, e: &RisexEvents::PolicyUpdated) -> Applied {
        self.limits.policy = Policy {
            token_cap_bps: e.policy.tokenCapBps,
            global_cap_bps: e.policy.globalCapBps,
            token_window_blocks: e.policy.tokenWindowBlocks,
            global_window_blocks: e.policy.globalWindowBlocks,
        };
        Applied::Changed
    }

    /// A `LimitsSynced` of the keeper: the first bucket the sync configured is the global one, and the TVL it
    /// was derived from is the manager's balances at this log.
    pub(crate) fn limits_synced(&mut self, tvl: U256) -> Result<Applied, ReduceError> {
        let global = self
            .limits
            .pending
            .take()
            .ok_or(ReduceError::SyncWithoutBucket)?;
        self.limits.global = Some(global);
        match self.manager_tvl() {
            Some(mirrored) if mirrored == tvl => Ok(Applied::Changed),
            mirrored => Err(ReduceError::LimitsTvl {
                mirrored,
                event: tvl,
            }),
        }
    }

    /// The end of a transaction: a bucket configured in one with no `LimitsSynced` is not known to be the global
    /// one, and the global bucket's config is no longer known to be what it was.
    pub(crate) const fn end_limits(&mut self) {
        // Read first: every transaction ends here, and almost none has a bucket pending.
        if self.limits.pending.is_some() {
            self.limits.pending = None;
            self.limits.global = None;
        }
    }
}
