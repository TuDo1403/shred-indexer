//! Seeding the collateral manager's limits for a transaction: the manager's balance of each token it moves or
//! sums, the keeper's policy, and the global bucket a sync configures. What the events name is applied, and
//! what the chain left in storage is compared with.

use std::collections::BTreeSet;

use alloy::primitives::{Address, U256};
use risex_abi::{Event, RisexEventsEvents as Ev};
use risex_layout::locate::token_balance_slot;
use risex_state::state::{Contracts, State};

use super::seed::{Check, Scope, Seeder};
use crate::{
    ctx::{GUARD, LIMIT_KEEPER},
    locate::{Location, Step, extract},
};

/// A member compared: the name of its comparison, its name in storage, and how the reducer's state reads it back.
type Member = (&'static str, &'static str, fn(&State) -> U256);

/// What a transaction's events say of the manager's limits.
#[derive(Default)]
pub(crate) struct Limits {
    /// Tokens with a transfer to or from the manager. A sync sums every token, so it names them all.
    pub(crate) tokens: BTreeSet<Address>,
    /// The keeper stored a policy.
    pub(crate) policy: bool,
    /// The keeper synced: the manager configured its buckets.
    pub(crate) sync: bool,
}

impl Limits {
    /// Mirrors the emitter checks of `State::apply`: an event the reducer would ignore names nothing.
    pub(crate) fn collect(c: &Contracts, events: &[(Address, Event)]) -> Self {
        let mut limits = Self::default();
        for (emitter, event) in events {
            match event {
                Event::Transfer(e)
                    if e.from == c.collateral_manager || e.to == c.collateral_manager =>
                {
                    limits.tokens.insert(*emitter);
                }
                Event::Risex(Ev::PolicyUpdated(_)) if *emitter == c.collateral_limit_keeper => {
                    limits.policy = true;
                }
                Event::Risex(Ev::LimitsSynced(_)) if *emitter == c.collateral_limit_keeper => {
                    limits.sync = true;
                }
                _ => {}
            }
        }
        limits
    }
}

impl Seeder<'_> {
    /// The manager's balance of `token` before the transaction, from the token's own storage. The word holds the
    /// holder's blacklist flag in its top bit: the byte it is in is left out of the comparison.
    fn manager_balance(&mut self, token: Address) -> U256 {
        let Some(mapping) = self.ctx.emitters.token_balance_slot(&token) else {
            self.missing.push(format!(
                "the config gives no balance slot for token {token}"
            ));
            return U256::ZERO;
        };
        let at = Location {
            slot: token_balance_slot(self.ctx.contracts.collateral_manager, mapping),
            byte_offset: 0,
            bytes: 31,
        };
        let word = self.pre.word(&token, at.slot);
        // A transfer writes the slot and a sync reads it: the pre-state holds it.
        if word.is_none() {
            self.missing.push(format!(
                "needed token.balanceOf(manager) of {token}, not in the pre-state"
            ));
        }
        self.checks.push(Check {
            field: "token.balanceOf(manager)",
            key: format!("token {token}"),
            scope: Scope::Other,
            contract: token,
            at,
            in_pre: word.is_some(),
            got: Box::new(move |s| s.manager_balance(&token).unwrap_or_default()),
        });
        word.map_or(U256::ZERO, |w| extract(w, &at))
    }

    /// Registers the comparison of the keeper's stored policy with the reducer's.
    fn policy(&mut self) {
        let keeper = self.ctx.contracts.collateral_limit_keeper;
        let members: [Member; 4] = [
            ("policy.tokenCapBps", "tokenCapBps", |s| {
                U256::from(s.limit_policy().token_cap_bps)
            }),
            ("policy.globalCapBps", "globalCapBps", |s| {
                U256::from(s.limit_policy().global_cap_bps)
            }),
            ("policy.tokenWindowBlocks", "tokenWindowBlocks", |s| {
                U256::from(s.limit_policy().token_window_blocks)
            }),
            ("policy.globalWindowBlocks", "globalWindowBlocks", |s| {
                U256::from(s.limit_policy().global_window_blocks)
            }),
        ];
        for (field, name, got) in members {
            let path = [Step::Member("policy"), Step::Member(name)];
            self.field(
                field,
                "keeper",
                Scope::Other,
                keeper,
                LIMIT_KEEPER,
                &path,
                true,
                got,
            );
        }
    }

    /// Registers the comparison of the manager's stored global bucket with the reducer's. An unknown bucket reads
    /// as the largest word, which no stored member is.
    fn global_bucket(&mut self) {
        let manager = self.ctx.contracts.collateral_manager;
        let members: [Member; 3] = [
            ("globalBucket.capacity", "capacity", |s| {
                s.global_bucket()
                    .map_or(U256::MAX, |b| U256::from(b.capacity))
            }),
            ("globalBucket.refillPerBlock", "refillPerBlock", |s| {
                s.global_bucket()
                    .map_or(U256::MAX, |b| U256::from(b.refill_per_block))
            }),
            ("globalBucket.enabled", "enabled", |s| {
                s.global_bucket()
                    .map_or(U256::MAX, |b| U256::from(b.enabled))
            }),
        ];
        for (field, name, got) in members {
            let path = [Step::Member("globalBucket"), Step::Member(name)];
            self.field(
                field,
                "manager",
                Scope::Other,
                manager,
                GUARD,
                &path,
                true,
                got,
            );
        }
    }
}

/// Seeds the manager's balance of each token the events name, and registers the comparisons of the policy and
/// the global bucket they write.
pub(super) fn seed_limits(seeder: &mut Seeder<'_>, limits: &Limits, state: &mut State) {
    // A token the config does not follow is not seeded: the reducer ignores its transfers too.
    let tokens: Vec<Address> = if limits.sync {
        seeder.ctx.tokens.keys().copied().collect()
    } else {
        limits
            .tokens
            .iter()
            .filter(|token| seeder.ctx.tokens.contains_key(*token))
            .copied()
            .collect()
    };
    for token in tokens {
        let balance = seeder.manager_balance(token);
        state.set_manager_balance(token, balance);
    }
    if limits.policy {
        seeder.policy();
    }
    if limits.sync {
        seeder.global_bucket();
    }
}
