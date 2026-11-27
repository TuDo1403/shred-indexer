//! Seeding the collateral manager's limits for a transaction: the manager's balance of each token it moves or
//! sums, the keeper's policy, and the global bucket a sync configures. What the events name is applied, and
//! what the chain left in storage is compared with.

use std::collections::BTreeSet;

use alloy::primitives::{Address, B256, U256};
use risex_abi::{Event, RisexEventsEvents as Ev};
use risex_layout::locate::{address_set_values, token_balance_slot};
use risex_state::state::{Contracts, State};

use super::{Mismatch, PrestateDiff, word_after};

use super::seed::{Check, Scope, Seeder};
use crate::ctx::{GUARD, LIMIT_KEEPER, TOKEN};
use risex_layout::locate::{Location, Step, extract};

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
    /// Tokens the manager listed or dropped as collateral.
    pub(crate) listed: BTreeSet<Address>,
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
                Event::Risex(Ev::SupportedCollateralToken(e))
                    if *emitter == c.collateral_manager =>
                {
                    limits.listed.insert(e.token);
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
        // The state takes a balance only of a token with decimals: a refusal is an error, as the import's.
        if !state.set_manager_balance(token, balance) {
            seeder.missing.push(format!(
                "the manager's balance of token {token} was not taken: no decimals"
            ));
        }
    }
    // The TVL a sync states is over the tokens the manager lists, and a listing event sets the flag: both start from
    // what the pre-state's set says.
    let flagged: Vec<Address> = if limits.sync {
        seeder.ctx.tokens.keys().copied().collect()
    } else {
        limits
            .listed
            .iter()
            .copied()
            .filter(|t| seeder.ctx.tokens.contains_key(t))
            .collect()
    };
    for token in flagged {
        let listed = seeder.listed(token, |slot, seeder: &Seeder<'_>| {
            seeder
                .pre
                .word(&seeder.ctx.contracts.collateral_manager, slot)
        });
        let listed = match listed {
            Ok(listed) => listed,
            Err(reason) => {
                seeder.missing.push(reason);
                continue;
            }
        };
        // The state takes the flag only of a token with decimals, as it takes a balance.
        if !state.set_token_supported(token, listed) {
            seeder.missing.push(format!(
                "the supported flag of token {token} was not taken: no decimals"
            ));
        }
    }
    if limits.policy {
        seeder.policy();
    }
    if limits.sync {
        seeder.global_bucket();
    }
}

/// What a missing set location is called, in the seeder's errors and in a mismatch.
const NO_SET: &str = "supportedTokens has no location in the storage layout";

/// What a set in large mode is called: the limit of the verifier's listing.
const LARGE_SET: &str = "the manager's supportedTokens set is in large mode (it has held more than three tokens): \
     its values past the first sit in slots a transaction's pre-state holds only if it read them, so the verifier \
     lists only sets of up to three and cannot say what this one holds";

/// The low 96 bits of a set's root word: zero while the set has never held more than three values (small mode), and
/// twice the length plus one once it has (large mode, which it never leaves).
///
/// Solady `EnumerableSetLib.sol` v0.1.26: the layout at `:43-54`, the length at `:105-121`, small mode in `add` at
/// `:249-281` and large mode at `:282-296`.
const LENGTH_BITS: U256 = U256::from_limbs([u64::MAX, 0xffff_ffff, 0, 0]);

impl Seeder<'_> {
    /// Whether the manager's set of supported tokens holds `token`, listing the set through `word`; `Err` says why it
    /// cannot: the layout has no such set, the set claims a length none has, or it is in large mode.
    ///
    /// A word the pre-state holds no slot of reads as empty, which is right for a set of up to three values (the
    /// contract stops reading at its first empty slot). A set in large mode keeps every value but the first in a slot
    /// of its own, which a transaction that only adds a held token never reads, so the listing would be partial: the
    /// function refuses it. `add` of a held value reads the root and the value's position slot and writes nothing
    /// (`EnumerableSetLib.sol:282-296`), and the manager emits `SupportedCollateralToken` all the same
    /// (`CollateralManager.sol:251-257`).
    fn listed(
        &self,
        token: Address,
        word: impl Fn(U256, &Self) -> Option<U256>,
    ) -> Result<bool, String> {
        let path = [Step::Member("supportedTokens"), Step::Member("_spacer")];
        let Some(set) = risex_layout::locate::locate(self.ctx.roots, self.ctx.layout, TOKEN, &path)
        else {
            return Err(NO_SET.to_owned());
        };
        let (mut first, mut large) = (true, false);
        let values = address_set_values(set.slot, |slots| {
            let words: Vec<U256> = slots
                .iter()
                .map(|slot| word(*slot, self).unwrap_or_default())
                .collect();
            // The first read is the root word and the two after it.
            if std::mem::take(&mut first) {
                large = words
                    .first()
                    .is_some_and(|root| *root & LENGTH_BITS != U256::ZERO);
            }
            Ok(words)
        })
        .map_err(|error| format!("{error:#}"))?;
        if large {
            return Err(LARGE_SET.to_owned());
        }
        Ok(values.contains(&token))
    }
}

/// After the transaction: each token the manager listed or dropped is in the state as the manager's set says in the
/// storage the transaction left. How many were compared, and the differences.
pub(super) fn check_listings(
    seeder: &Seeder<'_>,
    limits: &Limits,
    post: &PrestateDiff,
    state: &State,
    tx: B256,
) -> (u32, Vec<Mismatch>) {
    let manager = seeder.ctx.contracts.collateral_manager;
    let (mut compared, mut found) = (0, Vec::new());
    for token in limits
        .listed
        .iter()
        .filter(|t| seeder.ctx.tokens.contains_key(*t))
    {
        let stored = seeder.listed(*token, |slot, seeder: &Seeder<'_>| {
            let before = seeder.pre.word(&manager, slot).unwrap_or_default();
            Some(word_after(&manager, slot, before, post))
        });
        let stored = match stored {
            Ok(stored) => stored,
            Err(reason) => {
                found.push(Mismatch {
                    tx,
                    field: "token.supported".to_owned(),
                    key: format!("token {token}"),
                    expected: reason,
                    got: "not checked".to_owned(),
                });
                continue;
            }
        };
        compared += 1;
        let held = state.token_supported(token);
        if held != Some(stored) {
            found.push(Mismatch {
                tx,
                field: "token.supported".to_owned(),
                key: format!("token {token}"),
                expected: stored.to_string(),
                got: format!("{held:?}"),
            });
        }
    }
    (compared, found)
}
