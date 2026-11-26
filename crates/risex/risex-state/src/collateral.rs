//! Collateral balances: what a deposit, a withdrawal and a liquidation fee do to an account's balance, and
//! the limit keeper's policy.

use crate::{
    limits::Policy,
    math::MathError,
    reduce::{Applied, ReduceError},
    shared::Shared,
    sol::LibMathHelper::toWad,
};
use alloy::primitives::{Address, I256, U256};
use risex_abi::RisexEvents;

impl Shared {
    /// A user's collateral balance of a token, WAD, signed. Zero when none is stored.
    pub(crate) fn balance(&self, token: Address, user: u32) -> I256 {
        self.balances
            .get(&(token, user))
            .copied()
            .unwrap_or_default()
    }

    /// Seeds or replaces a collateral balance. Every balance write goes through here.
    pub(crate) fn set_balance(&mut self, token: Address, user: u32, v: I256) {
        self.touch_user(user);
        self.balance_tokens.insert(token);
        self.balances.insert((token, user), v);
    }

    pub(crate) fn credit(
        &mut self,
        token: Address,
        user: u32,
        amount: I256,
    ) -> Result<(), ReduceError> {
        let balance = self
            .balance(token, user)
            .checked_add(amount)
            .ok_or(MathError::Overflow)?;
        self.set_balance(token, user, balance);
        Ok(())
    }

    /// A deposit or withdrawal: the token amount, scaled to WAD, added to or taken from the account's balance.
    pub(crate) fn move_collateral(
        &mut self,
        account: &Address,
        token: Address,
        raw: U256,
        debit: bool,
    ) -> Result<Applied, ReduceError> {
        let user = self.user_or_err(account)?;
        let decimals = self
            .tokens
            .get(&token)
            .ok_or(ReduceError::UnknownTokenDecimals(token))?
            .decimals;
        let amount = I256::try_from(toWad(raw, decimals)?).map_err(|_| MathError::Overflow)?;
        self.credit(
            token,
            user,
            if debit {
                amount.checked_neg().ok_or(MathError::Overflow)?
            } else {
                amount
            },
        )?;
        Ok(Applied::Changed)
    }

    /// `CollectedLiquidationFees`: the surcharge is credited to its receiver.
    pub(crate) fn collect_liquidation_fees(
        &mut self,
        e: &RisexEvents::CollectedLiquidationFees,
    ) -> Result<Applied, ReduceError> {
        // No receiver: the surcharge went to the protocol fee pool, which is not held here.
        if e.receiver != Address::ZERO {
            let user = self.user_or_err(&e.receiver)?;
            // Already WAD, unlike a deposit's token amount.
            let amount = I256::try_from(e.amount).map_err(|_| MathError::Overflow)?;
            self.credit(e.token, user, amount)?;
        }
        Ok(Applied::Changed)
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
}
