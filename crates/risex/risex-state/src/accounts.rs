//! The account registry: the user id of each account, and the account of each id.

use crate::{
    reduce::{Applied, ReduceError},
    shared::Shared,
};
use alloy::primitives::Address;
use risex_abi::RisexEvents;

impl Shared {
    /// The user id registered for an account.
    pub(crate) fn user_id(&self, account: &Address) -> Option<u32> {
        self.user_ids.get(account).copied()
    }

    /// Seeds an account's user id.
    pub(crate) fn register(&mut self, account: Address, user: u32) {
        self.touch_user(user);
        self.user_ids.insert(account, user);
        self.accounts.insert(user, account);
    }

    pub(crate) fn user_or_err(&self, account: &Address) -> Result<u32, ReduceError> {
        self.user_id(account)
            .ok_or(ReduceError::UnknownAccount(*account))
    }

    /// `AccountRegistered`: a second address for an id, or a second id for an address, is a conflict.
    pub(crate) fn account_registered(
        &mut self,
        e: &RisexEvents::AccountRegistered,
    ) -> Result<Applied, ReduceError> {
        let conflict = ReduceError::RegistryConflict {
            account: e.account,
            user: e.userId,
        };
        if self
            .user_ids
            .get(&e.account)
            .is_some_and(|u| *u != e.userId)
            || self
                .accounts
                .get(&e.userId)
                .is_some_and(|a| *a != e.account)
        {
            return Err(conflict);
        }
        self.register(e.account, e.userId);
        Ok(Applied::Changed)
    }
}
