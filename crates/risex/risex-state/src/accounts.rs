use crate::{
    reduce::{Applied, ReduceError},
    state::State,
};
use alloy::primitives::Address;
use risex_abi::RisexEvents;

impl State {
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
